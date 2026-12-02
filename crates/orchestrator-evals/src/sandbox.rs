//! The `sandbox-exec` profile that wraps the daemon, so every descendant inherits it. The workflow profile denies all network,
//! loopback included, and allows only unix sockets. Reads are denied for the checkout, the other trial roots and the real
//! home's credential and tool directories. Writes are limited to the trial root, the declared scratch paths and `/dev`.
//! The permissive variant allows everything, so a boundary probe under it must show violations.

use crate::model::{Error, PreparedTrial, Result, SandboxVariant};
use std::path::Path;

/// The workflow profile. Each `@NAME@` marks a path that `render` fills in.
const TEMPLATE: &str = include_str!("../../../evals/sandbox/workflow.sb.tmpl");
/// The permissive profile. It allows everything.
const PERMISSIVE: &str = "(version 1)\n(allow default)\n";

/// Renders the profile for one trial. The profile quotes each path, so a path with a double quote or a backslash is
/// refused.
pub fn render(
    trial: &PreparedTrial,
    repo_root: &Path,
    home: &Path,
    variant: SandboxVariant,
) -> Result<String> {
    if variant == SandboxVariant::Permissive {
        return Ok(PERMISSIVE.to_owned());
    }
    let mut text = TEMPLATE.to_owned();
    let mce_root = home.join(".local/share/mce");
    let code_root = home.join("Code");
    let trial_group = trial
        .root
        .parent()
        .ok_or_else(|| Error::Message(format!("{} has no parent", trial.root.display())))?;
    let substitutions = [
        ("@TRIAL_ROOT@", trial.root.as_path()),
        ("@TRIAL_GROUP@", trial_group),
        ("@MCE_ROOT@", mce_root.as_path()),
        ("@REPO_ROOT@", repo_root),
        ("@CODE_ROOT@", code_root.as_path()),
        ("@HOME@", home),
    ];
    for (placeholder, path) in substitutions {
        let quoted = path
            .to_str()
            .filter(|text| !text.contains(['"', '\\']))
            .ok_or_else(|| {
                Error::Message(format!(
                    "{} cannot appear in a sandbox profile",
                    path.display()
                ))
            })?;
        text = text.replace(placeholder, quoted);
    }
    Ok(text)
}
