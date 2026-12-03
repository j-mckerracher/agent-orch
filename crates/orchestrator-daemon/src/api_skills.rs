//! Skills the user invokes from a message that starts with `/name`, as in Claude Code.
//!
//! A skill is a folder with a `SKILL.md`. The user's own skill folders come first (Claude Code,
//! `.agents`, OMP, Codex, Copilot), then the project's, then the skills of installed Claude Code
//! and OMP plugins, and the first skill of a name wins (Claude Code also gives personal skills
//! precedence over project skills). Chat turns run in an empty folder with few or no tools, so a
//! chat prompt carries the skill's text. A worker reads a copy in its status folder instead, the
//! way it reads its staged plugin and input files, so its prompt stays short.

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use super::conversation_agent::{claude_home, copilot_home, home_dir, sanitize};
use super::conversations::TargetParam;
use super::*;

/// Larger files are not offered: the prompt carries the whole skill.
const MAX_SKILL_BYTES: u64 = 128 * 1024;

/// The folder under a worker's status folder that holds copies of the skills it was asked to use.
pub(crate) const STAGED_SKILLS_DIR: &str = "invoked-skills";

pub(crate) const SKILL_BEGIN: &str = "=== INVOKED SKILL ===";
pub(crate) const SKILL_END: &str = "=== END INVOKED SKILL ===";

#[derive(Debug, PartialEq)]
pub(crate) struct Skill {
    pub name: String,
    pub description: String,
    pub file: PathBuf,
}

/// A folder skills are read from: a folder of skill folders, or one skill folder itself.
pub(crate) struct SkillRoot {
    pub dir: PathBuf,
    /// Set for a project's folders: a skill there must resolve inside the project, so a link in
    /// a cloned repository cannot put another file into the prompt. The user's own folders and
    /// installed plugins are often links, so they are not confined.
    pub within: Option<PathBuf>,
}

impl SkillRoot {
    fn open(dir: PathBuf) -> Self {
        Self { dir, within: None }
    }
}

