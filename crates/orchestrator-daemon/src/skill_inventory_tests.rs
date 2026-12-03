use super::*;
use crate::api::skills::Homes;
use std::fs;
use tempfile::TempDir;

/// A home folder under `dir`, built from explicit paths so no test reads the real home.
fn homes(dir: &Path) -> Homes {
    let home = dir.join("home");
    Homes {
        claude: home.join(".claude"),
        agents: home.join(".agents"),
        omp: home.join(".omp"),
        omp_agent: home.join(".omp").join("agent"),
        codex: home.join(".codex"),
        copilot: home.join(".copilot"),
        home,
    }
}

fn write_skill(folder: &Path, name: &str, description: &str) {
    fs::create_dir_all(folder).unwrap();
    fs::write(
        folder.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: {description}\n---\nBody\n"),
    )
    .unwrap();
}

fn root<'a>(inventory: &'a Inventory, id: &str) -> &'a Root {
    inventory.roots.iter().find(|root| root.id == id).unwrap()
}

fn skill<'a>(inventory: &'a Inventory, folder: &Path) -> &'a Skill {
    inventory
        .skills
        .iter()
        .find(|skill| skill.path == folder)
        .unwrap()
}

fn loaded(skill: &Skill, agent: Agent) -> Vec<Level> {
    skill
        .loaded_by
        .iter()
        .find(|(loaded_agent, _)| *loaded_agent == agent)
        .map_or_else(Vec::new, |(_, levels)| levels.clone())
}

#[test]
fn a_user_root_lists_only_its_observed_cells_and_the_claude_personal_root_loads_at_full() {
    let dir = TempDir::new().unwrap();
    let homes = homes(dir.path());
    let inventory = inventory(Some(&homes), &[], None);

    let personal = root(&inventory, "user:claude");
    assert_eq!(personal.scope.id(), "user");
    assert!(personal.install_target);
    assert!(!personal.exists);
    let cells: Vec<(&str, &str, bool)> = Agent::ALL
        .into_iter()
        .flat_map(|agent| {
            Level::ALL.into_iter().filter_map(move |level| {
                personal
                    .cells
                    .get(agent, level)
                    .map(|loaded| (agent.id(), level.id(), loaded))
            })
        })
        .collect();
    assert_eq!(
        cells.len(),
        8,
        "every observed (harness, level) pair is listed"
    );
    assert!(cells.contains(&("claude-code", "full", true)));
    assert!(cells.contains(&("claude-code", "auto", false)));
}

#[test]
fn a_personal_claude_skill_hides_the_project_copy_at_full_and_only_there() {
    let dir = TempDir::new().unwrap();
    let homes = homes(dir.path());
    let project = dir.path().join("project");
    let personal = homes.claude.join("skills").join("shared");
    let project_copy = project.join(".claude").join("skills").join("shared");
    write_skill(&personal, "shared", "Personal copy.");
    write_skill(&project_copy, "shared", "Project copy.");
    let projects = [ProjectSource {
        id: "p".to_owned(),
        root: project,
    }];

    let inventory = inventory(Some(&homes), &projects, None);

    let hidden = skill(&inventory, &project_copy);
    assert!(loaded(hidden, Agent::Claude).is_empty());
    assert_eq!(hidden.shadowed_by.len(), 1);
    assert_eq!(hidden.shadowed_by[0].agent, Agent::Claude);
    assert_eq!(hidden.shadowed_by[0].effect, Effect::Hidden);
    assert_eq!(hidden.shadowed_by[0].path, personal);
    assert_eq!(
        loaded(skill(&inventory, &personal), Agent::Claude),
        [Level::Full]
    );
}

#[test]
fn copilot_loads_the_project_copy_and_hides_the_personal_copy() {
    let dir = TempDir::new().unwrap();
    let homes = homes(dir.path());
    let project = dir.path().join("project");
    let personal = homes.copilot.join("skills").join("shared");
    let project_copy = project.join(".github").join("skills").join("shared");
    write_skill(&personal, "shared", "Personal copy.");
    write_skill(&project_copy, "shared", "Project copy.");
    let projects = [ProjectSource {
        id: "p".to_owned(),
        root: project,
    }];

    let inventory = inventory(Some(&homes), &projects, None);

    let hidden = skill(&inventory, &personal);
    assert!(loaded(hidden, Agent::Copilot).is_empty());
    assert_eq!(hidden.shadowed_by[0].effect, Effect::Hidden);
    assert_eq!(hidden.shadowed_by[0].path, project_copy);
    assert_eq!(
        loaded(skill(&inventory, &project_copy), Agent::Copilot),
        [Level::Auto, Level::Full]
    );
}

