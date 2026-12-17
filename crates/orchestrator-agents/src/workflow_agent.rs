//! The pstack workflow agent every work attempt runs as, whatever the provider.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Agent id passed to `--agent` (Claude Code).
pub const AGENT_ID: &str = "pstack:workflow-agent";

/// Agent id passed to Copilot CLI's `--agent` via `--add-dir`. Copilot ignores `--plugin-dir` on
/// `--resume`, whereas `--add-dir` loads `<dir>/.github/agents/<id>.md` and `<dir>/.github/skills/`
/// on both fresh and resumed sessions. The `pstack-` prefix avoids colliding with a user's personal
/// `~/.copilot/agents/workflow-agent.md` and stays valid on Windows filenames.
pub const COPILOT_AGENT_ID: &str = "pstack-workflow-agent";

/// Environment variable overriding the pstack plugin directory in debug builds.
pub const PSTACK_DIR_ENV: &str = "AGENT_ORCH_PSTACK_DIR";

const AGENT_FILE: &str = "agents/workflow-agent.md";
const SKILL_FILE: &str = "workflow-router/SKILL.md";
/// The skill the staged plugin gives every run, named as its brief names it.
pub const SKILL_ID: &str = "workflow-router";

pub struct WorkflowAgent {
    /// Pstack plugin root, passed to `--plugin-dir`.
    pub plugin_dir: PathBuf,
    /// Instructions injected into Codex, which has no named agents.
    pub codex_instructions: String,
}

impl WorkflowAgent {
    /// Path to the workflow agent prompt file inside `plugin_dir`.
    pub fn agent_file(&self) -> PathBuf {
        self.plugin_dir.join(AGENT_FILE)
    }
}

/// The pstack plugin this build ships with, or `None` when it is missing.
pub fn locate() -> Option<WorkflowAgent> {
    let exe = std::env::current_exe().ok()?;
    let override_dir = std::env::var_os(PSTACK_DIR_ENV)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    resolve_for_mode(
        cfg!(debug_assertions),
        override_dir.as_deref(),
        &bundled_candidates(&exe),
        dev_bundled_dir().as_deref(),
    )
}

/// Candidate locations for the bundled pstack plugin relative to `exe_path`.
pub fn bundled_candidates(exe_path: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(dir) = exe_path.parent() {
        out.push(dir.join("pstack"));
        if cfg!(target_os = "macos") {
            out.push(dir.join("..").join("Resources").join("pstack"));
        }
    }
    out
}

/// Release builds read only the bundled plugin. Debug builds also honor the override, then the
/// bundle, then the vendored copy, so `cargo run` and the tests need no bundle.
fn resolve_for_mode(
    debug_build: bool,
    override_dir: Option<&Path>,
    bundled: &[PathBuf],
    dev_dir: Option<&Path>,
) -> Option<WorkflowAgent> {
    if !debug_build {
        return bundled.iter().find_map(|dir| plugin_at(dir));
    }
    override_dir
        .and_then(plugin_at)
        .or_else(|| bundled.iter().find_map(|dir| plugin_at(dir)))
        .or_else(|| dev_dir.and_then(plugin_at))
}

/// The vendored copy in the repo checkout. Release builds omit it, so the checkout path never
/// reaches the shipped binary.
#[cfg(debug_assertions)]
fn dev_bundled_dir() -> Option<PathBuf> {
    let checkout = Path::new(env!("CARGO_MANIFEST_DIR"));
    Some(checkout.join("../../apps/desktop/src-tauri/resources/pstack"))
}

#[cfg(not(debug_assertions))]
fn dev_bundled_dir() -> Option<PathBuf> {
    None
}

/// Copies `plugin` into `dest` and returns the copy as the workflow agent, so a run reads a
/// directory the daemon owns and the bundled plugin is never a path an agent can reach.
/// The source is only read.
pub fn stage(plugin: &WorkflowAgent, dest: &Path) -> io::Result<WorkflowAgent> {
    copy_tree(&plugin.plugin_dir, dest)?;
    ensure_copilot_layout(dest)?;
    plugin_at(dest).ok_or_else(|| io::Error::other("the staged plugin lacks a required file"))
}

/// Ensures `dir/.github/agents/<COPILOT_AGENT_ID>.md` and `dir/.github/skills/<skill>/` exist so
/// Copilot CLI discovers the staged agent and skills via `--add-dir` on both fresh and resumed
/// sessions. Idempotent so resumed pre-fix attempts can be upgraded in place.
pub fn ensure_copilot_layout(dir: &Path) -> io::Result<()> {
    let agents_dir = dir.join(".github").join("agents");
    let skills_dir = dir.join(".github").join("skills");
    fs::create_dir_all(&agents_dir)?;
    fs::create_dir_all(&skills_dir)?;
    let agent_dest = agents_dir.join(format!("{COPILOT_AGENT_ID}.md"));
    if !agent_dest.is_file() {
        fs::copy(dir.join(AGENT_FILE), &agent_dest)?;
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if name == ".github" || !entry.file_type()?.is_dir() {
            continue;
        }
        let src = entry.path();
        if src.join("SKILL.md").is_file() {
            let dest = skills_dir.join(&name);
            if !dest.join("SKILL.md").is_file() {
                copy_tree(&src, &dest)?;
            }
        }
    }
    Ok(())
}