/// An installed plugin and the folders its manifest names as skill folders. The skills inventory
/// lists each plugin as one root; `roots_from` reads each folder as a skill root.
pub(crate) struct PluginFolder {
    /// The `name@marketplace` key of the index, or the npm package name.
    pub(crate) key: String,
    pub(crate) install: PathBuf,
    /// Declared skill folders in manifest order: a folder of skill folders, or one skill folder.
    pub(crate) dirs: Vec<PathBuf>,
    pub(crate) kind: PluginKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PluginKind {
    Claude,
    Omp,
}

/// Where each tool keeps the user's files.
pub(crate) struct Homes {
    /// The user's home folder.
    pub(crate) home: PathBuf,
    pub(crate) claude: PathBuf,
    pub(crate) agents: PathBuf,
    pub(crate) omp: PathBuf,
    /// `PI_CODING_AGENT_DIR`, else `~/.omp/agent`.
    pub(crate) omp_agent: PathBuf,
    /// `CODEX_HOME`, else `~/.codex`.
    pub(crate) codex: PathBuf,
    pub(crate) copilot: PathBuf,
}

impl Homes {
    pub(crate) fn from_env() -> Option<Self> {
        let home = home_dir()?;
        let omp = home.join(".omp");
        Some(Self {
            claude: claude_home()?,
            agents: home.join(".agents"),
            omp_agent: env_dir("PI_CODING_AGENT_DIR").unwrap_or_else(|| omp.join("agent")),
            codex: env_dir("CODEX_HOME").unwrap_or_else(|| home.join(".codex")),
            copilot: copilot_home()?,
            omp,
            home,
        })
    }
}

fn env_dir(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// A registered project's folder, when it is on disk.
pub(crate) fn project_dir(project_id: &str) -> Option<PathBuf> {
    Some(PathBuf::from(project_id)).filter(|dir| dir.is_dir())
}

/// The folders skills are read from, in precedence order, for a message about `project`.
pub(crate) fn skill_roots(project: Option<&Path>) -> Vec<SkillRoot> {
    roots_from(Homes::from_env().as_ref(), project)
}

fn roots_from(homes: Option<&Homes>, project: Option<&Path>) -> Vec<SkillRoot> {
    let mut roots = Vec::new();
    if let Some(homes) = homes {
        roots.extend(
            [
                homes.claude.join("skills"),
                homes.agents.join("skills"),
                homes.omp_agent.join("skills"),
                homes.omp_agent.join("managed-skills"),
                homes.codex.join("skills"),
                homes.copilot.join("skills"),
            ]
            .map(SkillRoot::open),
        );
    }
    if let Some(project) = project {
        for tool in [".claude", ".agents", ".omp", ".github"] {
            roots.push(SkillRoot {
                dir: project.join(tool).join("skills"),
                within: Some(project.to_path_buf()),
            });
        }
    }
    if let Some(homes) = homes {
        for plugin in plugin_folders(homes, project) {
            roots.extend(plugin.dirs.into_iter().map(|dir| SkillRoot {
                dir,
                within: Some(plugin.install.clone()),
            }));
        }
    }
    roots
}

/// The installed plugins a message may read skills from: Claude Code's and OMP's installed
/// plugins and OMP's npm plugins. Shared with the skills inventory, which lists each one as a root.
pub(crate) fn plugin_folders(homes: &Homes, project: Option<&Path>) -> Vec<PluginFolder> {
    let mut found = Vec::new();
    // OMP installs a project-scope plugin in the project's own registry. That file comes
    // from the repository, so its plugins must live in the project or in OMP's plugin folder.
    let mut indexes = vec![(homes.omp.join("plugins"), Vec::new())];
    if let Some(project) = project {
        let allowed: Vec<PathBuf> = [project.to_path_buf(), homes.omp.join("plugins")]
            .iter()
            .filter_map(|dir| fs::canonicalize(dir).ok())
            .collect();
        // An empty list would allow every folder, so such a registry is not read at all.
        if !allowed.is_empty() {
            indexes.push((project.join(".omp").join("plugins"), allowed));
        }
    }
    let settings = read_json(&homes.claude.join("settings.json"));
    let blocked = read_json(&homes.claude.join("plugins").join("blocklist.json"));
    let claude_off = |key: &str| {
        settings
            .as_ref()
            .and_then(|s| s.get("enabledPlugins")?.get(key))
            == Some(&Value::Bool(false))
            || blocked
                .as_ref()
                .and_then(|b| b.get("plugins")?.as_array())
                .is_some_and(|list| list.iter().any(|entry| entry["plugin"] == key))
    };
    installed_plugins(
        &homes.claude.join("plugins").join("installed_plugins.json"),
        project,
        &claude_off,
        &[],
        PluginKind::Claude,
        &mut found,
    );
    let omp_plugins = homes.omp.join("plugins");
    let lock = read_json(&omp_plugins.join("omp-plugins.lock.json"));
    // OMP's lock names a marketplace plugin by its bare name, the part before `@`. An npm
    // scope also starts with `@`, so only a later `@` ends the name.
    let omp_off = |key: &str| {
        let name = key
            .rsplit_once('@')
            .filter(|(name, _)| !name.is_empty())
            .map_or(key, |(name, _)| name);
        lock.as_ref()
            .and_then(|l| l.get("plugins")?.get(name)?.get("enabled"))
            == Some(&Value::Bool(false))
    };
    for (index, allowed) in indexes {
        installed_plugins(
            &index.join("installed_plugins.json"),
            project,
            &omp_off,
            &allowed,
            PluginKind::Omp,
            &mut found,
        );
    }
    npm_plugins(&omp_plugins, &omp_off, &mut found);
    found
}

/// The skill folders of each plugin an `installed_plugins.json` lists (Claude Code and OMP share
/// the format): the plugin's `skills` folder and whatever its manifest names. A plugin the user
/// turned off, or installed for another project, is skipped. A non-empty `allowed` lists the only
/// canonical folders a plugin may be installed in.
fn installed_plugins(
    index: &Path,
    project: Option<&Path>,
    off: &dyn Fn(&str) -> bool,
    allowed: &[PathBuf],
    kind: PluginKind,
    found: &mut Vec<PluginFolder>,
) {
    let Some(index) = read_json(index) else {
        return;
    };
    let Some(plugins) = index.get("plugins").and_then(Value::as_object) else {
        return;
    };
    for (key, installs) in plugins {
        if off(key) {
            continue;
        }
        for install in installs.as_array().into_iter().flatten() {
            // A project root is canonical, so a registry that spells it through a link still
            // names it. A path that cannot be resolved names no project this message is about.
            let elsewhere = install
                .get("projectPath")
                .and_then(Value::as_str)
                .is_some_and(|path| {
                    let here = project.and_then(|p| fs::canonicalize(p).ok());
                    here.is_none() || here != fs::canonicalize(path).ok()
                });
            let Some(root) = install.get("installPath").and_then(Value::as_str) else {
                continue;
            };
            let outside = !allowed.is_empty()
                && !fs::canonicalize(root)
                    .is_ok_and(|root| allowed.iter().any(|dir| root.starts_with(dir)));
            if elsewhere || outside {
                continue;
            }
            let root = Path::new(root);
            let manifest = read_json(&root.join(".claude-plugin").join("plugin.json"));
            let listed = manifest.as_ref().and_then(|m| m.get("skills"));
            let mut dirs = declared_dirs(root, Some(&Value::from("skills")));
            dirs.extend(declared_dirs(root, listed));
            found.push(PluginFolder {
                key: key.clone(),
                install: root.to_path_buf(),
                dirs,
                kind,
            });
        }
    }
}

/// OMP's npm plugins: each dependency of `plugins/package.json` that the user has not turned off
/// and whose own `package.json` names skill folders under `omp` or `pi`.
fn npm_plugins(plugins: &Path, off: &dyn Fn(&str) -> bool, found: &mut Vec<PluginFolder>) {
    let Some(index) = read_json(&plugins.join("package.json")) else {
        return;
    };
    let Some(dependencies) = index.get("dependencies").and_then(Value::as_object) else {
        return;
    };
    for name in dependencies.keys().filter(|name| !off(name)) {
        let root = plugins.join("node_modules").join(name);
        let Some(package) = read_json(&root.join("package.json")) else {
            continue;
        };
        let skills = ["omp", "pi"]
            .iter()
            .find_map(|key| package.get(*key)?.get("skills"));
        found.push(PluginFolder {
            key: name.clone(),
            dirs: declared_dirs(&root, skills),
            install: root,
            kind: PluginKind::Omp,
        });
    }
}

/// The folders a manifest's `skills` value names: one path or a list, relative to the plugin
/// `root`. A skill must resolve inside the plugin, so a manifest cannot reach other files.
pub(crate) fn declared_dirs(root: &Path, skills: Option<&Value>) -> Vec<PathBuf> {
    let paths: Vec<&str> = match skills {
        Some(Value::String(path)) => vec![path.as_str()],
        Some(Value::Array(paths)) => paths.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    };
    paths.into_iter().map(|path| root.join(path)).collect()
}

pub(crate) fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

/// Every skill under `roots`, sorted by name. A name an earlier root already has is skipped.
pub(crate) fn discover(roots: &[SkillRoot]) -> Vec<Skill> {
    let mut skills = BTreeMap::new();
    for root in roots {
        let within = match &root.within {
            Some(dir) => match fs::canonicalize(dir) {
                Ok(dir) => Some(dir),
                Err(_) => continue,
            },
            None => None,
        };
        let folders = if root.dir.join("SKILL.md").is_file() {
            vec![root.dir.clone()]
        } else {
            let Ok(entries) = fs::read_dir(&root.dir) else {
                continue;
            };
            // Sorted, so two folders that declare one name resolve the same way on every machine.
            let mut folders: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
            folders.sort();
            folders
        };
        for folder in folders {
            if let Some(skill) = read_skill(&folder, within.as_deref()) {
                skills.entry(skill.name.clone()).or_insert(skill);
            }
        }
    }
    skills.into_values().collect()
}

/// The skill a message invokes: its first word is `/name` for a known skill. Any other message
/// that starts with `/`, such as a path, invokes nothing.
fn invoked(roots: &[SkillRoot], text: &str) -> Option<Skill> {
    let name = text
        .strip_prefix('/')?
        .split(char::is_whitespace)
        .next()
        .filter(|name| !name.is_empty())?;
    discover(roots).into_iter().find(|skill| skill.name == name)
}

fn block(skill: &Skill) -> Option<String> {
    let markdown = fs::read_to_string(&skill.file).ok()?;
    let name = &skill.name;
    let folder = skill.file.parent()?.display();
    Some(sanitize(&format!(
        "{SKILL_BEGIN}\nThe user invoked the {name} skill by starting the current message with \
         /{name}. Follow the skill for that message. Relative paths in it start at {folder}.\n\n\
         {}\n{SKILL_END}",
        after_frontmatter(&markdown)
    )))
}

/// The prompt block for a message that invokes a skill, else `None`.
pub(crate) fn invocation(roots: &[SkillRoot], text: &str) -> Option<String> {
    block(&invoked(roots, text)?)
}

/// A steer goes into a running session, which no command line bounds, so it carries the whole
/// skill ahead of the message.
pub(crate) fn with_skill(roots: &[SkillRoot], text: &str) -> String {
    match invocation(roots, text) {
        Some(block) => format!("{block}\n\n{text}"),
        None => text.to_owned(),
    }
}

/// What a worker reads for the user's message: the message, then a line telling it to read a copy
/// of the invoked skill staged in `staged` (its status folder's [`STAGED_SKILLS_DIR`]). When the
/// copy cannot be made, the line names the skill's own file.
pub(crate) fn worker_message(roots: &[SkillRoot], text: &str, staged: &Path) -> String {
    let Some(skill) = invoked(roots, text) else {
        return text.to_owned();
    };
    // The name may hold characters a file name cannot, such as `\` on Windows.
    let file_name: String = skill
        .name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "-_.".contains(c) {
                c
            } else {
                '-'
            }
        })
        .collect();
    let copy = staged.join(format!("{file_name}.md"));
    let read = match fs::create_dir_all(staged).and_then(|()| fs::copy(&skill.file, &copy)) {
        Ok(_) => copy,
        Err(_) => skill.file.clone(),
    };
    let name = &skill.name;
    let folder = skill.file.parent().unwrap_or(&skill.file).display();
    format!(
        "{text}\n\nThe user invoked the {name} skill by starting this message with /{name}. Read \
         {} in full first and follow it for this message. Relative paths in it start at {folder}.",
        read.display()
    )
}

