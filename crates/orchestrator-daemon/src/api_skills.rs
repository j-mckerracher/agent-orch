//! Skills the user invokes from a chat message that starts with `/name`, as in Claude Code.
//!
//! A skill is a folder with a `SKILL.md`. The user's own skills come first, then the
//! conversation's project skills, and the first skill of a name wins (Claude Code also gives
//! personal skills precedence over project skills). A chat turn runs in an empty folder with few
//! or no tools, so the turn's prompt carries the skill's text instead of a path to it.

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use orchestrator_store::{ConversationTarget, SqliteStore};

use super::conversation_agent::{claude_home, home_dir};
use super::conversation_runtime::full_turn_working_dir;
use super::conversations::TargetParam;
use super::*;

/// Larger files are not offered: the prompt carries the whole skill.
const MAX_SKILL_BYTES: u64 = 128 * 1024;

pub(crate) const SKILL_BEGIN: &str = "=== INVOKED SKILL ===";
pub(crate) const SKILL_END: &str = "=== END INVOKED SKILL ===";

#[derive(Debug, PartialEq)]
pub(crate) struct Skill {
    pub name: String,
    pub description: String,
    pub file: PathBuf,
}

/// A folder skills are read from.
pub(crate) struct SkillRoot {
    pub dir: PathBuf,
    /// Set for a project's folders: a skill there must resolve inside the project, so a link in
    /// a cloned repository cannot put another file into the prompt. The user's own folders are
    /// often links, so they are not confined.
    pub within: Option<PathBuf>,
}

/// The folders skills are read from for `target`, in precedence order.
pub(crate) fn skill_roots(store: &SqliteStore, target: &ConversationTarget) -> Vec<SkillRoot> {
    let mut roots: Vec<SkillRoot> = [
        claude_home().map(|home| home.join("skills")),
        home_dir().map(|home| home.join(".agents").join("skills")),
    ]
    .into_iter()
    .flatten()
    .map(|dir| SkillRoot { dir, within: None })
    .collect();
    if let Some(project) = full_turn_working_dir(store, target) {
        for dir in [project.join(".claude"), project.join(".agents")] {
            roots.push(SkillRoot {
                dir: dir.join("skills"),
                within: Some(project.clone()),
            });
        }
    }
    roots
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
        let Ok(entries) = fs::read_dir(&root.dir) else {
            continue;
        };
        // Sorted, so two folders that declare one name resolve the same way on every machine.
        let mut folders: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
        folders.sort();
        for folder in folders {
            if let Some(skill) = read_skill(&folder, within.as_deref()) {
                skills.entry(skill.name.clone()).or_insert(skill);
            }
        }
    }
    skills.into_values().collect()
}

/// The prompt block for a message that starts with `/name` naming a known skill, else `None`.
/// Any other message that starts with `/`, such as a path, stays plain text.
pub(crate) fn invocation(roots: &[SkillRoot], text: &str) -> Option<String> {
    let name = text
        .strip_prefix('/')?
        .split(char::is_whitespace)
        .next()
        .filter(|name| !name.is_empty())?;
    let skill = discover(roots)
        .into_iter()
        .find(|skill| skill.name == name)?;
    let markdown = fs::read_to_string(&skill.file).ok()?;
    let folder = skill.file.parent()?.display();
    Some(format!(
        "{SKILL_BEGIN}\nThe user invoked the {name} skill by starting the current message with \
         /{name}. Follow the skill for that message. Relative paths in it start at {folder}.\n\n\
         {}\n{SKILL_END}",
        after_frontmatter(&markdown)
    ))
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

impl DaemonApi {
    /// `conversations.skills`: the skills a message to the conversation can invoke with `/name`.
    pub(super) fn conversations_skills(&self, params: Value) -> Result<Value, RpcError> {
        let request: ConversationSkillsParams = parse_params(params)?;
        let target = request.target.to_store();
        self.conversations.require_target(&target)?;
        let skills: Vec<Value> = discover(&skill_roots(&self.store, &target))
            .into_iter()
            .map(|skill| json!({ "name": skill.name, "description": skill.description }))
            .collect();
        Ok(json!({ "skills": skills }))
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
        SkillRoot {
            dir: dir.to_path_buf(),
            within: None,
        }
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
