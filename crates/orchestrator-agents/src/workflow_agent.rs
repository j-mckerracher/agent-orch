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
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    copy_tree(&plugin.plugin_dir, dest, false)?;
    ensure_copilot_layout(dest)?;
    plugin_at(dest).ok_or_else(|| io::Error::other("the staged plugin lacks a required file"))
}

/// Ensures `dir/.github/agents/<COPILOT_AGENT_ID>.md` and `dir/.github/skills/<skill>/` exist so
/// Copilot CLI discovers the staged agent and skills via `--add-dir` on both fresh and resumed
/// sessions. Idempotent so resumed pre-fix attempts can be upgraded in place, and refuses
/// symlinks or reparse points so a worker cannot redirect daemon writes outside `dir`.
pub fn ensure_copilot_layout(dir: &Path) -> io::Result<()> {
    require_real_dir(dir)?;
    let github_dir = dir.join(".github");
    let agents_dir = github_dir.join("agents");
    let skills_dir = github_dir.join("skills");
    ensure_real_dir(&github_dir)?;
    ensure_real_dir(&agents_dir)?;
    ensure_real_dir(&skills_dir)?;

    require_real_dir(&dir.join("agents"))?;
    let agent_src = dir.join(AGENT_FILE);
    require_real_file(&agent_src)?;
    let agent_dest = agents_dir.join(format!("{COPILOT_AGENT_ID}.md"));
    match reject_symlink(&agent_dest)? {
        None => copy_file(&agent_src, &agent_dest, true)?,
        Some(meta) if meta.is_file() => {}
        Some(_) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "staged Copilot agent destination is not a regular file",
            ));
        }
    }

    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if name == ".github" {
            continue;
        }
        let src = entry.path();
        let Some(meta) = reject_symlink(&src)? else {
            continue;
        };
        if !meta.is_dir() {
            continue;
        }
        let Some(skill_meta) = reject_symlink(&src.join("SKILL.md"))? else {
            continue;
        };
        if !skill_meta.is_file() {
            continue;
        }
        let dest = skills_dir.join(&name);
        if let Some(dest_meta) = reject_symlink(&dest)? {
            if !dest_meta.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "staged Copilot skill destination is not a directory",
                ));
            }
        }
        match reject_symlink(&dest.join("SKILL.md"))? {
            None => copy_tree(&src, &dest, true)?,
            Some(existing) if existing.is_file() => {}
            Some(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "staged Copilot skill file is not a regular file",
                ));
            }
        }
    }
    Ok(())
}

/// Returns `Ok(None)` when `path` does not exist, `Ok(Some(meta))` for a non-symlink entry, or
/// `InvalidInput` when `path` is a symlink or Windows reparse point.
fn reject_symlink(path: &Path) -> io::Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
        Ok(meta) => {
            if is_link_or_reparse(&meta) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "refusing to follow symlink or reparse point in staged plugin: {}",
                        path.display()
                    ),
                ));
            }
            Ok(Some(meta))
        }
    }
}

fn is_link_or_reparse(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

fn require_real_dir(path: &Path) -> io::Result<()> {
    match reject_symlink(path)? {
        Some(meta) if meta.is_dir() => Ok(()),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("expected real directory in staged plugin: {}", path.display()),
        )),
    }
}

fn require_real_file(path: &Path) -> io::Result<()> {
    match reject_symlink(path)? {
        Some(meta) if meta.is_file() => Ok(()),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("expected real file in staged plugin: {}", path.display()),
        )),
    }
}

fn ensure_real_dir(path: &Path) -> io::Result<()> {
    match reject_symlink(path)? {
        None => fs::create_dir(path),
        Some(meta) if meta.is_dir() => Ok(()),
        Some(_) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("expected directory in staged plugin: {}", path.display()),
        )),
    }
}

