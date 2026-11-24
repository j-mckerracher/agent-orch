//! Local-account pseudonym for the trusted identity an audit envelope carries.
//!
//! The HMAC key lives in the home-private directory, so one local account maps to one
//! `hmac-sha256:` user id per home and no two homes share a pseudonym. The account name is
//! hashed here and never leaves this module.

use std::fs;
use std::io;
use std::path::Path;

use hmac::{Hmac, KeyInit, Mac};
use orchestrator_private_fs::create_private_file;
use sha2_011::Sha256;

use crate::audit_envelope::{IdentitySource, ResolvedIdentity};

const KEY_FILE: &str = "local-identity.key";
const KEY_BYTES: usize = 32;

/// Why a local identity could not be resolved. Carries no key or account bytes.
#[derive(Debug, thiserror::Error)]
pub enum IdentityError {
    #[error("cannot read, create, or write the local identity key")]
    Key(#[source] io::Error),
    #[error("cannot generate the local identity key: {0}")]
    Random(getrandom::Error),
    #[error("the local identity key is not 32 bytes")]
    MalformedKey,
}

/// Resolves `account` to its pseudonymous identity, creating the home's key on first use.
pub fn resolve_local_identity(
    private_dir: &Path,
    account: &str,
) -> Result<ResolvedIdentity, IdentityError> {
    let key = load_or_create_key(&private_dir.join(KEY_FILE))?;
    Ok(ResolvedIdentity {
        user_id: pseudonym(&key, account),
        source: IdentitySource::LocalAccount,
    })
}

fn load_or_create_key(path: &Path) -> Result<[u8; KEY_BYTES], IdentityError> {
    match fs::read(path) {
        Ok(bytes) if !bytes.is_empty() => parse_key(bytes),
        Ok(_) => create_key(path),
        Err(error) if error.kind() == io::ErrorKind::NotFound => create_key(path),
        Err(error) => Err(IdentityError::Key(error)),
    }
}

fn parse_key(bytes: Vec<u8>) -> Result<[u8; KEY_BYTES], IdentityError> {
    bytes.try_into().map_err(|_| IdentityError::MalformedKey)
}

/// Publishes a fully written key with an exclusive hard link, so a concurrent first-time
/// resolver adopts the winner's key and a crash never leaves a partial key at `path`. An empty
/// file at `path` can only be debris from an earlier crash and is replaced.
fn create_key(path: &Path) -> Result<[u8; KEY_BYTES], IdentityError> {
    let mut key = [0_u8; KEY_BYTES];
    getrandom::fill(&mut key).map_err(IdentityError::Random)?;
    let staged = staged_key_path(path)?;
    create_private_file(&staged).map_err(IdentityError::Key)?;
    let published = fs::write(&staged, key)
        .map_err(IdentityError::Key)
        .and_then(|()| publish_staged_key(&staged, path, key));
    let _ = fs::remove_file(&staged);
    published
}

fn publish_staged_key(
    staged: &Path,
    path: &Path,
    key: [u8; KEY_BYTES],
) -> Result<[u8; KEY_BYTES], IdentityError> {
    match fs::hard_link(staged, path) {
        Ok(()) => Ok(key),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            let existing = fs::read(path).map_err(IdentityError::Key)?;
            if existing.is_empty() {
                fs::rename(staged, path).map_err(IdentityError::Key)?;
                Ok(key)
            } else {
                parse_key(existing)
            }
        }
        Err(error) => Err(IdentityError::Key(error)),
    }
}

fn staged_key_path(path: &Path) -> Result<std::path::PathBuf, IdentityError> {
    let mut suffix = [0_u8; 8];
    getrandom::fill(&mut suffix).map_err(IdentityError::Random)?;
    let suffix: String = suffix.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(path.with_file_name(format!("{KEY_FILE}.{suffix}.tmp")))
}

fn pseudonym(key: &[u8], account: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts keys of any length");
    mac.update(account.as_bytes());
    let hex: String = mac
        .finalize()
        .into_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("hmac-sha256:{hex}")
}

