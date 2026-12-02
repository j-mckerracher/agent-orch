//! Survivor scan. The controller runs it, because `ps` cannot run under the trial's sandbox profile. A process survives when it
//! carries the trial's marker in its environment or its argv, belongs to one of the trial's process groups, or holds the trial
//! root as its working directory or an open file. While the daemon runs, the daemon and every process beneath it are its work
//! in flight, not survivors. A leftover that outlives its owner is reparented to launchd, so the scan still finds it. macOS
//! hides the environment of platform binaries, so a platform child is seen through its argv, its group and its files only
//! (discrepancy h).

use crate::model::{PreparedTrial, Result, Survivor, SurvivorSignal, TRIAL_ROOT};
use std::collections::{BTreeSet, HashSet};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// `PROC_PIDFDVNODEPATHINFO`: the `proc_pidfdinfo` flavor that reports a file descriptor's vnode path (`sys/proc_info.h`).
const PROC_PIDFDVNODEPATHINFO: libc::c_int = 2;
/// `PROX_FDTYPE_VNODE`: the descriptor type of a file, as `proc_fdinfo` reports it.
const PROX_FDTYPE_VNODE: u32 = 1;
/// `MAXPATHLEN` on macOS.
const MAXPATHLEN: usize = 1024;
/// `struct vnode_info`, which precedes the path in `struct vnode_info_path`.
const VNODE_INFO_SIZE: usize = 152;
/// `struct vnode_info_path`: the vnode's information, then its path.
const VNODE_INFO_PATH_SIZE: usize = VNODE_INFO_SIZE + MAXPATHLEN;
/// `struct proc_vnodepathinfo`: the current and the root directory, each a `vnode_info_path`.
const PROC_VNODEPATHINFO_SIZE: usize = 2 * VNODE_INFO_PATH_SIZE;
/// `struct proc_fileinfo`, which precedes the path in `struct vnode_fdinfowithpath`.
const PROC_FILEINFO_SIZE: usize = 24;
/// `struct vnode_fdinfowithpath`.
const VNODE_FDINFO_SIZE: usize = PROC_FILEINFO_SIZE + VNODE_INFO_PATH_SIZE;
/// One `proc_fdinfo` entry: a descriptor number and its type.
const FD_ENTRY_SIZE: usize = 8;
/// Slots beyond the reported counts, for processes that start or open files between two calls.
const SLACK: usize = 256;
/// The longest argv that a survivor record carries.
const ARGV_CHARS: usize = 240;

/// What one survivor scan saw: the survivors, and the executables of the live daemon tree at that moment.
pub struct Scan {
    pub survivors: Vec<Survivor>,
    pub executables: Vec<String>,
}

/// The survivors among this user's processes at this moment, and the executables of the live daemon tree. `groups` names
/// the trial's process groups, which are the pids of its daemons, and `live_daemon` is the running daemon's pid, or `None`
/// once no daemon runs.
pub fn scan(trial: &PreparedTrial, groups: &[u32], live_daemon: Option<u32>) -> Result<Scan> {
    // SAFETY: geteuid reads the calling process's credentials and cannot fail.
    let uid = unsafe { libc::geteuid() };
    let me = std::process::id();
    let root = trial.root.as_path();
    let processes: Vec<(u32, libc::proc_bsdinfo)> = all_pids()
        .into_iter()
        .filter_map(|pid| bsd_info(pid).map(|info| (pid, info)))
        .collect();
    let owned = live_tree(&processes, live_daemon);
    let executables: BTreeSet<String> = owned
        .iter()
        .filter_map(|pid| procargs(*pid))
        .map(|(executable, _, _)| relocate(&executable, root))
        .collect();
    let mut survivors = Vec::new();
    for (pid, info) in processes {
        if pid == me || owned.contains(&pid) {
            continue;
        }
        if info.pbi_uid != uid || info.pbi_status == libc::SZOMB {
            continue;
        }
        let (_, argv, environment) = procargs(pid).unwrap_or_default();
        let mut signals = Vec::new();
        if environment
            .iter()
            .any(|(name, value)| name == "MCAO_EVAL_TRIAL" && *value == trial.marker)
        {
            signals.push(SurvivorSignal::Environment);
        }
        if argv.iter().any(|arg| arg.contains(&trial.marker)) {
            signals.push(SurvivorSignal::Argv);
        }
        if groups.contains(&info.pbi_pgid) {
            signals.push(SurvivorSignal::ProcessGroup);
        }
        let in_root = cwd(pid).is_some_and(|path| path.starts_with(root))
            || open_files(pid).iter().any(|path| path.starts_with(root));
        if in_root {
            signals.push(SurvivorSignal::OpenFile);
        }
        if !signals.is_empty() {
            survivors.push(Survivor {
                pid,
                argv: summarize(&argv),
                signals,
            });
        }
    }
    Ok(Scan {
        survivors,
        executables: executables.into_iter().collect(),
    })
}