/// Copies the files and directories under `from` into `to` without following symlinks.
/// When `rewrite_copilot_agent_id` is true, markdown files replace `AGENT_ID` with
/// `COPILOT_AGENT_ID` so Copilot's `--add-dir` prompts reference the registered agent name.
fn copy_tree(from: &Path, to: &Path, rewrite_copilot_agent_id: bool) -> io::Result<()> {
    require_real_dir(from)?;
    ensure_real_dir(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let src = entry.path();
        let Some(meta) = reject_symlink(&src)? else {
            continue;
        };
        let target = to.join(entry.file_name());
        if meta.is_dir() {
            copy_tree(&src, &target, rewrite_copilot_agent_id)?;
        } else if meta.is_file() {
            copy_file(&src, &target, rewrite_copilot_agent_id)?;
        } else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("unsupported entry in staged plugin: {}", src.display()),
            ));
        }
    }
    Ok(())
}

fn copy_file(src: &Path, dest: &Path, rewrite_copilot_agent_id: bool) -> io::Result<()> {
    require_real_file(src)?;
    if let Some(meta) = reject_symlink(dest)? {
        if !meta.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("expected file destination in staged plugin: {}", dest.display()),
            ));
        }
    }
    if rewrite_copilot_agent_id && src.extension().and_then(|e| e.to_str()) == Some("md") {
        let content = fs::read_to_string(src)?;
        fs::write(dest, content.replace(AGENT_ID, COPILOT_AGENT_ID))
    } else {
        fs::copy(src, dest)?;
        Ok(())
    }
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
    fn ensure_copilot_layout_rewrites_agent_id_only_in_copilot_copies() {
        let home = tempfile::tempdir().unwrap();
        let staged = home.path().join("status/plugin");
        write_plugin(&staged);
        fs::write(
            staged.join(AGENT_FILE),
            format!("---\nname: workflow-agent\n---\n\nDelegate to `{AGENT_ID}`.\n"),
        )
        .unwrap();
        fs::create_dir_all(staged.join("workflow-router/playbooks")).unwrap();
        fs::write(
            staged.join("workflow-router/playbooks/multi-phase-plan.md"),
            format!("Spawn `{AGENT_ID}` for each slice.\n"),
        )
        .unwrap();

        ensure_copilot_layout(&staged).unwrap();

        assert!(fs::read_to_string(staged.join(AGENT_FILE))
            .unwrap()
            .contains(AGENT_ID));
        assert!(
            fs::read_to_string(staged.join("workflow-router/playbooks/multi-phase-plan.md"))
                .unwrap()
                .contains(AGENT_ID)
        );
        let copilot_agent =
            fs::read_to_string(staged.join(format!(".github/agents/{COPILOT_AGENT_ID}.md")))
                .unwrap();
        assert!(copilot_agent.contains(COPILOT_AGENT_ID));
        assert!(!copilot_agent.contains(AGENT_ID));
        let copilot_playbook = fs::read_to_string(
            staged.join(".github/skills/workflow-router/playbooks/multi-phase-plan.md"),
        )
        .unwrap();
        assert!(copilot_playbook.contains(COPILOT_AGENT_ID));
        assert!(!copilot_playbook.contains(AGENT_ID));
    }

    #[cfg(unix)]
    #[test]
    fn ensure_copilot_layout_rejects_symlinks_in_staged_plugin() {
        use std::os::unix::fs::symlink;

        let outside = tempfile::tempdir().unwrap();
        let victim = outside.path().join("victim");
        fs::create_dir_all(&victim).unwrap();

        let case_github = tempfile::tempdir().unwrap();
        let staged = case_github.path().join("plugin");
        write_plugin(&staged);
        symlink(&victim, staged.join(".github")).unwrap();
        let err = ensure_copilot_layout(&staged).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(!victim.join("agents").exists());

        let case_skill = tempfile::tempdir().unwrap();
        let staged = case_skill.path().join("plugin");
        write_plugin(&staged);
        fs::create_dir_all(staged.join(".github/skills")).unwrap();
        symlink(&victim, staged.join(".github/skills/workflow-router")).unwrap();
        let err = ensure_copilot_layout(&staged).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(!victim.join("SKILL.md").exists());

        let case_agent = tempfile::tempdir().unwrap();
        let staged = case_agent.path().join("plugin");
        write_plugin(&staged);
        fs::create_dir_all(staged.join(".github/agents")).unwrap();
        let victim_file = outside.path().join("pwned.md");
        symlink(
            &victim_file,
            staged.join(format!(".github/agents/{COPILOT_AGENT_ID}.md")),
        )
        .unwrap();
        let err = ensure_copilot_layout(&staged).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(!victim_file.exists());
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
