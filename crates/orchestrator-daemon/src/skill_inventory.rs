//! The skill roots this machine reads and the skills in them (DPES-940). Read-only. Each root kind
//! carries the matrix observed in docs/design/skills-inventory.md, so what a root loads is recorded
//! data and not a guess. Shadowing follows each harness's observed rule; a harness with no observed
//! rule keeps every copy.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::api::skills::{declared_dirs, plugin_folders, read_json, Homes, PluginKind};
use crate::skill_validate::{self, SkillIssue};

/// A harness that loads skills. The variant order is the order of the matrix cells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Agent {
    Claude,
    Codex,
    Copilot,
    Omp,
}

impl Agent {
    pub(crate) const ALL: [Self; 4] = [Self::Claude, Self::Codex, Self::Copilot, Self::Omp];

    pub(crate) const fn id(self) -> &'static str {
        match self {
            Self::Claude => "claude-code",
            Self::Codex => "codex",
            Self::Copilot => "github-copilot",
            Self::Omp => "omp",
        }
    }
}

/// A launch level. Only Auto and Full were observed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Level {
    Auto,
    Full,
}

impl Level {
    pub(crate) const ALL: [Self; 2] = [Self::Auto, Self::Full];

    pub(crate) const fn id(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Full => "full",
        }
    }
}

/// Whether each (harness, level) pair loads a root, in matrix order. `None` is a pair nothing
/// observed, which is neither loaded nor not loaded.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Cells([Option<bool>; 8]);

impl Cells {
    pub(crate) fn get(self, agent: Agent, level: Level) -> Option<bool> {
        self.0[agent as usize * 2 + level as usize]
    }

    fn loads(self, agent: Agent, level: Level) -> bool {
        self.get(agent, level) == Some(true)
    }

    fn loads_at_any_level(self, agent: Agent) -> bool {
        Level::ALL.iter().any(|&level| self.loads(agent, level))
    }
}

const T: Option<bool> = Some(true);
const F: Option<bool> = Some(false);
const N: Option<bool> = None;

/// Where a root sits when two copies of one name compete, per harness. A higher Claude Code or OMP
/// value wins; a lower Copilot value wins. `None` means the harness has no rule for the root.
#[derive(Clone, Copy, Debug)]
struct Rank {
    claude: Option<u8>,
    copilot: Option<u8>,
    omp: Option<(u8, u8)>,
}

impl Rank {
    const NONE: Self = Self {
        claude: None,
        copilot: None,
        omp: None,
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Scope {
    User,
    System,
    Project,
    Plugin,
}

impl Scope {
    pub(crate) const fn id(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::System => "system",
            Self::Project => "project",
            Self::Plugin => "plugin",
        }
    }
}

/// The folder a kind's path starts from.
#[derive(Clone, Copy)]
enum Base {
    /// `CLAUDE_CONFIG_DIR`, else `~/.claude`.
    Claude,
    /// `~/.agents`.
    Agents,
    /// `~/.agent`.
    Agent,
    /// `CODEX_HOME`, else `~/.codex`.
    Codex,
    /// `~/.copilot`.
    Copilot,
    /// `PI_CODING_AGENT_DIR`, else `~/.omp/agent`.
    OmpAgent,
    /// `~/.omp`.
    Omp,
    /// The folder of a registered project.
    Project,
}

impl Base {
    fn under_home(self, homes: &Homes) -> Option<PathBuf> {
        Some(match self {
            Self::Claude => homes.claude.clone(),
            Self::Agents => homes.agents.clone(),
            Self::Agent => homes.home.join(".agent"),
            Self::Codex => homes.codex.clone(),
            Self::Copilot => homes.copilot.clone(),
            Self::OmpAgent => homes.omp_agent.clone(),
            Self::Omp => homes.omp.clone(),
            Self::Project => return None,
        })
    }
}

/// One kind of root: its folder, what each observed cell says, and where it sits in each order.
struct Kind {
    id: &'static str,
    label: &'static str,
    base: Base,
    sub: &'static [&'static str],
    scope: Scope,
    install_target: bool,
    cells: Cells,
    rank: Rank,
}

