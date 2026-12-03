//! The `sandbox-exec` profiles that wrap the daemon, so every descendant inherits them. The workflow profile denies all network,
//! loopback included, and allows only unix sockets. The live profile allows outbound loopback for the controller's proxy and
//! unix sockets. Both deny reads of the checkout, the user's code tree, every trial root and the real home's credential and tool
//! directories, and both limit writes to the trial root, the declared scratch paths and `/dev`. The permissive variant allows
//! everything, so a boundary probe under it must show violations.

use crate::model::{Error, PreparedTrial, Result, SandboxVariant};
use std::path::Path;

/// The workflow profile. Each `@NAME@` marks a path that `render_root` fills in.
const WORKFLOW: &str = include_str!("../../../evals/sandbox/workflow.sb.tmpl");
/// The live profile, with the same markers.
const LIVE: &str = include_str!("../../../evals/sandbox/live.sb.tmpl");
/// The permissive profile. It allows everything.
const PERMISSIVE: &str = "(version 1)\n(allow default)\n";

/// Renders the profile for one trial.
pub fn render(
    trial: &PreparedTrial,
    repo_root: &Path,
    home: &Path,
    variant: SandboxVariant,
) -> Result<String> {
    render_root(&trial.root, repo_root, home, variant)
}

/// Renders the profile for a trial root. A judge root uses it too. Every path is quoted in the profile, so a path with a double
/// quote or a backslash is refused.
pub fn render_root(
    root: &Path,
    repo_root: &Path,
    home: &Path,
    variant: SandboxVariant,
) -> Result<String> {
    let template = match variant {
        SandboxVariant::Permissive => return Ok(PERMISSIVE.to_owned()),
        SandboxVariant::Workflow => WORKFLOW,
        SandboxVariant::Live => LIVE,
    };
    let mut text = template.to_owned();
    let mce_root = home.join(".local/share/mce");
    let code_root = home.join("Code");
    let trial_group = root
        .parent()
        .ok_or_else(|| Error::Message(format!("{} has no parent", root.display())))?;
    let substitutions = [
        ("@TRIAL_ROOT@", root),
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
