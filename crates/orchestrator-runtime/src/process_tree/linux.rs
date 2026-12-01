//! Linux process listing through `/proc`.

use std::fs;
use std::os::unix::fs::MetadataExt;

use super::sweep::{run_marker_in_environment, ProcessEntry};

/// Every process owned by the current user. `None` when `/proc` cannot be read,
/// so a caller cannot treat the empty result as "nothing running".
pub(super) fn scan_processes() -> Option<Vec<ProcessEntry>> {
    // SAFETY: geteuid reads the calling process's credentials and cannot fail.
    let uid = unsafe { libc::geteuid() };
    let proc_dir = fs::read_dir("/proc").ok()?;
    Some(
        proc_dir
            .filter_map(Result::ok)
            .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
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

/// A zombie or dead process has exited, so it does not count as alive.
pub(super) fn is_live(pid: u32) -> bool {
    read_stat(pid).is_some_and(|stat| !matches!(stat.state, 'Z' | 'X'))
}

fn entry_for_uid(pid: u32, uid: u32) -> Option<ProcessEntry> {
    if fs::metadata(format!("/proc/{pid}")).ok()?.uid() != uid {
        return None;
    }
    let stat = read_stat(pid)?;
    Some(ProcessEntry {
        pid,
        ppid: stat.ppid,
        pgid: stat.pgid,
        start: stat.start,
        marker: marker_of(pid),
    })
}

struct Stat {
    state: char,
    ppid: u32,
    pgid: u32,
    /// Start time in clock ticks since boot.
    start: u64,
}

/// Parses `/proc/<pid>/stat`. The command name sits in parentheses and may
/// contain spaces or parentheses, so parsing starts after the last `)`.
fn read_stat(pid: u32) -> Option<Stat> {
    let text = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let mut fields = text.get(text.rfind(')')? + 1..)?.split_whitespace();
    Some(Stat {
        state: fields.next()?.chars().next()?,
        ppid: fields.next()?.parse().ok()?,
        pgid: fields.next()?.parse().ok()?,
        // Field 22 of the record, which is 19 fields past the state field.
        start: fields.nth(16)?.parse().ok()?,
    })
}

fn marker_of(pid: u32) -> Option<String> {
    let environ = fs::read(format!("/proc/{pid}/environ")).ok()?;
    run_marker_in_environment(&environ)
}