/// The user roots, from the design's matrix. `codex-system` is Codex's bundled `.system` folder.
const USER_KINDS: [Kind; 9] = [
    Kind {
        id: "claude",
        label: "Claude Code personal",
        base: Base::Claude,
        sub: &["skills"],
        scope: Scope::User,
        install_target: true,
        cells: Cells([F, T, F, F, F, F, F, F]),
        rank: Rank {
            claude: Some(1),
            copilot: None,
            omp: None,
        },
    },
    Kind {
        id: "agents",
        label: "Shared agents folder",
        base: Base::Agents,
        sub: &["skills"],
        scope: Scope::User,
        install_target: true,
        cells: Cells([F, F, T, T, T, T, T, T]),
        rank: Rank {
            claude: None,
            copilot: Some(4),
            omp: Some((70, 0)),
        },
    },
    Kind {
        id: "agent",
        label: "OMP alias folder",
        base: Base::Agent,
        sub: &["skills"],
        scope: Scope::User,
        install_target: false,
        cells: Cells([F, F, F, F, F, F, T, T]),
        rank: Rank {
            claude: None,
            copilot: None,
            omp: Some((70, 0)),
        },
    },
    Kind {
        id: "codex",
        label: "Codex personal",
        base: Base::Codex,
        sub: &["skills"],
        scope: Scope::User,
        install_target: false,
        cells: Cells([F, F, T, T, F, F, F, F]),
        rank: Rank::NONE,
    },
    Kind {
        id: "codex-system",
        label: "Codex bundled",
        base: Base::Codex,
        sub: &["skills", ".system"],
        scope: Scope::System,
        install_target: false,
        cells: Cells([F, F, T, T, F, F, F, F]),
        rank: Rank::NONE,
    },
    Kind {
        id: "copilot",
        label: "Copilot personal",
        base: Base::Copilot,
        sub: &["skills"],
        scope: Scope::User,
        install_target: false,
        cells: Cells([F, F, F, F, T, T, F, F]),
        rank: Rank {
            claude: None,
            copilot: Some(3),
            omp: None,
        },
    },
    Kind {
        id: "omp",
        label: "OMP personal",
        base: Base::OmpAgent,
        sub: &["skills"],
        scope: Scope::User,
        install_target: false,
        cells: Cells([F, F, F, F, F, F, T, T]),
        rank: Rank {
            claude: None,
            copilot: None,
            omp: Some((100, 0)),
        },
    },
    Kind {
        id: "omp-managed",
        label: "OMP managed",
        base: Base::OmpAgent,
        sub: &["managed-skills"],
        scope: Scope::User,
        install_target: false,
        cells: Cells([F, F, F, F, F, F, T, T]),
        rank: Rank {
            claude: None,
            copilot: None,
            omp: Some((5, 0)),
        },
    },
    Kind {
        id: "omp-legacy",
        label: "OMP folder no harness reads",
        base: Base::Omp,
        sub: &["skills"],
        scope: Scope::User,
        install_target: false,
        cells: Cells([F, F, F, F, F, F, F, F]),
        rank: Rank::NONE,
    },
];

/// The project roots, one set per registered project.
const PROJECT_KINDS: [Kind; 6] = [
    Kind {
        id: "claude",
        label: "Claude Code project",
        base: Base::Project,
        sub: &[".claude", "skills"],
        scope: Scope::Project,
        install_target: false,
        cells: Cells([F, T, F, F, T, T, T, T]),
        rank: Rank {
            claude: Some(0),
            copilot: Some(2),
            omp: Some((80, 0)),
        },
    },
    Kind {
        id: "agents",
        label: "Agents project",
        base: Base::Project,
        sub: &[".agents", "skills"],
        scope: Scope::Project,
        install_target: false,
        cells: Cells([F, F, T, T, T, T, T, T]),
        rank: Rank {
            claude: None,
            copilot: Some(1),
            omp: Some((70, 0)),
        },
    },
    Kind {
        id: "agent",
        label: "OMP alias project",
        base: Base::Project,
        sub: &[".agent", "skills"],
        scope: Scope::Project,
        install_target: false,
        cells: Cells([F, F, F, F, F, F, T, T]),
        rank: Rank {
            claude: None,
            copilot: None,
            omp: Some((70, 0)),
        },
    },
    Kind {
        id: "github",
        label: "Copilot project",
        base: Base::Project,
        sub: &[".github", "skills"],
        scope: Scope::Project,
        install_target: false,
        cells: Cells([F, F, F, F, T, T, F, F]),
        rank: Rank {
            claude: None,
            copilot: Some(0),
            omp: None,
        },
    },
    Kind {
        id: "codex",
        label: "Codex project",
        base: Base::Project,
        sub: &[".codex", "skills"],
        scope: Scope::Project,
        install_target: false,
        cells: Cells([F, F, T, T, F, F, T, T]),
        rank: Rank {
            claude: None,
            copilot: None,
            omp: Some((70, 0)),
        },
    },
    Kind {
        id: "omp",
        label: "OMP project",
        base: Base::Project,
        sub: &[".omp", "skills"],
        scope: Scope::Project,
        install_target: false,
        cells: Cells([F, F, F, F, F, F, T, T]),
        rank: Rank {
            claude: None,
            copilot: None,
            omp: Some((100, 1)),
        },
    },
];

