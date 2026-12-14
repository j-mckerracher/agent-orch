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
    use std::mem::{size_of, size_of_val};
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::os::windows::io::AsRawHandle;
    use std::path::Path;

    use windows_sys::Wdk::Storage::FileSystem::{
        FileRenameInformation, NtSetInformationFile, FILE_RENAME_INFORMATION,
    };
    use windows_sys::Win32::Foundation::RtlNtStatusToDosError;
    use windows_sys::Win32::Storage::FileSystem::{
        FileDispositionInfo, SetFileInformationByHandle, DELETE, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_DISPOSITION_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_GENERIC_WRITE, FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_TRAVERSE,
    };
    use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

    use super::{unsafe_directory, write_and_sync};

    pub(super) fn publish(directory: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
        let ancestors: Vec<_> = directory.ancestors().collect();
        // Keep every component pinned without write/delete sharing until publication is complete.
        let _pinned = ancestors
            .into_iter()
            .rev()
            .map(pin)
            .collect::<io::Result<Vec<_>>>()?;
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
            .and_then(|()| rename_new(pending.as_file(), name));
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

    fn rename_new(file: &File, name: &str) -> io::Result<()> {
        // A native same-directory rename avoids the directory write handle the Win32 wrapper opens,
        // which conflicts with the guards that prevent directory replacement.
        let name: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        let name_bytes = (name.len() - 1) * size_of::<u16>();
        let buffer_bytes = size_of::<FILE_RENAME_INFORMATION>() + name.len() * size_of::<u16>();
        let buffer_bytes = u32::try_from(buffer_bytes).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "work output name is too long")
        })?;
        let mut buffer = vec![0usize; (buffer_bytes as usize).div_ceil(size_of::<usize>())];
        let rename = buffer.as_mut_ptr().cast::<FILE_RENAME_INFORMATION>();
        let mut completion = IO_STATUS_BLOCK::default();
        // SAFETY: the pointer-aligned buffer holds FILE_RENAME_INFORMATION and the terminated UTF-16
        // basename. The source handle is synchronous; all buffers stay live until the call completes.
        unsafe {
            (*rename).Anonymous.ReplaceIfExists = false;
            (*rename).RootDirectory = std::ptr::null_mut();
            (*rename).FileNameLength = name_bytes as u32;
            std::ptr::copy_nonoverlapping(
                name.as_ptr(),
                (&raw mut (*rename).FileName).cast(),
                name.len(),
            );
            let status = NtSetInformationFile(
                file.as_raw_handle(),
                &mut completion,
                rename.cast(),
                buffer_bytes,
                FileRenameInformation,
            );
            if status != 0 {
                return Err(io::Error::from_raw_os_error(
                    RtlNtStatusToDosError(status) as i32
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn an_exclusive_staging_file_can_be_made_private_before_publication() {
        use std::os::windows::fs::OpenOptionsExt;

        use windows_sys::Win32::Storage::FileSystem::{DELETE, FILE_GENERIC_WRITE};

        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("pending");
        let file = fs::OpenOptions::new()
            .write(true)
            .access_mode(FILE_GENERIC_WRITE | DELETE)
            .share_mode(0)
            .create_new(true)
            .open(&path)
            .unwrap();

        orchestrator_private_fs::restrict_to_owner(&path).unwrap();

        drop(file);
        assert!(orchestrator_private_fs::is_owner_only(&path).unwrap());
    }

    #[test]
    fn a_maximum_length_output_name_saves_privately_in_a_unicode_directory() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("r\u{e9}sum\u{e9}");
        fs::create_dir(&directory).unwrap();
        let name = format!("{}.txt", "a".repeat(76));
        let path = directory.join(&name);

        publish(&directory, &name, b"complete report").unwrap();

        assert_eq!(fs::read(&path).unwrap(), b"complete report");
        assert!(orchestrator_private_fs::is_owner_only(&path).unwrap());
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 1);
    }
}
