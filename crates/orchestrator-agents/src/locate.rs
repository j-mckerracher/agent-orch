//! Resolving an agent executable to the one path every probe and launch uses.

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

/// Standard install directories searched after `PATH` so GUI launches with a
/// minimal `PATH` still find Homebrew, user-local, npm, and WinGet binaries.
fn fallback_dirs() -> Vec<PathBuf> {
    #[cfg(not(windows))]
    {
        let mut dirs = vec![
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/usr/local/bin"),
        ];
        if let Some(home) = std::env::var_os("HOME") {
            dirs.push(PathBuf::from(home).join(".local/bin"));
        }
        dirs
    }
    #[cfg(windows)]
    {
        let mut dirs = Vec::new();
        if let Some(appdata) = std::env::var_os("APPDATA") {
            dirs.push(PathBuf::from(appdata).join("npm"));
        }
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            dirs.push(PathBuf::from(local).join("Microsoft\\WinGet\\Links"));
        }
        dirs
    }
}

fn locate_in_dirs(
    program: &Path,
    dirs: impl IntoIterator<Item = PathBuf>,
    windows: bool,
) -> Option<PathBuf> {
    if program.is_file() {
        return Some(program.to_path_buf());
    }
    if program.components().count() > 1 || program.is_absolute() {
        return None;
    }
    dirs.into_iter()
        .flat_map(|dir| candidates(&dir, program, windows))
        .find(|candidate| candidate.is_file())
}

/// An explicit path is used as-is; a bare name is resolved against `PATH`,
/// then standard platform install directories.
pub fn locate_program(program: &Path) -> Option<PathBuf> {
    let path_dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|pathvar| std::env::split_paths(&pathvar).collect())
        .unwrap_or_default();
    locate_in_dirs(
        program,
        path_dirs.into_iter().chain(fallback_dirs()),
        cfg!(windows),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn bare_name_is_found_in_fallback_dir_when_absent_from_path() {
        let root = tempfile::tempdir().unwrap();
        let path_dir = root.path().join("path");
        let fallback = root.path().join("fallback");
        std::fs::create_dir_all(&path_dir).unwrap();
        std::fs::create_dir_all(&fallback).unwrap();
        let expected = fallback.join("copilot");
        std::fs::write(&expected, b"").unwrap();

        assert_eq!(
            locate_in_dirs(Path::new("copilot"), [path_dir, fallback], false),
            Some(expected)
        );
    }

    #[test]
    fn path_entry_takes_precedence_over_fallback_dir() {
        let root = tempfile::tempdir().unwrap();
        let path_dir = root.path().join("path");
        let fallback = root.path().join("fallback");
        std::fs::create_dir_all(&path_dir).unwrap();
        std::fs::create_dir_all(&fallback).unwrap();
        let in_path = path_dir.join("copilot");
        let in_fallback = fallback.join("copilot");
        std::fs::write(&in_path, b"").unwrap();
        std::fs::write(&in_fallback, b"").unwrap();

        assert_eq!(
            locate_in_dirs(Path::new("copilot"), [path_dir, fallback], false),
            Some(in_path)
        );
    }

    #[test]
    fn explicit_missing_path_never_falls_back_to_search_dirs() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("bin");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("copilot"), b"").unwrap();
        let missing_abs = root.path().join("no-such-dir").join("copilot");
        let missing_rel = Path::new("no-such-dir/copilot");

        assert_eq!(locate_in_dirs(&missing_abs, [dir.clone()], false), None);
        assert_eq!(locate_in_dirs(missing_rel, [dir], false), None);
    }
}