/// The pstack plugin loads under Claude Code and Copilot. Codex and OMP get no plugin folder.
const PSTACK_CELLS: Cells = Cells([T, T, N, N, T, T, N, N]);
const CLAUDE_PLUGIN_CELLS: Cells = Cells([N, T, N, N, N, N, N, N]);
const OMP_PLUGIN_CELLS: Cells = Cells([N; 8]);
const CODEX_PLUGIN_CELLS: Cells = Cells([N, N, T, T, N, N, N, N]);

/// One root as the listing reports it.
pub(crate) struct Root {
    pub(crate) id: String,
    pub(crate) label: String,
    pub(crate) path: PathBuf,
    pub(crate) scope: Scope,
    pub(crate) project_id: Option<String>,
    pub(crate) exists: bool,
    pub(crate) install_target: bool,
    pub(crate) cells: Cells,
    rank: Rank,
    /// The registered project a project root belongs to. Shadowing compares only copies in one
    /// project, or a user copy with any project's copy.
    group: Option<usize>,
    pub(crate) skill_count: usize,
    pub(crate) error_count: usize,
    pub(crate) skipped: Vec<Skipped>,
}

impl Root {
    fn from_kind(kind: &Kind, id: String, path: PathBuf) -> Self {
        Self {
            id,
            label: kind.label.to_owned(),
            exists: path.is_dir(),
            path,
            scope: kind.scope,
            project_id: None,
            install_target: kind.install_target,
            cells: kind.cells,
            rank: kind.rank,
            group: None,
            skill_count: 0,
            error_count: 0,
            skipped: Vec::new(),
        }
    }

    fn plugin(label: String, path: PathBuf, cells: Cells) -> Self {
        Self {
            id: format!("plugin:{}", path.display()),
            label,
            exists: path.is_dir(),
            path,
            scope: Scope::Plugin,
            project_id: None,
            install_target: false,
            cells,
            rank: Rank::NONE,
            group: None,
            skill_count: 0,
            error_count: 0,
            skipped: Vec::new(),
        }
    }
}

/// An entry the listing does not read, and the reason.
pub(crate) struct Skipped {
    /// The entry's full path.
    pub(crate) path: PathBuf,
    pub(crate) reason: &'static str,
}

/// Which harness, at which levels, displaces a copy, and what the copy becomes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Effect {
    /// The copy is not loaded at the levels where the other one is.
    Hidden,
    /// The copy loads under another name, `agent/<name>` for OMP.
    Renamed,
}

impl Effect {
    pub(crate) const fn id(self) -> &'static str {
        match self {
            Self::Hidden => "hidden",
            Self::Renamed => "renamed",
        }
    }
}

/// A copy of the same name that displaces this skill for one harness.
pub(crate) struct Shadow {
    pub(crate) agent: Agent,
    /// Index of the root that holds the displacing copy.
    pub(crate) root: usize,
    pub(crate) path: PathBuf,
    pub(crate) effect: Effect,
}

/// One skill folder, as the listing reports it.
pub(crate) struct Skill {
    pub(crate) name: String,
    pub(crate) description: String,
    /// Index into the inventory's roots.
    pub(crate) root: usize,
    pub(crate) path: PathBuf,
    pub(crate) description_tokens: usize,
    pub(crate) errors: Vec<SkillIssue>,
    pub(crate) warnings: Vec<SkillIssue>,
    /// Each harness that loads this copy, with the levels where it does.
    pub(crate) loaded_by: Vec<(Agent, Vec<Level>)>,
    pub(crate) shadowed_by: Vec<Shadow>,
    /// Whether a SKILL.md exists to read. A folder without one is listed but loads nowhere.
    readable: bool,
}

/// A registered project: its stable id and its root folder.
pub(crate) struct ProjectSource {
    pub(crate) id: String,
    pub(crate) root: PathBuf,
}

/// Every root this machine reads, and every skill folder in them.
pub(crate) struct Inventory {
    pub(crate) roots: Vec<Root>,
    pub(crate) skills: Vec<Skill>,
}

