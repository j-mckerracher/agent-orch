//! macOS process listing through libproc and the `KERN_PROCARGS2` sysctl.

use super::sweep::{run_marker_in_environment, ProcessEntry};

/// Slots beyond the reported count, for processes started between the two libproc calls.
const PID_SLACK: usize = 256;

/// Every process owned by the current user. `None` when libproc cannot list the
/// processes, so a caller cannot treat the empty result as "nothing running".
pub(super) fn scan_processes() -> Option<Vec<ProcessEntry>> {
    // SAFETY: geteuid reads the calling process's credentials and cannot fail.
    let uid = unsafe { libc::geteuid() };
    Some(
        all_pids()?
            .into_iter()
            .filter_map(|pid| entry_for_uid(pid, uid))
            .collect(),
    )
}

/// The process as it is now, or `None` when it is gone or belongs to another user.
pub(super) fn entry_of(pid: u32) -> Option<ProcessEntry> {
    // SAFETY: geteuid reads the calling process's credentials and cannot fail.
    let uid = unsafe { libc::geteuid() };
    entry_for_uid(pid, uid)
}

fn entry_for_uid(pid: u32, uid: libc::uid_t) -> Option<ProcessEntry> {
    let info = bsd_info(pid)?;
    (info.pbi_uid == uid).then(|| ProcessEntry {
        pid,
        ppid: info.pbi_ppid,
        pgid: info.pbi_pgid,
        start: info
            .pbi_start_tvsec
            .saturating_mul(1_000_000)
            .saturating_add(info.pbi_start_tvusec),
        marker: marker_of(pid),
    })
}

/// A zombie has exited and waits only to be reaped, so it does not count as alive.
pub(super) fn is_live(pid: u32) -> bool {
    bsd_info(pid).is_some_and(|info| info.pbi_status != libc::SZOMB)
}

fn all_pids() -> Option<Vec<u32>> {
    // SAFETY: a null buffer with size zero asks libproc only for the process count.
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    let capacity = usize::try_from(count).ok()?;
    let mut pids: Vec<libc::c_int> = vec![0; capacity + PID_SLACK];
    let bytes = libc::c_int::try_from(pids.len() * std::mem::size_of::<libc::c_int>()).ok()?;
    // SAFETY: libproc writes at most `bytes` bytes, which is exactly the length of `pids`.
    // Unwritten slots stay zero, so the count is only checked for failure.
    let written = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
    if written < 0 {
        return None;
    }
    Some(
        pids.into_iter()
            .filter_map(|pid| u32::try_from(pid).ok())
            .filter(|pid| *pid > 0)
            .collect(),
    )
}

fn bsd_info(pid: u32) -> Option<libc::proc_bsdinfo> {
    let os_pid = libc::c_int::try_from(pid).ok()?;
    let size = libc::c_int::try_from(std::mem::size_of::<libc::proc_bsdinfo>()).ok()?;
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
    // SAFETY: libproc writes at most `size` bytes into `info`. The struct is read
    // only after a full-size result, which means every byte was initialized.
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

fn marker_of(pid: u32) -> Option<String> {
    let os_pid = libc::c_int::try_from(pid).ok()?;
    let mut name = [libc::CTL_KERN, libc::KERN_PROCARGS2, os_pid];
    let mut length: libc::size_t = 0;
    // SAFETY: a null output pointer asks sysctl only for the required length.
    // `name` and `length` outlive the call.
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
    let mut procargs = vec![0u8; length];
    // SAFETY: `procargs` has `length` writable bytes, and sysctl stores the number
    // of bytes it wrote back into `length`.
    let read = unsafe {
        libc::sysctl(
            name.as_mut_ptr(),
            3,
            procargs.as_mut_ptr().cast(),
            &mut length,
            std::ptr::null_mut(),
            0,
        )
    };
    if read != 0 {
        return None;
    }
    procargs.truncate(length);
    procargs_environment(&procargs).and_then(run_marker_in_environment)
}

/// Returns the environment block of a `KERN_PROCARGS2` buffer. The layout is argc
/// (native int), the executable path, NUL padding, argc argument strings, then
/// the environment strings. Every string is NUL-terminated.
fn procargs_environment(procargs: &[u8]) -> Option<&[u8]> {
    let argc = usize::try_from(i32::from_ne_bytes(procargs.get(..4)?.try_into().ok()?)).ok()?;
    let after_path = skip_strings(procargs.get(4..)?, 1)?;
    let padding_end = after_path.iter().position(|byte| *byte != 0)?;
    skip_strings(&after_path[padding_end..], argc)
}

fn skip_strings(mut bytes: &[u8], count: usize) -> Option<&[u8]> {
    for _ in 0..count {
        let end = bytes.iter().position(|byte| *byte == 0)?;
        bytes = &bytes[end + 1..];
    }
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::procargs_environment;
    use crate::process_tree::sweep::run_marker_in_environment;

    fn procargs(argc: i32, strings: &[&str]) -> Vec<u8> {
        let mut buffer = argc.to_ne_bytes().to_vec();
        buffer.extend_from_slice(b"/bin/sleep\0\0\0");
        for string in strings {
            buffer.extend_from_slice(string.as_bytes());
            buffer.push(0);
        }
        buffer
    }

    #[test]
    fn run_marker_is_read_after_the_argument_strings() {
        let buffer = procargs(
            2,
            &[
                "sleep",
                "60",
                "PATH=/bin",
                "MCAO_RUN=mcao-7-8-9",
                "HOME=/tmp",
            ],
        );

        let environment = procargs_environment(&buffer).expect("environment block");

        assert_eq!(
            run_marker_in_environment(environment).as_deref(),
            Some("mcao-7-8-9")
        );
    }

    #[test]
    fn argument_text_is_not_mistaken_for_the_run_marker() {
        let buffer = procargs(1, &["MCAO_RUN=mcao-1-1-1"]);

        let environment = procargs_environment(&buffer).expect("environment block");

        assert_eq!(run_marker_in_environment(environment), None);
    }
}