/// Copies the files and directories under `from` into `to`. `fs::copy` refuses a link to a
/// directory, so the copy never follows a cycle.
fn copy_tree(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

/// A plugin root, only when both files the agent and its router read exist.
pub fn plugin_at(dir: &Path) -> Option<WorkflowAgent> {
    let agent = fs::read_to_string(dir.join(AGENT_FILE)).ok()?;
    let skill = dir.join(SKILL_FILE);
    if !skill.is_file() {
        return None;
    }
    Some(WorkflowAgent {
        plugin_dir: dir.to_path_buf(),
        codex_instructions: format!(
            "{}\n\nThe workflow-router skill is at {}; read it in full first.",
            body(&agent),
            skill.display()
        ),
    })
}

/// The agent prompt after its YAML frontmatter.
fn body(markdown: &str) -> &str {
    markdown
        .strip_prefix("---")
        .and_then(|rest| rest.split_once("\n---"))
        .map_or(markdown, |(_, text)| text)
        .trim()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A plugin root with the two files `plugin_at` requires.
    fn write_plugin(dir: &Path) {
        fs::create_dir_all(dir.join("agents")).unwrap();
        fs::create_dir_all(dir.join("workflow-router")).unwrap();
        fs::write(
            dir.join(AGENT_FILE),
            "---\nname: workflow-agent\n---\n\nRead the skill.\n",
        )
        .unwrap();
        fs::write(dir.join(SKILL_FILE), "# Router\n").unwrap();
    }

    #[test]
    fn release_build_resolves_only_the_bundled_plugin() {
        let root = tempfile::tempdir().unwrap();
        let bundled = root.path().join("bundled");
        let over = root.path().join("over");
        let dev = root.path().join("dev");
        for dir in [&bundled, &over, &dev] {
            write_plugin(dir);
        }

        let agent = resolve_for_mode(false, Some(&over), std::slice::from_ref(&bundled), Some(&dev));
        assert_eq!(agent.unwrap().plugin_dir, bundled);

        assert!(resolve_for_mode(false, Some(&over), &[], Some(&dev)).is_none());
    }

    #[test]
    fn debug_build_prefers_override_then_bundled_then_dev() {
        let root = tempfile::tempdir().unwrap();
        let bundled = root.path().join("bundled");
        let over = root.path().join("over");
        let dev = root.path().join("dev");
        for dir in [&bundled, &over, &dev] {
            write_plugin(dir);
        }

        let from_over =
            resolve_for_mode(true, Some(&over), std::slice::from_ref(&bundled), Some(&dev));
        assert_eq!(from_over.unwrap().plugin_dir, over);

        let from_bundled = resolve_for_mode(true, None, std::slice::from_ref(&bundled), Some(&dev));
        assert_eq!(from_bundled.unwrap().plugin_dir, bundled);

        let from_dev = resolve_for_mode(true, None, &[], Some(&dev));
        assert_eq!(from_dev.unwrap().plugin_dir, dev);
    }

    #[test]
    fn stage_copies_the_plugin_and_leaves_the_source_untouched() {
        let home = tempfile::tempdir().unwrap();
        let source = home.path().join("cache/0.10.0");
        write_plugin(&source);
        fs::create_dir_all(source.join("workflow-router/nested")).unwrap();
        fs::write(source.join("workflow-router/nested/extra.md"), "extra\n").unwrap();
        let plugin = plugin_at(&source).unwrap();
        let dest = home.path().join("status/plugin");

        let staged = stage(&plugin, &dest).unwrap();

        assert_eq!(staged.plugin_dir, dest);
        assert!(staged
            .codex_instructions
            .contains(&dest.join(SKILL_FILE).display().to_string()));
        assert_eq!(
            fs::read_to_string(dest.join("workflow-router/nested/extra.md")).unwrap(),
            "extra\n"
        );
        fs::write(dest.join(SKILL_FILE), "# Edited copy\n").unwrap();
        assert_eq!(
            fs::read_to_string(source.join(SKILL_FILE)).unwrap(),
            "# Router\n"
        );
        assert!(dest
            .join(format!(".github/agents/{COPILOT_AGENT_ID}.md"))
            .is_file());
        assert!(dest.join(".github/skills/workflow-router/SKILL.md").is_file());
        assert!(!dest.join(".github/skills/agents").exists());
    }

    #[test]
    fn ensure_copilot_layout_upgrades_pre_existing_stage_and_is_idempotent() {
        let home = tempfile::tempdir().unwrap();
        let staged = home.path().join("status/plugin");
        write_plugin(&staged);
        assert!(!staged.join(".github").exists());

        ensure_copilot_layout(&staged).unwrap();
        ensure_copilot_layout(&staged).unwrap();

        assert_eq!(
            fs::read_to_string(staged.join(format!(".github/agents/{COPILOT_AGENT_ID}.md")))
                .unwrap(),
            "---\nname: workflow-agent\n---\n\nRead the skill.\n"
        );
        assert_eq!(
            fs::read_to_string(staged.join(".github/skills/workflow-router/SKILL.md")).unwrap(),
            "# Router\n"
        );
    }

    #[test]
    fn none_when_a_required_file_is_missing() {
        let root = tempfile::tempdir().unwrap();
        let bundled = root.path().join("pstack");
        write_plugin(&bundled);
        fs::remove_file(bundled.join(SKILL_FILE)).unwrap();

        assert!(resolve_for_mode(false, None, &[bundled], None).is_none());
    }

    #[cfg(debug_assertions)]
    #[test]
    fn dev_bundled_dir_resolves_the_vendored_plugin() {
        let dev = dev_bundled_dir().unwrap();
        assert!(
            plugin_at(&dev).is_some(),
            "no vendored plugin at {}",
            dev.display()
        );
    }
}