/// The skill in `folder`: its frontmatter `name` (else the folder name) and `description`.
/// `None` when `SKILL.md` is missing, too large or resolves outside `within`, or the name holds
/// a space or a slash.
fn read_skill(folder: &Path, within: Option<&Path>) -> Option<Skill> {
    let file = folder.join("SKILL.md");
    if let Some(within) = within {
        if !fs::canonicalize(&file).ok()?.starts_with(within) {
            return None;
        }
    }
    let metadata = fs::metadata(&file).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_SKILL_BYTES {
        return None;
    }
    let mut lines = BufReader::new(fs::File::open(&file).ok()?)
        .lines()
        .map_while(Result::ok);
    let mut name = None;
    let mut description = String::new();
    if lines.next().is_some_and(|line| line.trim_end() == "---") {
        // Set after `description: >` (or `|`), whose text is on the indented lines that follow.
        let mut folded = false;
        for line in lines {
            if line.trim_end() == "---" {
                break;
            }
            if folded && line.starts_with([' ', '\t']) {
                if !description.is_empty() {
                    description.push(' ');
                }
                description.push_str(line.trim());
                continue;
            }
            folded = false;
            if let Some(value) = line.strip_prefix("name:") {
                name = Some(unquote(value).to_owned());
            } else if let Some(value) = line.strip_prefix("description:") {
                let value = unquote(value);
                folded = value.is_empty() || value.starts_with(['>', '|']);
                if !folded {
                    value.clone_into(&mut description);
                }
            }
        }
    }
    let name = name
        .filter(|name| !name.is_empty())
        .or_else(|| Some(folder.file_name()?.to_str()?.to_owned()))?;
    (!name.is_empty() && !name.contains(|c: char| c.is_whitespace() || c == '/')).then_some(Skill {
        name,
        description,
        file,
    })
}

