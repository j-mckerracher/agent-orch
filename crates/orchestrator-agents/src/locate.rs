//! Resolving an agent executable to the one path every probe and launch uses.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

/// Where `program` could be inside `dir`, in preference order.
///
/// On Windows an npm-style install leaves an extensionless `sh` script next to
/// `name.cmd`; the script cannot be started, so a bare name only matches the
/// files Windows can run, `.exe` before `.cmd`.
fn candidates(dir: &Path, program: &Path, windows: bool) -> Vec<PathBuf> {
    let has_extension = program.extension().is_some();
    if !windows || has_extension {
        return vec![dir.join(program)];
    }
    let name = program.to_string_lossy();
    vec![
        dir.join(format!("{name}.exe")),
        dir.join(format!("{name}.cmd")),
    ]
}

/// Standard install folders checked after `PATH`, because a desktop app
/// launched from Finder or the Start menu inherits a minimal `PATH`.
fn fallback_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if cfg!(windows) {
        if let Some(appdata) = std::env::var_os("APPDATA").filter(|v| !v.is_empty()) {
            dirs.push(PathBuf::from(appdata).join("npm"));
        }
        if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
            dirs.push(PathBuf::from(local).join(r"Microsoft\WinGet\Links"));
        }
        if let Some(profile) = std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
            let home = PathBuf::from(profile);
            dirs.push(home.join(".local").join("bin"));
            dirs.push(home.join(".bun").join("bin"));
        }
    } else {
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            let home = PathBuf::from(home);
            dirs.push(home.join(".local/bin"));
            dirs.push(home.join(".bun/bin"));
        }
        dirs.push(PathBuf::from("/opt/homebrew/bin"));
        dirs.push(PathBuf::from("/usr/local/bin"));
    }
    dirs
}

fn locate_in(
    program: &Path,
    pathvar: Option<&std::ffi::OsStr>,
    fallback: &[PathBuf],
    windows: bool,
) -> Option<PathBuf> {
    if program.is_file() {
        return Some(program.to_path_buf());
    }
    // A path with directory components is explicit; never fall back to PATH or install folders.
    if program.components().count() > 1 {
        return None;
    }
    let path_dirs = pathvar.map(std::env::split_paths).into_iter().flatten();
    path_dirs
        .chain(fallback.iter().cloned())
        .flat_map(|dir| candidates(&dir, program, windows))
        .find(|candidate| candidate.is_file())
}

/// An explicit path is used as-is; a bare name is resolved against `PATH`,
/// then standard install folders for desktop-launched daemons.
pub fn locate_program(program: &Path) -> Option<PathBuf> {
    locate_in(
        program,
        std::env::var_os("PATH").as_deref(),
        &fallback_dirs(),
        cfg!(windows),
    )
}

/// `path` plus each standard install folder it lacks, so the agents a desktop-launched
/// daemon starts find the CLIs (`gh`, `az`, ...) that [`locate_program`] finds.
/// `None` when no `PATH` value can hold the result.
pub fn path_with_install_dirs(path: Option<&OsStr>) -> Option<OsString> {
    join_missing(path, &fallback_dirs())
}

fn join_missing(path: Option<&OsStr>, extra: &[PathBuf]) -> Option<OsString> {
    // An empty entry means the current directory; never hand that to an agent's shell.
    let mut dirs: Vec<PathBuf> = path
        .map(std::env::split_paths)
        .into_iter()
        .flatten()
        .filter(|dir| !dir.as_os_str().is_empty())
        .collect();
    for dir in extra {
        if !dirs.contains(dir) {
            dirs.push(dir.clone());
        }
    }
    std::env::join_paths(dirs).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_folders_are_appended_once_after_the_inherited_path() {
        let homebrew = PathBuf::from("/opt/homebrew/bin");
        let usr_bin = PathBuf::from("/usr/bin");
        let minimal = std::env::join_paths([&usr_bin, &PathBuf::from("/bin")]).unwrap();
        let joined = join_missing(Some(&minimal), &[homebrew.clone(), usr_bin.clone()]).unwrap();
        assert_eq!(
            std::env::split_paths(&joined).collect::<Vec<_>>(),
            [usr_bin, PathBuf::from("/bin"), homebrew.clone()]
        );

        let from_empty =
            join_missing(Some(OsStr::new("")), std::slice::from_ref(&homebrew)).unwrap();
        assert_eq!(from_empty, homebrew.into_os_string());
    }

    #[test]
    fn windows_prefers_exe_then_cmd_and_never_the_extensionless_script() {
        let found = candidates(Path::new("bin"), Path::new("codex"), true);
        assert_eq!(
            found,
            vec![
                Path::new("bin").join("codex.exe"),
                Path::new("bin").join("codex.cmd")
            ]
        );
        assert_eq!(
            candidates(Path::new("bin"), Path::new("codex.exe"), true),
            vec![Path::new("bin").join("codex.exe")]
        );
    }

    #[test]
    fn other_hosts_look_for_the_name_itself() {
        assert_eq!(
            candidates(Path::new("bin"), Path::new("codex"), false),
            vec![Path::new("bin").join("codex")]
        );
    }

    #[test]
    fn bare_name_falls_back_to_install_folders_when_path_is_minimal() {
        let root = tempfile::tempdir().unwrap();
        let minimal = root.path().join("minimal");
        let homebrew = root.path().join("homebrew");
        std::fs::create_dir_all(&minimal).unwrap();
        std::fs::create_dir_all(&homebrew).unwrap();
        let claude = homebrew.join("claude");
        std::fs::write(&claude, "").unwrap();

        let found = locate_in(
            Path::new("claude"),
            Some(minimal.as_os_str()),
            std::slice::from_ref(&homebrew),
            false,
        );
        assert_eq!(found, Some(claude));

        // Explicit missing path must not match a bare name in fallback folders.
        let missing = locate_in(
            &root.path().join("missing/claude"),
            Some(minimal.as_os_str()),
            &[homebrew],
            false,
        );
        assert_eq!(missing, None);
    }

    #[test]
    fn path_takes_precedence_over_fallback_folders() {
        let root = tempfile::tempdir().unwrap();
        let first = root.path().join("first");
        let fallback = root.path().join("fallback");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&fallback).unwrap();
        let from_path = first.join("claude");
        let from_fallback = fallback.join("claude");
        std::fs::write(&from_path, "").unwrap();
        std::fs::write(&from_fallback, "").unwrap();

        let found = locate_in(
            Path::new("claude"),
            Some(first.as_os_str()),
            &[fallback],
            false,
        );
        assert_eq!(found, Some(from_path));
    }
}