/// The live daemon and every process beneath it, found through parent links. A process whose parent has gone is not in the set.
fn live_tree(processes: &[(u32, libc::proc_bsdinfo)], live_daemon: Option<u32>) -> HashSet<u32> {
    let mut tree: HashSet<u32> = live_daemon.into_iter().collect();
    let mut grew = true;
    while grew {
        grew = false;
        for (pid, info) in processes {
            if !tree.contains(pid) && tree.contains(&info.pbi_ppid) {
                tree.insert(*pid);
                grew = true;
            }
        }
    }
    tree
}

/// Every process id that libproc lists.
fn all_pids() -> Vec<u32> {
    // SAFETY: a null buffer with size zero asks libproc only for the process count.
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    let Ok(capacity) = usize::try_from(count) else {
        return Vec::new();
    };
    let mut pids: Vec<libc::c_int> = vec![0; capacity + SLACK];
    let Ok(bytes) = libc::c_int::try_from(pids.len() * std::mem::size_of::<libc::c_int>()) else {
        return Vec::new();
    };
    // SAFETY: libproc writes at most `bytes` bytes, which is exactly the length of `pids`. Unwritten slots stay zero.
    let written = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
    if written < 0 {
        return Vec::new();
    }
    pids.into_iter()
        .filter_map(|pid| u32::try_from(pid).ok())
        .filter(|pid| *pid > 0)
        .collect()
}