#[test]
fn codex_keeps_both_copies_of_a_shared_name_and_warns_on_each() {
    let dir = TempDir::new().unwrap();
    let homes = homes(dir.path());
    let codex_copy = homes.codex.join("skills").join("shared");
    let agents_copy = homes.agents.join("skills").join("shared");
    write_skill(&codex_copy, "shared", "Codex copy.");
    write_skill(&agents_copy, "shared", "Agents copy.");

    let inventory = inventory(Some(&homes), &[], None);

    for folder in [&codex_copy, &agents_copy] {
        let copy = skill(&inventory, folder);
        assert_eq!(loaded(copy, Agent::Codex), [Level::Auto, Level::Full]);
        assert!(copy.shadowed_by.is_empty());
        assert_eq!(copy.warnings[0].code, "duplicate_name");
    }
}

#[test]
fn omp_keeps_the_project_copy_bare_and_renames_the_user_copy() {
    let dir = TempDir::new().unwrap();
    let homes = homes(dir.path());
    let project = dir.path().join("project");
    let user_copy = homes.omp_agent.join("skills").join("shared");
    let project_copy = project.join(".omp").join("skills").join("shared");
    write_skill(&user_copy, "shared", "User copy.");
    write_skill(&project_copy, "shared", "Project copy.");
    let projects = [ProjectSource {
        id: "p".to_owned(),
        root: project,
    }];

    let inventory = inventory(Some(&homes), &projects, None);

    let renamed = skill(&inventory, &user_copy);
    assert_eq!(renamed.shadowed_by[0].effect, Effect::Renamed);
    assert_eq!(loaded(renamed, Agent::Omp), [Level::Auto, Level::Full]);
    assert!(skill(&inventory, &project_copy).shadowed_by.is_empty());
}

#[test]
fn a_hidden_entry_is_skipped_with_its_reason_and_not_listed_as_a_skill() {
    let dir = TempDir::new().unwrap();
    let homes = homes(dir.path());
    let root_dir = homes.agents.join("skills");
    write_skill(&root_dir.join("visible"), "visible", "Shown.");
    write_skill(&root_dir.join(".archived"), ".archived", "Hidden.");

    let inventory = inventory(Some(&homes), &[], None);

    let agents = root(&inventory, "user:agents");
    assert!(agents.exists);
    assert_eq!(agents.skipped.len(), 1);
    assert_eq!(agents.skipped[0].path, root_dir.join(".archived"));
    assert_eq!(agents.skipped[0].reason, "hidden");
    assert_eq!(agents.skill_count, 1);
}

#[test]
fn a_folder_without_a_skill_md_is_an_entry_with_an_error_that_loads_nowhere() {
    let dir = TempDir::new().unwrap();
    let homes = homes(dir.path());
    let empty = homes.agents.join("skills").join("empty");
    fs::create_dir_all(&empty).unwrap();

    let inventory = inventory(Some(&homes), &[], None);

    let entry = skill(&inventory, &empty);
    assert_eq!(entry.name, "empty");
    assert_eq!(entry.errors[0].code, "missing_skill_md");
    assert!(entry.loaded_by.is_empty());
    let agents = root(&inventory, "user:agents");
    assert_eq!(agents.skill_count, 1);
    assert_eq!(agents.error_count, 1);
}

#[test]
fn malformed_frontmatter_keeps_the_folder_name_and_its_error() {
    let dir = TempDir::new().unwrap();
    let homes = homes(dir.path());
    let folder = homes.agents.join("skills").join("flow");
    fs::create_dir_all(&folder).unwrap();
    fs::write(
        folder.join("SKILL.md"),
        "---\nname: flow\ntags: [a, b]\n---\nBody\n",
    )
    .unwrap();

    let inventory = inventory(Some(&homes), &[], None);

    let entry = skill(&inventory, &folder);
    assert_eq!(entry.name, "flow");
    assert_eq!(entry.errors[0].code, "invalid_yaml");
    assert!(entry
        .loaded_by
        .iter()
        .any(|(agent, _)| *agent == Agent::Codex));
}

#[test]
fn description_tokens_round_up_the_name_and_description_length_over_four() {
    let dir = TempDir::new().unwrap();
    let homes = homes(dir.path());
    let folder = homes.agents.join("skills").join("ab");
    write_skill(&folder, "ab", "abcde");

    let inventory = inventory(Some(&homes), &[], None);

    assert_eq!(skill(&inventory, &folder).description_tokens, 2);
}

