//! The toolchain profile a commit needs, and whether its dependencies need a bundle. Both read the paths of the pinned
//! commit's tree, so they describe what the worker runs, not a checkout. Paths under a `node_modules` directory are never
//! built, so neither decision reads them.

use std::sync::LazyLock;

use regex::Regex;

/// The profile of a tree that builds on the standard runtime.
pub const STANDARD: &str = "standard";
/// The profile of a tree whose build manifests need the larger runtime.
pub const LARGE: &str = "large";

/// The requirements files `mao-cloud prepare` reads as pip requirements.
static REQUIREMENTS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^requirements([-_.][A-Za-z0-9_.-]+)?\.txt$")
        .expect("the requirements pattern compiles")
});

/// `large` when a build manifest needs the larger runtime, else `standard`.
pub fn profile_for_paths<'a>(paths: impl IntoIterator<Item = &'a str>) -> &'static str {
    if paths
        .into_iter()
        .filter(|path| !under_node_modules(path))
        .any(is_large_manifest)
    {
        LARGE
    } else {
        STANDARD
    }
}

/// Whether `mao-cloud prepare` turns a lockfile in the tree into a project, so the commit needs a dependency bundle.
pub fn needs_dependency_bundle<'a>(paths: impl IntoIterator<Item = &'a str>) -> bool {
    paths
        .into_iter()
        .filter(|path| !under_node_modules(path))
        .any(is_lock_marker)
}

fn is_large_manifest(path: &str) -> bool {
    let name = basename(path);
    matches!(
        name,
        "Cargo.toml" | "pom.xml" | "build.gradle" | "build.gradle.kts"
    ) || name.ends_with(".csproj")
        || name.ends_with(".sln")
}

fn is_lock_marker(path: &str) -> bool {
    let name = basename(path);
    matches!(name, "Cargo.lock" | "package-lock.json" | "uv.lock") || REQUIREMENTS.is_match(name)
}

fn basename(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, name)| name)
}

/// Whether a `node_modules` directory is above the path's file name, as `_outside_node_modules` in prepare.py reads it.
fn under_node_modules(path: &str) -> bool {
    path.rsplit_once('/')
        .is_some_and(|(dirs, _)| dirs.split('/').any(|dir| dir == "node_modules"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_large_manifest_selects_the_large_profile() {
        for path in [
            "Cargo.toml",
            "crates/app/Cargo.toml",
            "pom.xml",
            "build.gradle",
            "app/build.gradle.kts",
            "src/Service/Service.csproj",
            "All.sln",
        ] {
            assert_eq!(profile_for_paths([path]), LARGE, "{path}");
        }
    }

    #[test]
    fn a_tree_without_a_large_manifest_is_standard() {
        assert_eq!(
            profile_for_paths(["src/main.rs", "Cargo.lock", "README.md"]),
            STANDARD
        );
        assert_eq!(
            profile_for_paths(["Cargo.toml.bak", "notes/csproj.txt", "sln/readme"]),
            STANDARD
        );
        assert_eq!(profile_for_paths(std::iter::empty()), STANDARD);
    }

    #[test]
    fn node_modules_paths_are_not_read_as_markers() {
        assert_eq!(
            profile_for_paths(["web/node_modules/pkg/Cargo.toml"]),
            STANDARD
        );
        assert!(!needs_dependency_bundle([
            "web/node_modules/pkg/package-lock.json"
        ]));
        assert!(needs_dependency_bundle(["web/package-lock.json"]));
    }

    #[test]
    fn a_lockfile_or_a_requirements_file_needs_a_bundle() {
        for path in [
            "Cargo.lock",
            "svc/package-lock.json",
            "uv.lock",
            "requirements.txt",
            "svc/requirements-dev.txt",
            "requirements_test.txt",
            "requirements.dev.txt",
        ] {
            assert!(needs_dependency_bundle([path]), "{path}");
        }
    }

    #[test]
    fn a_tree_without_a_lockfile_needs_no_bundle() {
        for path in [
            "Cargo.toml",
            "package.json",
            "yarn.lock",
            "requirements.in",
            "requirements-.txt",
            "requirements..txt",
            "myrequirements.txt",
        ] {
            assert!(!needs_dependency_bundle([path]), "{path}");
        }
        assert!(!needs_dependency_bundle(std::iter::empty()));
    }
}