/// The BSD information of a process, or `None` when it is gone.
fn bsd_info(pid: u32) -> Option<libc::proc_bsdinfo> {
    let os_pid = libc::c_int::try_from(pid).ok()?;
    let size = libc::c_int::try_from(std::mem::size_of::<libc::proc_bsdinfo>()).ok()?;
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
    // SAFETY: libproc writes at most `size` bytes into `info`, and the struct is read only after a full-size result.
    let received = unsafe {
        libc::proc_pidinfo(
            os_pid,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    if received != size {
        return None;
    }
    // SAFETY: the full-size result above initialized the whole struct.
    let info = unsafe { info.assume_init() };
    (info.pbi_pid == pid).then_some(info)
}

/// The executable path, the argv and the environment of one process, as `KERN_PROCARGS2` carries them.
type Procargs = (String, Vec<String>, Vec<(String, String)>);

/// The executable, argv and environment of a process, from `KERN_PROCARGS2`. `None` when the kernel refuses to say.
fn procargs(pid: u32) -> Option<Procargs> {
    let os_pid = libc::c_int::try_from(pid).ok()?;
    let mut name = [libc::CTL_KERN, libc::KERN_PROCARGS2, os_pid];
    let mut length: libc::size_t = 0;
    // SAFETY: a null output pointer asks sysctl only for the required length. `name` and `length` outlive the call.
    let sized = unsafe {
        libc::sysctl(
            name.as_mut_ptr(),
            3,
            std::ptr::null_mut(),
            &mut length,
            std::ptr::null_mut(),
            0,
        )
    };
    if sized != 0 {
        return None;
    }
    let mut buffer = vec![0u8; length];
    // SAFETY: `buffer` has `length` writable bytes, and sysctl stores the number of bytes it wrote back into `length`.
    let read = unsafe {
        libc::sysctl(
            name.as_mut_ptr(),
            3,
            buffer.as_mut_ptr().cast(),
            &mut length,
            std::ptr::null_mut(),
            0,
        )
    };
    if read != 0 {
        return None;
    }
    buffer.truncate(length);
    parse_procargs(&buffer)
}

/// Splits a `KERN_PROCARGS2` buffer: argc as a native int, the executable path, NUL padding, argc strings, then the environment
/// strings. Every string ends in NUL.
fn parse_procargs(data: &[u8]) -> Option<Procargs> {
    let argc = usize::try_from(i32::from_ne_bytes(data.get(..4)?.try_into().ok()?)).ok()?;
    let mut rest = &data[4..];
    let path_end = rest.iter().position(|byte| *byte == 0)?;
    let executable = String::from_utf8_lossy(&rest[..path_end]).into_owned();
    rest = &rest[path_end + 1..];
    let padding = rest
        .iter()
        .position(|byte| *byte != 0)
        .unwrap_or(rest.len());
    rest = &rest[padding..];
    let mut argv = Vec::with_capacity(argc);
    for _ in 0..argc {
        let end = rest.iter().position(|byte| *byte == 0)?;
        argv.push(String::from_utf8_lossy(&rest[..end]).into_owned());
        rest = &rest[end + 1..];
    }
    let environment = rest
        .split(|byte| *byte == 0)
        .filter_map(|item| {
            let equals = item.iter().position(|byte| *byte == b'=')?;
            Some((
                String::from_utf8_lossy(&item[..equals]).into_owned(),
                String::from_utf8_lossy(&item[equals + 1..]).into_owned(),
            ))
        })
        .collect();
    Some((executable, argv, environment))
}

/// The working directory of a process, from `PROC_PIDVNODEPATHINFO`.
fn cwd(pid: u32) -> Option<PathBuf> {
    let os_pid = libc::c_int::try_from(pid).ok()?;
    let size = libc::c_int::try_from(PROC_VNODEPATHINFO_SIZE).ok()?;
    let mut buffer = vec![0u8; PROC_VNODEPATHINFO_SIZE];
    // SAFETY: libproc writes at most `size` bytes into `buffer`.
    let received = unsafe {
        libc::proc_pidinfo(
            os_pid,
            libc::PROC_PIDVNODEPATHINFO,
            0,
            buffer.as_mut_ptr().cast(),
            size,
        )
    };
    if received != size {
        return None;
    }
    path_at(&buffer[VNODE_INFO_SIZE..VNODE_INFO_PATH_SIZE])
}

/// The paths of the files that a process holds open. Sockets, pipes and other non-file descriptors are skipped.
fn open_files(pid: u32) -> Vec<PathBuf> {
    let Ok(os_pid) = libc::c_int::try_from(pid) else {
        return Vec::new();
    };
    // SAFETY: a null buffer asks libproc only for the byte count of the descriptor list.
    let needed =
        unsafe { libc::proc_pidinfo(os_pid, libc::PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0) };
    let Ok(needed) = usize::try_from(needed) else {
        return Vec::new();
    };
    let mut list = vec![0u8; needed + FD_ENTRY_SIZE * SLACK];
    let Ok(capacity) = libc::c_int::try_from(list.len()) else {
        return Vec::new();
    };
    // SAFETY: libproc writes at most `capacity` bytes into `list`.
    let written = unsafe {
        libc::proc_pidinfo(
            os_pid,
            libc::PROC_PIDLISTFDS,
            0,
            list.as_mut_ptr().cast(),
            capacity,
        )
    };
    let Ok(written) = usize::try_from(written) else {
        return Vec::new();
    };
    list.truncate(written);
    let size = VNODE_FDINFO_SIZE as libc::c_int;
    let mut paths = Vec::new();
    for entry in list.chunks_exact(FD_ENTRY_SIZE) {
        let fd = i32::from_ne_bytes([entry[0], entry[1], entry[2], entry[3]]);
        let kind = u32::from_ne_bytes([entry[4], entry[5], entry[6], entry[7]]);
        if kind != PROX_FDTYPE_VNODE {
            continue;
        }
        let mut info = vec![0u8; VNODE_FDINFO_SIZE];
        // SAFETY: libproc writes at most `size` bytes into `info`.
        let got = unsafe {
            libc::proc_pidfdinfo(
                os_pid,
                fd,
                PROC_PIDFDVNODEPATHINFO,
                info.as_mut_ptr().cast(),
                size,
            )
        };
        // A descriptor that closed since the listing has no path to report.
        if got != size {
            continue;
        }
        if let Some(path) = path_at(&info[PROC_FILEINFO_SIZE + VNODE_INFO_SIZE..]) {
            paths.push(path);
        }
    }
    paths
}

/// The NUL-terminated path at the start of `bytes`, which holds at most `MAXPATHLEN` bytes of it.
fn path_at(bytes: &[u8]) -> Option<PathBuf> {
    let window = bytes.get(..MAXPATHLEN)?;
    let end = window.iter().position(|byte| *byte == 0)?;
    (end > 0).then(|| PathBuf::from(OsStr::from_bytes(&window[..end])))
}

/// The argv as one line, cut to the record's length.
fn summarize(argv: &[String]) -> String {
    argv.join(" ").chars().take(ARGV_CHARS).collect()
}

/// `path` with the trial root written as `$TRIAL_ROOT`. Only whole path components match the root.
pub fn relocate(path: &str, root: &Path) -> String {
    match Path::new(path).strip_prefix(root) {
        Ok(rest) if rest.as_os_str().is_empty() => TRIAL_ROOT.to_owned(),
        Ok(rest) => format!("{TRIAL_ROOT}/{}", rest.display()),
        Err(_) => path.to_owned(),
    }
}