#[cfg(unix)]
#[test]
fn a_symlinked_skill_folder_is_followed_and_listed() {
    use std::os::unix::fs::symlink;
    let dir = TempDir::new().unwrap();
    let homes = homes(dir.path());
    let target = dir.path().join("elsewhere").join("linked");
    write_skill(&target, "linked", "Behind a link.");
    let root_dir = homes.agents.join("skills");
    fs::create_dir_all(&root_dir).unwrap();
    symlink(&target, root_dir.join("linked")).unwrap();

    let inventory = inventory(Some(&homes), &[], None);

    assert_eq!(skill(&inventory, &root_dir.join("linked")).name, "linked");
}

#[test]
fn the_pstack_plugin_lists_its_manifest_skills_and_loads_under_claude_and_copilot() {
    let dir = TempDir::new().unwrap();
    let homes = homes(dir.path());
    let pstack = dir.path().join("pstack");
    write_skill(&pstack.join("alpha"), "alpha", "Plugin skill.");
    fs::create_dir_all(pstack.join(".claude-plugin")).unwrap();
    fs::write(
        pstack.join(".claude-plugin").join("plugin.json"),
        r#"{"skills": ["./alpha"]}"#,
    )
    .unwrap();

    let inventory = inventory(Some(&homes), &[], Some(&pstack));

    let plugin = inventory
        .roots
        .iter()
        .find(|root| root.label == "pstack plugin")
        .unwrap();
    assert_eq!(plugin.scope.id(), "plugin");
    let alpha = skill(&inventory, &pstack.join("alpha"));
    let agents: Vec<Agent> = alpha.loaded_by.iter().map(|(agent, _)| *agent).collect();
    assert_eq!(agents, [Agent::Claude, Agent::Copilot]);
}

#[cfg(unix)]
#[test]
fn a_plugin_skill_md_that_resolves_outside_the_plugin_is_an_error_and_is_not_read() {
    use std::os::unix::fs::symlink;
    let dir = TempDir::new().unwrap();
    let homes = homes(dir.path());
    let pstack = dir.path().join("pstack");
    write_skill(&pstack.join("inside"), "inside", "Shown.");
    write_skill(&dir.path().join("outside"), "outside", "Read from outside.");
    fs::create_dir_all(pstack.join("linked")).unwrap();
    symlink(
        dir.path().join("outside").join("SKILL.md"),
        pstack.join("linked").join("SKILL.md"),
    )
    .unwrap();
    fs::create_dir_all(pstack.join(".claude-plugin")).unwrap();
    fs::write(
        pstack.join(".claude-plugin").join("plugin.json"),
        r#"{"skills": ["./inside", "../outside", "./linked"]}"#,
    )
    .unwrap();

    let inventory = inventory(Some(&homes), &[], Some(&pstack));

    let inside_entry = skill(&inventory, &pstack.join("inside"));
    assert!(inside_entry.errors.is_empty());
    assert_eq!(inside_entry.description, "Shown.");
    for escaping in [pstack.join("..").join("outside"), pstack.join("linked")] {
        let entry = skill(&inventory, &escaping);
        assert_eq!(entry.errors[0].code, "skill_md_outside_root");
        assert_eq!(entry.description, "");
        assert!(entry.loaded_by.is_empty());
    }
}

#[cfg(unix)]
#[test]
fn a_project_skill_linked_outside_the_project_is_an_error_and_is_not_read() {
    use std::os::unix::fs::symlink;
    let dir = TempDir::new().unwrap();
    let homes = homes(dir.path());
    let project = dir.path().join("project");
    let skills = project.join(".claude").join("skills");
    write_skill(&skills.join("inside"), "inside", "Shown.");
    write_skill(&dir.path().join("outside"), "outside", "Read from outside.");
    symlink(dir.path().join("outside"), skills.join("outside")).unwrap();
    let projects = [ProjectSource {
        id: "p".to_owned(),
        root: project,
    }];

    let inventory = inventory(Some(&homes), &projects, None);

    assert_eq!(
        skill(&inventory, &skills.join("inside")).description,
        "Shown."
    );
    let linked = skill(&inventory, &skills.join("outside"));
    assert_eq!(linked.errors[0].code, "skill_md_outside_root");
    assert_eq!(linked.description, "");
}
