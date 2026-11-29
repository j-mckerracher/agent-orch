//! Secondmate SSH host contract and trust boundary (firstmate cutover step 10).
//!
//! A user-owned SSH host runs a worker (secondmate) over an explicit argv invocation without
//! moving authority, secrets, or merge rights to the remote host:
//! - Authority stays on the local daemon (approvals, grants, merge, SQLite store).
//! - The remote host receives only bounded task work and returns an untrusted candidate bundle
//!   or patch that the local daemon verifies before any landing or merge.
//! - Every host spec is validated strictly (no shell metacharacters, no ProxyCommand injection,
//!   explicit host/user/port/remote_repo).

use serde::{Deserialize, Serialize};

/// A user-owned SSH host target for running a secondmate worker.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SshHostTarget {
    /// Stable logical name for this host (e.g. "worker-b", "build-mac").
    pub id: String,
    /// Hostname or IP literal (no whitespace, no leading `-`, no shell metacharacters).
    pub host: String,
    /// Optional SSH username.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    /// Optional SSH port (defaults to 22 when `None`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// Absolute path of the repository checkout on the remote host.
    pub remote_repo: String,
}

/// Reason an [`SshHostTarget`] or remote command was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SshHostError {
    InvalidId,
    InvalidHost,
    InvalidUser,
    InvalidPort,
    InvalidRemoteRepo,
    AuthorityForbidden(&'static str),
}

/// Authority capabilities that are ALWAYS denied on a secondmate SSH host.
pub const REMOTE_FORBIDDEN_CAPABILITIES: &[&str] = &[
    "approval.resolve",
    "delivery.merge",
    "cli_permissions.grant",
    "cli_permissions.revoke",
    "settings.update",
];

fn is_safe_token(value: &str, max_len: usize) -> bool {
    !value.is_empty()
        && value.len() <= max_len
        && !value.starts_with('-')
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b':'))
}

fn is_safe_remote_path(value: &str) -> bool {
    value.starts_with('/')
        && value.len() <= 512
        && !value.contains("..")
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'-' | b'_'))
}

impl SshHostTarget {
    pub fn validate(&self) -> Result<(), SshHostError> {
        if !is_safe_token(&self.id, 64) {
            return Err(SshHostError::InvalidId);
        }
        if !is_safe_token(&self.host, 253) {
            return Err(SshHostError::InvalidHost);
        }
        if let Some(user) = &self.user {
            if !is_safe_token(user, 64) {
                return Err(SshHostError::InvalidUser);
            }
        }
        if self.port == Some(0) {
            return Err(SshHostError::InvalidPort);
        }
        if !is_safe_remote_path(&self.remote_repo) {
            return Err(SshHostError::InvalidRemoteRepo);
        }
        Ok(())
    }

    /// Builds a direct `ssh` argv (no shell interpolation, BatchMode=yes, no agent/port
    /// forwarding so local credentials and sockets are never exposed to the remote host).
    pub fn ssh_argv(&self, remote_argv: &[&str]) -> Result<Vec<String>, SshHostError> {
        self.validate()?;
        let mut argv = vec![
            "ssh".to_owned(),
            "-o".to_owned(),
            "BatchMode=yes".to_owned(),
            "-o".to_owned(),
            "ForwardAgent=no".to_owned(),
            "-o".to_owned(),
            "ClearAllForwardings=yes".to_owned(),
            "-o".to_owned(),
            "StrictHostKeyChecking=yes".to_owned(),
        ];
        if let Some(port) = self.port {
            argv.push("-p".to_owned());
            argv.push(port.to_string());
        }
        let destination = match &self.user {
            Some(user) => format!("{user}@{}", self.host),
            None => self.host.clone(),
        };
        argv.push("--".to_owned());
        argv.push(destination);
        for arg in remote_argv {
            argv.push((*arg).to_owned());
        }
        Ok(argv)
    }
}

/// Checks whether a remote secondmate may invoke `method`. Authority stays on the local daemon.
pub fn check_remote_method_allowed(method: &str) -> Result<(), SshHostError> {
    if let Some(&forbidden) = REMOTE_FORBIDDEN_CAPABILITIES.iter().find(|&&m| m == method) {
        return Err(SshHostError::AuthorityForbidden(forbidden));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cutover_10_ssh_secondmate_argv_and_authority_boundary() {
        let host = SshHostTarget {
            id: "worker-b".into(),
            host: "10.0.0.42".into(),
            user: Some("builder".into()),
            port: Some(2222),
            remote_repo: "/srv/repos/motif-mcao".into(),
        };
        let argv = host.ssh_argv(&["git", "status", "--short"]).unwrap();
        assert_eq!(argv[0], "ssh");
        assert!(argv.contains(&"ForwardAgent=no".to_owned()));
        assert!(argv.contains(&"ClearAllForwardings=yes".to_owned()));
        assert!(argv.contains(&"StrictHostKeyChecking=yes".to_owned()));
        assert!(argv.contains(&"builder@10.0.0.42".to_owned()));

        // Injection attempts via leading dash or path traversal are rejected.
        let mut bad_host = host.clone();
        bad_host.host = "-oProxyCommand=evil".into();
        assert_eq!(bad_host.validate(), Err(SshHostError::InvalidHost));

        let mut bad_repo = host.clone();
        bad_repo.remote_repo = "/srv/../../etc".into();
        assert_eq!(bad_repo.validate(), Err(SshHostError::InvalidRemoteRepo));

        // Authority methods are never delegated to a remote secondmate.
        for forbidden in REMOTE_FORBIDDEN_CAPABILITIES {
            assert_eq!(
                check_remote_method_allowed(forbidden),
                Err(SshHostError::AuthorityForbidden(forbidden))
            );
        }
        assert!(check_remote_method_allowed("tasks.report_progress").is_ok());
    }
}