/// A root and the folders its skills come from. `single` is true for a plugin's declared folders,
/// where a folder may be one skill folder rather than a folder of them.
struct Source {
    root: Root,
    dirs: Vec<PathBuf>,
    single: bool,
}

/// The folders a skill may be installed into, as `(root id, path)`: the user roots the table marks.
pub(crate) fn install_targets(homes: &Homes) -> Vec<(String, PathBuf)> {
    USER_KINDS
        .iter()
        .filter(|kind| kind.install_target)
        .filter_map(|kind| {
            let path = join_all(kind.base.under_home(homes)?, kind.sub);
            Some((format!("user:{}", kind.id), path))
        })
        .collect()
}

/// Every root `homes` and `projects` name, plus the pstack plugin at `pstack`, with its skills.
pub(crate) fn inventory(
    homes: Option<&Homes>,
    projects: &[ProjectSource],
    pstack: Option<&Path>,
) -> Inventory {
    let mut sources = Vec::new();
    if let Some(homes) = homes {
        for kind in &USER_KINDS {
            if let Some(base) = kind.base.under_home(homes) {
                let path = join_all(base, kind.sub);
                let root = Root::from_kind(kind, format!("user:{}", kind.id), path.clone());
                sources.push(Source {
                    root,
                    dirs: vec![path],
                    single: false,
                });
            }
        }
        sources.extend(installed_plugin_sources(homes, projects));
        sources.extend(codex_plugin_sources(homes));
    }
    if let Some(dir) = pstack.filter(|dir| dir.is_dir()) {
        let manifest = read_json(&dir.join(".claude-plugin").join("plugin.json"));
        let listed = manifest.as_ref().and_then(|m| m.get("skills"));
        sources.push(Source {
            root: Root::plugin("pstack plugin".to_owned(), dir.to_path_buf(), PSTACK_CELLS),
            dirs: tidy_all(declared_dirs(dir, listed)),
            single: true,
        });
    }
    for (index, project) in projects.iter().enumerate() {
        for kind in &PROJECT_KINDS {
            let path = join_all(project.root.clone(), kind.sub);
            if path.is_dir() {
                let mut root = Root::from_kind(
                    kind,
                    format!("project:{}:{}", project.id, kind.id),
                    path.clone(),
                );
                root.project_id = Some(project.id.clone());
                root.group = Some(index);
                sources.push(Source {
                    root,
                    dirs: vec![path],
                    single: false,
                });
            }
        }
    }

    // A root that two sources name is listed once: the first one wins, as a user root does over a
    // project that is the home folder itself.
    let mut seen = HashSet::new();
    sources.retain(|source| {
        let canonical =
            fs::canonicalize(&source.root.path).unwrap_or_else(|_| source.root.path.clone());
        seen.insert(canonical)
    });

    let mut roots = Vec::with_capacity(sources.len());
    let mut skills = Vec::new();
    for Source { root, dirs, single } in sources {
        let index = roots.len();
        let mut root = root;
        let mut folders = Vec::new();
        for dir in &dirs {
            let (found, skipped) = skill_folders(dir, single);
            folders.extend(found);
            root.skipped.extend(skipped);
        }
        // A plugin's skills must resolve inside the plugin, and a project's inside the project (a
        // project root is `<project>/.<tool>/skills`), so a manifest or a link in a cloned
        // repository cannot make the listing read another folder's SKILL.md.
        let within = match root.scope {
            Scope::Plugin => Some(root.path.clone()),
            Scope::Project => root
                .path
                .parent()
                .and_then(Path::parent)
                .map(Path::to_path_buf),
            _ => None,
        };
        skills.extend(
            folders
                .iter()
                .map(|folder| read_skill(index, folder, within.as_deref())),
        );
        roots.push(root);
    }
    settle(&roots, &mut skills);
    for skill in &skills {
        let root = &mut roots[skill.root];
        root.skill_count += 1;
        if !skill.errors.is_empty() {
            root.error_count += 1;
        }
    }
    Inventory { roots, skills }
}