#[cfg(test)]
mod tests {
    use std::fs;

    use orchestrator_private_fs::is_owner_only;
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn pseudonym_is_hmac_sha256_of_the_account_under_the_key() {
        let key: Vec<u8> = (0_u8..32).collect();
        assert_eq!(
            pseudonym(&key, "local-user"),
            "hmac-sha256:a31122dec2d43f6b1ef8a6aba262b3928592639d4cd0d3b717838897199f95fc"
        );
    }

    #[test]
    fn resolving_twice_in_one_home_returns_the_same_user_id() {
        let home = TempDir::new().expect("create home");
        let first = resolve_local_identity(home.path(), "local-user").expect("first resolve");
        let second = resolve_local_identity(home.path(), "local-user").expect("second resolve");
        assert_eq!(first, second);
        assert_eq!(first.source, IdentitySource::LocalAccount);
    }

    #[test]
    fn two_homes_never_share_a_pseudonym_for_the_same_account() {
        let first_home = TempDir::new().expect("create first home");
        let second_home = TempDir::new().expect("create second home");
        let first = resolve_local_identity(first_home.path(), "local-user").expect("first home");
        let second = resolve_local_identity(second_home.path(), "local-user").expect("second home");
        assert_ne!(first.user_id, second.user_id);
    }

    #[test]
    fn new_key_file_is_owner_only_and_thirty_two_bytes() {
        let home = TempDir::new().expect("create home");
        resolve_local_identity(home.path(), "local-user").expect("resolve");
        let key_path = home.path().join(KEY_FILE);
        assert!(is_owner_only(&key_path).expect("read key mode"));
        assert_eq!(fs::read(&key_path).expect("read key").len(), KEY_BYTES);
    }

    #[test]
    fn concurrent_first_time_resolvers_share_one_key_and_leave_no_staged_files() {
        let home = TempDir::new().expect("create home");
        let barrier = std::sync::Barrier::new(8);
        let user_ids: Vec<String> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        barrier.wait();
                        resolve_local_identity(home.path(), "local-user")
                            .expect("resolve")
                            .user_id
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().expect("join"))
                .collect()
        });
        assert!(user_ids.windows(2).all(|pair| pair[0] == pair[1]));
        let key = fs::read(home.path().join(KEY_FILE)).expect("read key");
        assert_eq!(user_ids[0], pseudonym(&key, "local-user"));
        assert_eq!(fs::read_dir(home.path()).expect("list home").count(), 1);
    }

    #[test]
    fn zero_length_key_file_is_replaced_with_a_private_key() {
        let home = TempDir::new().expect("create home");
        let key_path = home.path().join(KEY_FILE);
        fs::write(&key_path, b"").expect("write empty key");
        let first = resolve_local_identity(home.path(), "local-user").expect("resolve");
        assert_eq!(fs::read(&key_path).expect("read key").len(), KEY_BYTES);
        assert!(is_owner_only(&key_path).expect("read key mode"));
        let second = resolve_local_identity(home.path(), "local-user").expect("resolve again");
        assert_eq!(first, second);
        assert_eq!(fs::read_dir(home.path()).expect("list home").count(), 1);
    }

    #[test]
    fn existing_key_is_never_rotated() {
        let home = TempDir::new().expect("create home");
        let key = [7_u8; KEY_BYTES];
        fs::write(home.path().join(KEY_FILE), key).expect("write key");
        let identity = resolve_local_identity(home.path(), "local-user").expect("resolve");
        assert_eq!(identity.user_id, pseudonym(&key, "local-user"));
        assert_eq!(fs::read(home.path().join(KEY_FILE)).expect("read key"), key);
    }

    #[test]
    fn malformed_key_file_refuses_instead_of_regenerating() {
        let home = TempDir::new().expect("create home");
        fs::write(home.path().join(KEY_FILE), b"short").expect("write key");
        let error = resolve_local_identity(home.path(), "local-user").expect_err("refuse key");
        assert!(matches!(error, IdentityError::MalformedKey));
    }
}
