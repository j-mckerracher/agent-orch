use std::fs;
use std::io::{self, Write};
use std::path::Path;

/// Publishes a verified basename only after the private file is completely written and synced.
pub(super) fn publish(directory: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    let directory = fs::canonicalize(directory)?;
    platform::publish(&directory, name, bytes)
}

fn unsafe_directory() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "save directory can be replaced by another user",
    )
}

fn write_and_sync(file: &mut fs::File, bytes: &[u8]) -> io::Result<()> {
    file.write_all(bytes)?;
    file.sync_all()
}

#[cfg(unix)]
mod platform {
    use std::fs::{Metadata, OpenOptions};
    use std::io;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    use std::path::{Ancestors, Path};

    use super::{unsafe_directory, write_and_sync};

    pub(super) fn publish(directory: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
        // SAFETY: geteuid has no arguments and does not access caller memory.
        let uid = unsafe { libc::geteuid() };
        check_root_first(directory.ancestors(), uid)?;
        let mut pending = tempfile::NamedTempFile::new_in(directory)?;
        write_and_sync(pending.as_file_mut(), bytes)?;
        pending
            .persist_noclobber(directory.join(name))
            .map_err(|error| error.error)?;
        Ok(())
    }

    fn check_root_first(mut paths: Ancestors<'_>, uid: libc::uid_t) -> io::Result<()> {
        let Some(path) = paths.next() else {
            return Ok(());
        };
        check_root_first(paths, uid)?;
        let directory = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(path)?;
        if !trusted_mode(&directory.metadata()?, uid) {
            return Err(unsafe_directory());
        }
        #[cfg(target_os = "macos")]
        check_darwin_acl(&directory)?;
        Ok(())
    }

    fn trusted_mode(metadata: &Metadata, uid: libc::uid_t) -> bool {
        // A trusted owner plus the sticky bit protects our entries even in a directory like /tmp.
        (metadata.uid() == 0 || metadata.uid() == uid)
            && (metadata.mode() & 0o022 == 0 || metadata.mode() & 0o1000 != 0)
    }

    #[cfg(target_os = "macos")]
    fn check_darwin_acl(directory: &std::fs::File) -> io::Result<()> {
        use std::ffi::{c_int, c_void};
        use std::os::fd::AsRawFd;
        use std::ptr;

        const ACL_FIRST_ENTRY: c_int = 0;
        const ACL_NEXT_ENTRY: c_int = -1;
        const ACL_EXTENDED_DENY: c_int = 2;
        unsafe extern "C" {
            fn acl_get_fd(fd: c_int) -> *mut c_void;
            fn acl_get_entry(acl: *mut c_void, entry_id: c_int, entry: *mut *mut c_void) -> c_int;
            fn acl_get_tag_type(entry: *mut c_void, tag: *mut c_int) -> c_int;
            fn acl_free(acl: *mut c_void) -> c_int;
        }

        // SAFETY: the open descriptor stays live. The ACL owns its entries until acl_free.
        unsafe {
            let acl = acl_get_fd(directory.as_raw_fd());
            if acl.is_null() {
                let error = io::Error::last_os_error();
                return if error.raw_os_error() == Some(libc::ENOENT) {
                    Ok(())
                } else {
                    Err(error)
                };
            }
            let mut id = ACL_FIRST_ENTRY;
            let mut entry = ptr::null_mut();
            let result = loop {
                if acl_get_entry(acl, id, &mut entry) != 0 {
                    let error = io::Error::last_os_error();
                    break if error.raw_os_error() == Some(libc::EINVAL) {
                        Ok(())
                    } else {
                        Err(error)
                    };
                }
                let mut tag = 0;
                if acl_get_tag_type(entry, &mut tag) != 0 || tag != ACL_EXTENDED_DENY {
                    break Err(unsafe_directory());
                }
                id = ACL_NEXT_ENTRY;
            };
            acl_free(acl);
            result
        }
    }
}

#[cfg(windows)]
mod platform {
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::mem::size_of_val;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::os::windows::io::AsRawHandle;
    use std::path::Path;

    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::Storage::FileSystem::{
        FileDispositionInfo, FileRenameInfo, SetFileInformationByHandle, DELETE,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_INFO, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_WRITE, FILE_READ_ATTRIBUTES, FILE_SHARE_READ,
        FILE_TRAVERSE,
    };

    use super::{unsafe_directory, write_and_sync};

    pub(super) fn publish(directory: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
        let ancestors: Vec<_> = directory.ancestors().collect();
        // Keep every component pinned without write/delete sharing until publication is complete.
        let pinned = ancestors
            .into_iter()
            .rev()
            .map(pin)
            .collect::<io::Result<Vec<_>>>()?;
        let destination = pinned.last().ok_or_else(unsafe_directory)?;
        let mut pending = tempfile::Builder::new().make_in(directory, |path| {
            OpenOptions::new()
                .write(true)
                .access_mode(FILE_GENERIC_WRITE | DELETE)
                .share_mode(0)
                .create_new(true)
                .open(path)
        })?;
        pending.disable_cleanup(true);
        let result = orchestrator_private_fs::restrict_to_owner(pending.path())
            .and_then(|()| write_and_sync(pending.as_file_mut(), bytes))
            .and_then(|()| rename_new(pending.as_file(), destination, name));
        if result.is_err() {
            let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
            // SAFETY: the file handle is live and disposition points to the complete input buffer.
            if unsafe {
                SetFileInformationByHandle(
                    pending.as_file().as_raw_handle(),
                    FileDispositionInfo,
                    (&raw const disposition).cast(),
                    size_of_val(&disposition) as u32,
                )
            } == 0
            {
                crate::api::record_internal_cause(
                    "cloud_work_save_cleanup",
                    &io::Error::last_os_error(),
                );
            }
        }
        result
    }

    fn pin(path: &Path) -> io::Result<File> {
        let directory = OpenOptions::new()
            .access_mode(FILE_TRAVERSE | FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        let metadata = directory.metadata()?;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(unsafe_directory());
        }
        if !metadata.is_dir() {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        Ok(directory)
    }

    fn rename_new(file: &File, directory: &File, name: &str) -> io::Result<()> {
        // FILE_RENAME_INFO has an inline variable-length UTF-16 name. Verified output names are ASCII, at most 80 bytes.
        #[repr(C)]
        struct RenameInfo {
            flags: u32,
            directory: HANDLE,
            name_bytes: u32,
            name: [u16; 81],
        }
        let mut rename = RenameInfo {
            flags: 0,
            directory: directory.as_raw_handle(),
            name_bytes: (name.len() * 2) as u32,
            name: [0; 81],
        };
        let slots = rename.name.get_mut(..name.len()).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "work output name is too long")
        })?;
        for (slot, byte) in slots.iter_mut().zip(name.bytes()) {
            *slot = u16::from(byte);
        }
        // SAFETY: both handles are live; the repr(C) buffer has the FILE_RENAME_INFO layout and a terminated name.
        if unsafe {
            SetFileInformationByHandle(
                file.as_raw_handle(),
                FileRenameInfo,
                (&raw const rename).cast(),
                size_of_val(&rename) as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}