/// The installed Claude Code and OMP plugins, read for no project and then for each one. A plugin
/// found through a project is named for that project, and a plugin is listed once.
fn installed_plugin_sources(homes: &Homes, projects: &[ProjectSource]) -> Vec<Source> {
    let mut seen = HashSet::new();
    let mut sources = Vec::new();
    let scopes = std::iter::once(None).chain(projects.iter().map(Some));
    for project in scopes {
        for plugin in plugin_folders(homes, project.map(|p| p.root.as_path())) {
            if plugin.dirs.is_empty()
                || !plugin.install.is_dir()
                || !seen.insert(plugin.install.clone())
            {
                continue;
            }
            let (label, cells) = match plugin.kind {
                PluginKind::Claude => (
                    format!("Claude Code plugin {}", plugin.key),
                    CLAUDE_PLUGIN_CELLS,
                ),
                PluginKind::Omp => (format!("OMP plugin {}", plugin.key), OMP_PLUGIN_CELLS),
            };
            let mut root = Root::plugin(label, plugin.install.clone(), cells);
            root.project_id = project.map(|p| p.id.clone());
            sources.push(Source {
                root,
                dirs: tidy_all(plugin.dirs),
                single: true,
            });
        }
    }
    sources
}

/// The Codex plugin cache, `<cache>/<marketplace>/<plugin>/<version>/skills`. Every cached version
/// is listed, since the cache does not say which one Codex loads.
fn codex_plugin_sources(homes: &Homes) -> Vec<Source> {
    let cache = homes.codex.join("plugins").join("cache");
    let mut sources = Vec::new();
    for marketplace in visible_dirs(&cache) {
        for plugin in visible_dirs(&marketplace) {
            let name = file_name_text(&plugin);
            for version in visible_dirs(&plugin) {
                let skills = version.join("skills");
                if skills.is_dir() {
                    sources.push(Source {
                        root: Root::plugin(
                            format!("Codex plugin {name}"),
                            version,
                            CODEX_PLUGIN_CELLS,
                        ),
                        dirs: vec![skills],
                        single: true,
                    });
                }
            }
        }
    }
    sources
}

/// The skill folders of a root: `dir` itself when `single` allows it and it is one skill folder,
/// else its direct entries. A hidden entry is named in `skipped`. A folder that cannot be read is
/// kept, so it is reported as an entry with an error.
fn skill_folders(dir: &Path, single: bool) -> (Vec<PathBuf>, Vec<Skipped>) {
    if single && skill_validate::find_skill_md(dir).is_some() {
        return (vec![dir.to_path_buf()], Vec::new());
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return (Vec::new(), Vec::new());
    };
    let mut skipped = Vec::new();
    let mut folders = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let name = file_name_text(&path);
        if name.starts_with('.') {
            skipped.push(Skipped {
                path,
                reason: "hidden",
            });
            continue;
        }
        match fs::metadata(&path) {
            Ok(meta) if meta.is_dir() => folders.push(path),
            Ok(_) => {}
            Err(_) => folders.push(path),
        }
    }
    folders.sort();
    (folders, skipped)
}

/// The folders directly under `dir` whose names do not start with a dot, in name order.
fn visible_dirs(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut folders: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir() && !file_name_text(path).starts_with('.'))
        .collect();
    folders.sort();
    folders
}

/// The skill folder at `folder`: its name and description as its frontmatter states them (else
/// the folder name), and the validator's errors. With `within`, the SKILL.md must resolve inside
/// that plugin folder, or it is not read.
fn read_skill(root: usize, folder: &Path, within: Option<&Path>) -> Skill {
    let check = skill_validate::check_skill_folder_within(folder, within);
    let readable = !check.errors.iter().any(|error| {
        matches!(
            error.code,
            "missing_skill_md" | "unreadable" | "skill_md_not_regular" | "skill_md_outside_root"
        )
    });
    let name = check
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map_or_else(|| file_name_text(folder), str::to_owned);
    let description = check
        .description
        .as_deref()
        .map_or_else(String::new, |text| text.trim().to_owned());
    // The design's estimate: (name and description characters) / 4, rounded up.
    let description_tokens = (name.chars().count() + description.chars().count()).div_ceil(4);
    Skill {
        name,
        description,
        root,
        path: folder.to_path_buf(),
        description_tokens,
        errors: check.errors,
        warnings: Vec::new(),
        loaded_by: Vec::new(),
        shadowed_by: Vec::new(),
        readable,
    }
}

/// What settling a skill adds to it.
#[derive(Default)]
struct Settled {
    loaded_by: Vec<(Agent, Vec<Level>)>,
    shadowed_by: Vec<Shadow>,
    warnings: Vec<SkillIssue>,
}

