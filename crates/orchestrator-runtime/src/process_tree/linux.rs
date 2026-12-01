//! Linux process listing through `/proc`.

use std::fs;
use std::os::unix::fs::MetadataExt;

use super::sweep::{run_marker_in_environment, ProcessEntry};

/// Every process owned by the current user, with its parent, group and marker.
pub(super) fn scan_processes() -> Vec<ProcessEntry> {
    // SAFETY: geteuid reads the calling process's credentials and cannot fail.
    let uid = unsafe { libc::geteuid() };
    let Ok(proc_dir) = fs::read_dir("/proc") else {
        return Vec::new();
    };
    proc_dir
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
        .filter_map(|pid| {
            if fs::metadata(format!("/proc/{pid}")).ok()?.uid() != uid {
                return None;
            }
            let stat = read_stat(pid)?;
            Some(ProcessEntry {
                pid,
                ppid: stat.ppid,
                pgid: stat.pgid,
                marker: marker_of(pid),
            })
        })
        .collect()
}

/// A zombie or dead process has exited, so it does not count as alive.
pub(super) fn is_live(pid: u32) -> bool {
    read_stat(pid).is_some_and(|stat| !matches!(stat.state, 'Z' | 'X'))
}

struct Stat {
    state: char,
    ppid: u32,
    pgid: u32,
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
    })
}

fn marker_of(pid: u32) -> Option<String> {
    let environ = fs::read(format!("/proc/{pid}/environ")).ok()?;
    run_marker_in_environment(&environ)
}
