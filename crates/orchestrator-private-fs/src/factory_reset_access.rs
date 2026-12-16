use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, ErrorKind};
use std::path::Path;

use crate::{
    create_private_dir, restrict_to_owner, DESKTOP_FACTORY_RESET_PENDING, FACTORY_RESET_PENDING,
};

const ACCESS_FILE: &str = ".factory-reset-access";

/// Serializes factory reset against CLI operations without stopping ordinary CLI use of a live daemon.
/// The lock file stays in place so there is always one inode to lock, even after a reset.
pub struct FactoryResetAccess {
    _file: File,
}

impl FactoryResetAccess {
    pub fn for_cli(data_dir: &Path) -> io::Result<Self> {
        let file = open(data_dir)?;
        file.try_lock_shared().map_err(io::Error::from)?;
        ensure_no_marker(data_dir, FACTORY_RESET_PENDING)?;
        ensure_desktop_reset_complete(data_dir)?;
        Ok(Self { _file: file })
    }

    pub fn for_reset(data_dir: &Path) -> io::Result<Self> {
        let file = open(data_dir)?;
        file.try_lock().map_err(io::Error::from)?;
        Ok(Self { _file: file })
    }
}

pub fn ensure_desktop_reset_complete(data_dir: &Path) -> io::Result<()> {
    ensure_no_marker(data_dir, DESKTOP_FACTORY_RESET_PENDING)
}

fn ensure_no_marker(data_dir: &Path, marker: &str) -> io::Result<()> {
    match fs::symlink_metadata(data_dir.join(marker)) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
        Ok(_) => Err(io::Error::new(
            ErrorKind::WouldBlock,
            "MCAO has a pending factory reset. Reopen the desktop app to finish it.",
        )),
    }
}

fn open(data_dir: &Path) -> io::Result<File> {
    if !data_dir.exists() {
        create_private_dir(data_dir)?;
    }
    let path = data_dir.join(ACCESS_FILE);
    let mut options = OpenOptions::new();
    options.read(true).write(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::custom_flags(
        &mut options,
        windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT,
    );
    match options.clone().create_new(true).open(&path) {
        Ok(file) => {
            restrict_to_owner(&path)?;
            Ok(file)
        }
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            let file = options.open(&path)?;
            if regular(&fs::symlink_metadata(&path)?) && regular(&file.metadata()?) {
                Ok(file)
            } else {
                Err(io::Error::new(
                    ErrorKind::InvalidData,
                    "invalid factory reset access file",
                ))
            }
        }
        Err(error) => Err(error),
    }
}

fn regular(metadata: &Metadata) -> bool {
    if !metadata.is_file() || metadata.len() != 0 {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        metadata.nlink() == 1
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
    }
    #[cfg(not(any(unix, windows)))]
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_cli_access_blocks_reset_but_not_other_cli_commands() {
        let dir = tempfile::tempdir().unwrap();
        let first = FactoryResetAccess::for_cli(dir.path()).unwrap();
        let second = FactoryResetAccess::for_cli(dir.path()).unwrap();
        assert!(
            matches!(FactoryResetAccess::for_reset(dir.path()), Err(error) if error.kind() == ErrorKind::WouldBlock)
        );
        drop((first, second));
        let reset = FactoryResetAccess::for_reset(dir.path()).unwrap();
        assert!(
            matches!(FactoryResetAccess::for_cli(dir.path()), Err(error) if error.kind() == ErrorKind::WouldBlock)
        );
        drop(reset);
        assert!(FactoryResetAccess::for_cli(dir.path()).is_ok());
    }

    #[test]
    fn pending_reset_refuses_cli_access_when_no_process_remains() {
        for marker in [FACTORY_RESET_PENDING, DESKTOP_FACTORY_RESET_PENDING] {
            let dir = tempfile::tempdir().unwrap();
            fs::write(dir.path().join(marker), "pending").unwrap();
            assert!(
                matches!(FactoryResetAccess::for_cli(dir.path()), Err(error) if error.kind() == ErrorKind::WouldBlock)
            );
            assert!(FactoryResetAccess::for_reset(dir.path()).is_ok());
        }
    }
}