/// Works out, for every skill, which harnesses load it and which copies displace it.
fn settle(roots: &[Root], skills: &mut [Skill]) {
    let mut by_name: HashMap<String, Vec<usize>> = HashMap::new();
    for (index, skill) in skills.iter().enumerate() {
        if skill.readable {
            by_name.entry(skill.name.clone()).or_default().push(index);
        }
    }
    let view: &[Skill] = skills;
    let settled: Vec<Settled> = (0..view.len())
        .map(|index| settle_one(roots, view, &by_name, index))
        .collect();
    for (skill, result) in skills.iter_mut().zip(settled) {
        skill.loaded_by = result.loaded_by;
        skill.shadowed_by = result.shadowed_by;
        skill.warnings = result.warnings;
    }
}

fn settle_one(
    roots: &[Root],
    skills: &[Skill],
    by_name: &HashMap<String, Vec<usize>>,
    index: usize,
) -> Settled {
    let mut settled = Settled::default();
    let skill = &skills[index];
    if !skill.readable {
        return settled;
    }
    let root = &roots[skill.root];
    let peers: &[usize] = by_name.get(&skill.name).map_or(&[][..], Vec::as_slice);
    let others = || peers.iter().copied().filter(move |&other| other != index);

    for agent in Agent::ALL {
        // Each copy that displaces this one for this harness, and the effect it has.
        let displacers: Vec<(usize, Effect)> = others()
            .filter_map(|other| {
                let winner = &roots[skills[other].root];
                let effect = displaces(agent, winner, root)?;
                let both_load = Level::ALL.iter().any(|&level| {
                    winner.cells.loads(agent, level) && root.cells.loads(agent, level)
                });
                both_load.then_some((other, effect))
            })
            .collect();
        let levels: Vec<Level> = Level::ALL
            .into_iter()
            .filter(|&level| root.cells.loads(agent, level))
            .filter(|&level| {
                !displacers.iter().any(|&(other, effect)| {
                    effect == Effect::Hidden && roots[skills[other].root].cells.loads(agent, level)
                })
            })
            .collect();
        if !levels.is_empty() {
            settled.loaded_by.push((agent, levels));
        }
        settled
            .shadowed_by
            .extend(displacers.into_iter().map(|(other, effect)| Shadow {
                agent,
                root: skills[other].root,
                path: skills[other].path.clone(),
                effect,
            }));
    }

    let codex_sees_copies = root.cells.loads_at_any_level(Agent::Codex)
        && others().any(|other| {
            let winner = &roots[skills[other].root];
            winner.cells.loads_at_any_level(Agent::Codex) && shares_scope(root, winner)
        });
    if codex_sees_copies {
        settled.warnings.push(SkillIssue {
            code: "duplicate_name",
            message: format!("Codex loads another copy of '{}' as well", skill.name),
        });
    }
    settled
}

/// The effect of `winner` on `loser` for `agent`, when `winner` displaces `loser` at all.
fn displaces(agent: Agent, winner: &Root, loser: &Root) -> Option<Effect> {
    if !shares_scope(winner, loser) {
        return None;
    }
    let (w, l) = (winner.rank, loser.rank);
    match agent {
        Agent::Claude => (w.claude? > l.claude?).then_some(Effect::Hidden),
        Agent::Copilot => (w.copilot? < l.copilot?).then_some(Effect::Hidden),
        Agent::Omp => (w.omp? > l.omp?).then_some(Effect::Renamed),
        Agent::Codex => None,
    }
}

/// Whether two roots can hold copies that compete: user and system roots meet every project's, and
/// two project roots meet only inside one project. Plugin roots never compete.
fn shares_scope(a: &Root, b: &Root) -> bool {
    let competes = |root: &Root| matches!(root.scope, Scope::User | Scope::System | Scope::Project);
    competes(a) && competes(b) && (a.group.is_none() || b.group.is_none() || a.group == b.group)
}

fn join_all(base: PathBuf, sub: &[&str]) -> PathBuf {
    sub.iter().fold(base, |path, part| path.join(part))
}

fn tidy_all(dirs: Vec<PathBuf>) -> Vec<PathBuf> {
    dirs.into_iter().map(tidy).collect()
}

/// The path without its `.` components, so a manifest's `./name` shows as `name`.
fn tidy(path: PathBuf) -> PathBuf {
    path.components()
        .filter(|component| !matches!(component, Component::CurDir))
        .collect()
}

fn file_name_text(path: &Path) -> String {
    path.file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned())
}

#[cfg(test)]
#[path = "skill_inventory_tests.rs"]
mod tests;