fn unquote(value: &str) -> &str {
    let value = value.trim();
    ['"', '\'']
        .iter()
        .find_map(|quote| value.strip_prefix(*quote)?.strip_suffix(*quote))
        .unwrap_or(value)
}

fn after_frontmatter(markdown: &str) -> &str {
    markdown
        .strip_prefix("---")
        .and_then(|rest| rest.split_once("\n---"))
        .map_or(markdown, |(_, body)| body)
        .trim()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConversationSkillsParams {
    target: TargetParam,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskSkillsParams {
    task_id: String,
}

fn skills_json(roots: &[SkillRoot]) -> Value {
    let skills: Vec<Value> = discover(roots)
        .into_iter()
        .map(|skill| json!({ "name": skill.name, "description": skill.description }))
        .collect();
    json!({ "skills": skills })
}

impl DaemonApi {
    /// `conversations.skills`: the skills a message to the conversation can invoke with `/name`.
    pub(super) fn conversations_skills(&self, params: Value) -> Result<Value, RpcError> {
        let request: ConversationSkillsParams = parse_params(params)?;
        let target = request.target.to_store();
        self.conversations.require_target(&target)?;
        let project = super::conversation_runtime::full_turn_working_dir(&self.store, &target);
        Ok(skills_json(&skill_roots(project.as_deref())))
    }

    /// `tasks.skills`: the skills a message to the task's worker can invoke with `/name`.
    pub(super) fn tasks_skills(&self, params: Value) -> Result<Value, RpcError> {
        let request: TaskSkillsParams = parse_params(params)?;
        let task = self.store.get(&request.task_id).map_err(map_store_error)?;
        let project = project_dir(&task.contract.project_id);
        Ok(skills_json(&skill_roots(project.as_deref())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_skill(root: &Path, folder: &str, markdown: &str) -> PathBuf {
        let dir = root.join(folder);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("SKILL.md"), markdown).unwrap();
        dir
    }

    fn summary(skills: &[Skill]) -> Vec<(&str, &str)> {
        skills
            .iter()
            .map(|skill| (skill.name.as_str(), skill.description.as_str()))
            .collect()
    }

    fn user_root(dir: &Path) -> SkillRoot {
        SkillRoot::open(dir.to_path_buf())
    }

    fn write_json(path: &Path, value: Value) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, value.to_string()).unwrap();
    }

    #[test]
    fn every_tool_folder_the_project_and_installed_plugins_are_read_in_precedence_order() {
        let dir = tempfile::tempdir().unwrap();
        let at = |path: &str| dir.path().join(path);
        let homes = Homes {
            home: at("home"),
            claude: at("claude"),
            agents: at("agents"),
            omp: at("omp"),
            omp_agent: at("omp/agent"),
            codex: at("codex"),
            copilot: at("copilot"),
        };
        let project = at("project");
        let skill = |root: &str, folder: &str, description: &str| {
            write_skill(
                &at(root),
                folder,
                &format!("---\nname: {folder}\ndescription: {description}\n---\n"),
            );
        };
        skill("claude/skills", "shared", "Claude wins.");
        skill("agents/skills", "agents-skill", "Agents.");
        skill("omp/agent/skills", "omp-skill", "OMP.");
        skill("omp/agent/managed-skills", "managed", "Managed.");
        skill("codex/skills", "codex-skill", "Codex.");
        skill("copilot/skills", "copilot-skill", "Copilot.");
        skill("copilot/skills", "shared", "Copilot loses.");
        skill("project/.omp/skills", "project-omp", "Project OMP.");
        skill(
            "project/.github/skills",
            "project-github",
            "Project Copilot.",
        );
        skill("cc-plugin/skills", "cc-plugin-skill", "Claude plugin.");
        skill(
            "other-plugin/skills",
            "other-project",
            "Another project's plugin.",
        );
        skill("hve/router", "claude-code", "Listed by the manifest.");
        skill(
            "omp/plugins/node_modules/pkg/skills",
            "npm-skill",
            "OMP npm plugin.",
        );
        skill(
            "omp/plugins/node_modules/dep/skills",
            "undeclared",
            "Not declared.",
        );
        skill("here-plugin/skills", "here-skill", "This project's plugin.");
        skill(
            "omp/plugins/cache/project-omp-plugin/skills",
            "project-plugin",
            "OMP project scope.",
        );
        skill("escape/skills", "escaped", "Outside the project and OMP.");
        let scoped = |path: &str| json!([{"scope": "project", "projectPath": &project, "installPath": at(path)}]);
        write_json(
            &at("project/.omp/plugins/installed_plugins.json"),
            json!({"plugins": {
                "p@m": scoped("omp/plugins/cache/project-omp-plugin"),
                "e@m": scoped("escape"),
            }}),
        );
        skill("off-plugin/skills", "off-skill", "Turned off.");
        skill("blocked-plugin/skills", "blocked-skill", "Blocked.");
        skill(
            "omp/plugins/node_modules/@scope/on/s",
            "scoped-skill",
            "Scoped.",
        );
        skill(
            "omp/plugins/node_modules/@scope/off/s",
            "scoped-off",
            "Scoped, off.",
        );
        let plugin = |path: &str| json!([{"installPath": at(path)}]);
        write_json(
            &at("claude/plugins/installed_plugins.json"),
            json!({"version": 2, "plugins": {
                "a@market": [{"scope": "user", "installPath": at("cc-plugin")}],
                "b@market": [{"scope": "project", "projectPath": at("elsewhere"),
                              "installPath": at("other-plugin")}],
                "here@market": [{"scope": "project", "projectPath": &project,
                                 "installPath": at("here-plugin")}],
                "off@market": plugin("off-plugin"),
                "blocked@market": plugin("blocked-plugin"),
            }}),
        );
        write_json(
            &at("claude/settings.json"),
            json!({"enabledPlugins": {"off@market": false, "a@market": true}}),
        );
        write_json(
            &at("claude/plugins/blocklist.json"),
            json!({"plugins": [{"plugin": "blocked@market", "reason": "test"}]}),
        );
        write_json(
            &at("omp/plugins/installed_plugins.json"),
            json!({"version": 2, "plugins": {"hve@mayo": plugin("hve")}}),
        );
        write_json(
            &at("hve/.claude-plugin/plugin.json"),
            json!({"name": "hve", "skills": ["./router/claude-code"]}),
        );
        write_json(
            &at("omp/plugins/package.json"),
            json!({"dependencies": {"pkg": "1", "dep": "1", "@scope/on": "1", "@scope/off": "1"}}),
        );
        write_json(
            &at("omp/plugins/omp-plugins.lock.json"),
            json!({"plugins": {"hve": {"enabled": true}, "@scope/off": {"enabled": false}}}),
        );
        write_json(
            &at("omp/plugins/node_modules/pkg/package.json"),
            json!({"name": "pkg", "pi": {"skills": "./skills"}}),
        );
        write_json(
            &at("omp/plugins/node_modules/dep/package.json"),
            json!({"name": "dep"}),
        );
        for scoped in ["on", "off"] {
            write_json(
                &at(&format!(
                    "omp/plugins/node_modules/@scope/{scoped}/package.json"
                )),
                json!({"omp": {"skills": ["./s"]}}),
            );
        }

        let skills = discover(&roots_from(Some(&homes), Some(&project)));
        assert_eq!(
            summary(&skills),
            [
                ("agents-skill", "Agents."),
                ("cc-plugin-skill", "Claude plugin."),
                ("claude-code", "Listed by the manifest."),
                ("codex-skill", "Codex."),
                ("copilot-skill", "Copilot."),
                ("here-skill", "This project's plugin."),
                ("managed", "Managed."),
                ("npm-skill", "OMP npm plugin."),
                ("omp-skill", "OMP."),
                ("project-github", "Project Copilot."),
                ("project-omp", "Project OMP."),
                ("project-plugin", "OMP project scope."),
                ("scoped-skill", "Scoped."),
                ("shared", "Claude wins."),
            ]
        );
    }

    #[test]
    fn a_worker_message_points_at_a_staged_copy_of_the_skill() {
        let root = tempfile::tempdir().unwrap();
        let folder = write_skill(root.path(), "ship", "---\nname: ship\n---\nShip steps.");
        write_skill(root.path(), "odd", "---\nname: a\\b\n---\nOdd name.");
        let status = tempfile::tempdir().unwrap();
        let staged = status.path().join(STAGED_SKILLS_DIR);
        let roots = [user_root(root.path())];

        assert_eq!(
            worker_message(&roots, "/ship the fix", &staged),
            format!(
                "/ship the fix\n\nThe user invoked the ship skill by starting this message with \
                 /ship. Read {} in full first and follow it for this message. Relative paths in \
                 it start at {}.",
                staged.join("ship.md").display(),
                folder.display()
            )
        );
        assert_eq!(
            fs::read_to_string(staged.join("ship.md")).unwrap(),
            "---\nname: ship\n---\nShip steps."
        );
        assert!(worker_message(&roots, "/a\\b go", &staged).contains("a-b.md"));
        assert_eq!(
            worker_message(&roots, "/missing now", &staged),
            "/missing now"
        );
    }

    #[test]
    fn discovery_reads_names_and_descriptions_and_the_first_root_wins() {
        let user = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        write_skill(
            user.path(),
            "ship",
            "---\nname: ship\ndescription: \"Ship it.\"\n---\nBody",
        );
        write_skill(
            user.path(),
            "dir-name",
            "---\ndescription: >\n  Folded over\n  two lines.\nallowed-tools: Read\n---\n",
        );
        write_skill(user.path(), "no-frontmatter", "Just text.");
        write_skill(user.path(), "spaced", "---\nname: two words\n---\n");
        fs::create_dir_all(user.path().join("empty")).unwrap();
        write_skill(
            project.path(),
            "ship",
            "---\nname: ship\ndescription: Project copy.\n---\n",
        );
        write_skill(
            project.path(),
            "local",
            "---\nname: 'local'\ndescription: Here only.\n---\n",
        );

        let roots = [
            user_root(user.path()),
            SkillRoot {
                dir: project.path().to_path_buf(),
                within: Some(project.path().to_path_buf()),
            },
            user_root(&project.path().join("missing")),
        ];
        assert_eq!(
            summary(&discover(&roots)),
            [
                ("dir-name", "Folded over two lines."),
                ("local", "Here only."),
                ("no-frontmatter", ""),
                ("ship", "Ship it."),
            ]
        );
    }

    #[test]
    fn a_skill_over_the_size_limit_is_not_offered() {
        let root = tempfile::tempdir().unwrap();
        let big = format!(
            "---\nname: big\n---\n{}",
            "x".repeat(MAX_SKILL_BYTES as usize)
        );
        write_skill(root.path(), "big", &big);
        assert_eq!(discover(&[user_root(root.path())]), []);
    }

    #[cfg(unix)]
    #[test]
    fn a_project_skill_linking_outside_the_project_is_not_offered_but_a_user_link_is() {
        use std::os::unix::fs::symlink;
        let outside = tempfile::tempdir().unwrap();
        let secret = outside.path().join("secret.txt");
        fs::write(&secret, "not a skill").unwrap();
        let project = tempfile::tempdir().unwrap();
        let skills = project.path().join(".claude").join("skills");
        for (folder, target) in [
            ("leak", secret.clone()),
            ("inner", project.path().join("notes.md")),
        ] {
            fs::create_dir_all(skills.join(folder)).unwrap();
            symlink(target, skills.join(folder).join("SKILL.md")).unwrap();
        }
        fs::write(project.path().join("notes.md"), "Inner notes.").unwrap();
        let user = tempfile::tempdir().unwrap();
        fs::create_dir_all(user.path().join("linked")).unwrap();
        symlink(&secret, user.path().join("linked").join("SKILL.md")).unwrap();

        let roots = [
            user_root(user.path()),
            SkillRoot {
                dir: skills,
                within: Some(project.path().to_path_buf()),
            },
        ];
        assert_eq!(summary(&discover(&roots)), [("inner", ""), ("linked", "")]);
    }

    #[test]
    fn a_leading_skill_name_brings_the_skill_text_and_its_folder() {
        let root = tempfile::tempdir().unwrap();
        let folder = write_skill(
            root.path(),
            "ship",
            "---\nname: ship\ndescription: Ship it.\n---\n\n# Ship\nRun scripts/go.sh.\n",
        );
        let block = invocation(&[user_root(root.path())], "/ship the login fix").unwrap();
        assert_eq!(
            block,
            format!(
                "{SKILL_BEGIN}\nThe user invoked the ship skill by starting the current message \
                 with /ship. Follow the skill for that message. Relative paths in it start at {}.\
                 \n\n# Ship\nRun scripts/go.sh.\n{SKILL_END}",
                folder.display()
            )
        );
    }

    #[test]
    fn only_a_leading_known_skill_name_invokes_a_skill() {
        let root = tempfile::tempdir().unwrap();
        write_skill(root.path(), "ship", "---\nname: ship\n---\nBody");
        let roots = [user_root(root.path())];
        assert!(invocation(&roots, "/ship").is_some());
        assert!(invocation(&roots, "/ship\nwith detail").is_some());
        for text in [
            "ship it",
            "please /ship",
            "/shipit",
            "/ ship",
            "/",
            "/Users/me/ship",
        ] {
            assert_eq!(invocation(&roots, text), None, "{text}");
        }
    }
}
