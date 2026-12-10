//! Check commands a repository's root manifests imply. `projects.get_defaults` offers them until
//! the user saves a row. Read-only: it lists the root's top-level entries once, reads at most one
//! manifest per ecosystem up to a size bound, and runs nothing. A root it cannot read, or one no
//! rule recognises, suggests nothing.

use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::path::Path;

use orchestrator_core::project_mode::MAX_CHECKS;
use serde_json::Value;

/// Bounds one manifest read. A `package.json` cut off here does not parse, so it suggests nothing.
const MAX_MANIFEST_BYTES: u64 = 256 * 1024;

/// Files that mark a Python project whose tests run under pytest.
const PYTHON_MARKERS: [&str; 5] = [
    "pyproject.toml",
    "pytest.ini",
    "setup.py",
    "setup.cfg",
    "tox.ini",
];

/// Suffixes of a .NET solution or project file at the root.
const DOTNET_SUFFIXES: [&str; 4] = [".sln", ".slnx", ".csproj", ".fsproj"];

/// The check commands the repository at `root` implies, in detection order, without repeats and
/// at most `MAX_CHECKS` of them: the most a project may save.
pub(crate) fn suggest_checks(root: &Path) -> Vec<Vec<String>> {
    let Some(entries) = RootEntries::read(root) else {
        return Vec::new();
    };
    let mut checks = Vec::new();
    if entries.has_file("Cargo.toml") {
        checks.push(argv(&["cargo", "test"]));
    }
    if entries.has_file("package.json") {
        checks.extend(node_check(root, &entries));
    }
    if entries.has_any_file(&PYTHON_MARKERS) {
        checks.push(python_check(&entries));
    }
    if entries.has_file("go.mod") {
        checks.push(argv(&["go", "test", "./..."]));
    }
    if entries.has_file_ending_with(&DOTNET_SUFFIXES) {
        checks.push(argv(&["dotnet", "test"]));
    }
    if entries.has_file("pom.xml") {
        checks.push(maven_check(&entries));
    }
    if entries.has_any_file(&["build.gradle", "build.gradle.kts"]) {
        checks.push(gradle_check(&entries));
    }
    if entries.has_file("Package.swift") {
        checks.push(argv(&["swift", "test"]));
    }
    checks.extend(ruby_check(&entries));
    if entries.has_file_ending_with(&[".tf"]) {
        checks.push(argv(&["terraform", "validate"]));
    }
    if checks.is_empty() {
        checks.extend(make_check(root, &entries));
    }
    dedupe_and_cap(checks)
}

/// The top-level entries of a repository root, read once.
#[derive(Default)]
struct RootEntries {
    files: HashSet<String>,
    dirs: HashSet<String>,
}

impl RootEntries {
    /// `None` when `root` cannot be listed. Ignores non-UTF-8 names, symlinks and special files.
    fn read(root: &Path) -> Option<Self> {
        let mut entries = Self::default();
        for entry in fs::read_dir(root).ok()?.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if file_type.is_dir() {
                entries.dirs.insert(name);
            } else if file_type.is_file() {
                entries.files.insert(name);
            }
        }
        Some(entries)
    }

    fn has_file(&self, name: &str) -> bool {
        self.files.contains(name)
    }

    fn has_dir(&self, name: &str) -> bool {
        self.dirs.contains(name)
    }

    fn has_any_file(&self, names: &[&str]) -> bool {
        names.iter().any(|name| self.has_file(name))
    }

    fn has_file_ending_with(&self, suffixes: &[&str]) -> bool {
        self.files
            .iter()
            .any(|name| suffixes.iter().any(|suffix| name.ends_with(*suffix)))
    }
}

/// The package's test command when `scripts.test` is real, else its first build-style script.
fn node_check(root: &Path, entries: &RootEntries) -> Option<Vec<String>> {
    let bytes = read_bounded(&root.join("package.json"))?;
    let manifest: Value = serde_json::from_slice(&bytes).ok()?;
    let scripts = manifest.get("scripts")?;
    let script = |name: &str| {
        scripts
            .get(name)
            .and_then(Value::as_str)
            .filter(|body| !body.trim().is_empty())
    };
    let manager = if entries.has_file("pnpm-lock.yaml") {
        "pnpm"
    } else if entries.has_file("yarn.lock") {
        "yarn"
    } else if entries.has_any_file(&["bun.lock", "bun.lockb"]) {
        "bun"
    } else {
        "npm"
    };
    // `npm init` writes a `test` script that only fails; that stub is not a test command.
    if script("test").is_some_and(|body| !body.contains("no test specified")) {
        // `bun test` runs Bun's own test runner, not the package's `test` script.
        let command = if manager == "bun" {
            argv(&["bun", "run", "test"])
        } else {
            argv(&[manager, "test"])
        };
        return Some(command);
    }
    ["check", "typecheck", "lint", "build"]
        .into_iter()
        .find(|name| script(name).is_some())
        .map(|name| argv(&[manager, "run", name]))
}

fn python_check(entries: &RootEntries) -> Vec<String> {
    if entries.has_file("uv.lock") {
        argv(&["uv", "run", "pytest"])
    } else if entries.has_file("poetry.lock") {
        argv(&["poetry", "run", "pytest"])
    } else {
        argv(&["pytest"])
    }
}

/// Maven through the root's wrapper for this platform, else `mvn` on `PATH`.
fn maven_check(entries: &RootEntries) -> Vec<String> {
    let wrapper = if cfg!(windows) {
        entries.has_file("mvnw.cmd").then_some(r".\mvnw.cmd")
    } else {
        entries.has_file("mvnw").then_some("./mvnw")
    };
    argv(&[wrapper.unwrap_or("mvn"), "test"])
}

/// Gradle through the root's wrapper for this platform, else `gradle` on `PATH`.
fn gradle_check(entries: &RootEntries) -> Vec<String> {
    let wrapper = if cfg!(windows) {
        entries.has_file("gradlew.bat").then_some(r".\gradlew.bat")
    } else {
        entries.has_file("gradlew").then_some("./gradlew")
    };
    argv(&[wrapper.unwrap_or("gradle"), "test"])
}

/// RSpec when a bundled root has a `spec` directory, else `rake test` (bundled only with a Gemfile).
fn ruby_check(entries: &RootEntries) -> Option<Vec<String>> {
    let bundled = entries.has_any_file(&["Gemfile", "gems.rb"]);
    if bundled && entries.has_dir("spec") {
        Some(argv(&["bundle", "exec", "rspec"]))
    } else if bundled && entries.has_file("Rakefile") {
        Some(argv(&["bundle", "exec", "rake", "test"]))
    } else if entries.has_file("Rakefile") {
        Some(argv(&["rake", "test"]))
    } else {
        None
    }
}

/// `make test` when the root's Makefile defines a `test` target.
fn make_check(root: &Path, entries: &RootEntries) -> Option<Vec<String>> {
    let makefile = ["GNUmakefile", "Makefile"]
        .into_iter()
        .find(|name| entries.has_file(name))?;
    let bytes = read_bounded(&root.join(makefile))?;
    let found = String::from_utf8_lossy(&bytes)
        .lines()
        .any(defines_test_target);
    found.then(|| argv(&["make", "test"]))
}

/// Whether a Makefile line defines a `test` target. `test:=` and `test::=` assign a variable.
fn defines_test_target(line: &str) -> bool {
    let Some(rest) = line.strip_prefix("test") else {
        return false;
    };
    let Some(rest) = rest.trim_start().strip_prefix(':') else {
        return false;
    };
    !rest.trim_start_matches(':').trim_start().starts_with('=')
}

/// The first `MAX_MANIFEST_BYTES` of a regular file `path`, or `None` when it is missing,
/// a symlink, a special file (such as a FIFO), or unreadable.
fn read_bounded(path: &Path) -> Option<Vec<u8>> {
    if !fs::symlink_metadata(path).ok()?.file_type().is_file() {
        return None;
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    let file = options.open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_MANIFEST_BYTES).read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

/// Keeps the first of each command and at most `MAX_CHECKS`, so a suggestion always saves.
fn dedupe_and_cap(checks: Vec<Vec<String>>) -> Vec<Vec<String>> {
    let mut unique: Vec<Vec<String>> = Vec::new();
    for check in checks {
        if !unique.contains(&check) {
            unique.push(check);
        }
    }
    unique.truncate(MAX_CHECKS);
    unique
}

fn argv(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|part| (*part).to_owned()).collect()
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde_json::json;

    use super::*;

    /// The checks suggested for a new root holding `files`, each a name and its contents.
    fn suggest(files: &[(&str, &str)]) -> Vec<Vec<String>> {
        let root = tempfile::tempdir().unwrap();
        for (name, contents) in files {
            let path = root.path().join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, contents).unwrap();
        }
        suggest_checks(root.path())
    }

    fn commands(expected: &[&[&str]]) -> Vec<Vec<String>> {
        expected.iter().map(|command| argv(command)).collect()
    }

    #[test]
    fn a_missing_or_empty_root_suggests_nothing() {
        let root = tempfile::tempdir().unwrap();
        assert!(suggest_checks(&root.path().join("missing")).is_empty());
        assert!(suggest_checks(root.path()).is_empty());
    }

    #[test]
    fn each_ecosystem_manifest_suggests_its_check() {
        type Case<'a> = (&'a [(&'a str, &'a str)], &'a [&'a [&'a str]]);
        let cases: &[Case<'_>] = &[
            (&[("Cargo.toml", "")], &[&["cargo", "test"]]),
            (&[("go.mod", "module example\n")], &[&["go", "test", "./..."]]),
            (&[("app.fsproj", "")], &[&["dotnet", "test"]]),
            (&[("main.tf", "")], &[&["terraform", "validate"]]),
            (&[("Package.swift", "")], &[&["swift", "test"]]),
        ];
        for (files, expected) in cases {
            assert_eq!(suggest(files), commands(expected), "{files:?}");
        }
    }

    #[test]
    fn a_node_root_runs_its_test_script_through_the_lockfile_manager() {
        let package = json!({"scripts": {"test": "vitest run", "build": "tsc"}}).to_string();
        assert_eq!(
            suggest(&[("package.json", package.as_str()), ("pnpm-lock.yaml", "")]),
            commands(&[&["pnpm", "test"]])
        );
        assert_eq!(
            suggest(&[("package.json", package.as_str()), ("bun.lock", "")]),
            commands(&[&["bun", "run", "test"]])
        );
    }

    #[test]
    fn an_npm_init_test_stub_falls_back_to_a_build_script() {
        let package = json!({
            "scripts": {
                "test": "echo \"Error: no test specified\" && exit 1",
                "build": "tsc",
            }
        })
        .to_string();
        assert_eq!(
            suggest(&[("package.json", package.as_str())]),
            commands(&[&["npm", "run", "build"]])
        );
    }

    #[test]
    fn a_python_root_runs_pytest_through_its_lockfile_tool() {
        assert_eq!(
            suggest(&[("pyproject.toml", ""), ("uv.lock", "")]),
            commands(&[&["uv", "run", "pytest"]])
        );
        assert_eq!(suggest(&[("setup.cfg", "")]), commands(&[&["pytest"]]));
    }

    #[test]
    fn a_make_test_target_is_the_fallback_check() {
        let makefile = "build:\n\tcc main.c\n\ntest: build\n\t./run-tests\n";
        assert_eq!(
            suggest(&[("Makefile", makefile)]),
            commands(&[&["make", "test"]])
        );
        // A variable named `test` defines no target.
        assert!(suggest(&[("Makefile", "test:=1\n")]).is_empty());
        assert_eq!(
            suggest(&[("Cargo.toml", ""), ("Makefile", "test:\n")]),
            commands(&[&["cargo", "test"]])
        );
    }

    #[test]
    fn a_polyglot_root_lists_each_ecosystem_in_detection_order() {
        let package = json!({"scripts": {"test": "jest"}}).to_string();
        assert_eq!(
            suggest(&[("package.json", package.as_str()), ("Cargo.toml", "")]),
            commands(&[&["cargo", "test"], &["npm", "test"]])
        );
    }

    #[test]
    fn suggestions_stop_at_the_most_checks_a_project_may_save() {
        let package = json!({"scripts": {"test": "jest"}}).to_string();
        let suggested = suggest(&[
            ("Cargo.toml", ""),
            ("package.json", package.as_str()),
            ("pyproject.toml", ""),
            ("go.mod", ""),
            ("app.csproj", ""),
            ("pom.xml", ""),
            ("build.gradle", ""),
            ("Package.swift", ""),
            ("Rakefile", ""),
            ("main.tf", ""),
        ]);
        assert_eq!(
            suggested,
            commands(&[
                &["cargo", "test"],
                &["npm", "test"],
                &["pytest"],
                &["go", "test", "./..."],
                &["dotnet", "test"],
                &["mvn", "test"],
                &["gradle", "test"],
                &["swift", "test"],
            ])
        );
    }

    #[test]
    fn a_ruby_root_runs_rspec_when_it_has_specs_and_rake_test_otherwise() {
        assert_eq!(
            suggest(&[("Gemfile", ""), ("spec/a_spec.rb", "")]),
            commands(&[&["bundle", "exec", "rspec"]])
        );
        assert_eq!(
            suggest(&[("Gemfile", ""), ("Rakefile", "")]),
            commands(&[&["bundle", "exec", "rake", "test"]])
        );
        assert_eq!(
            suggest(&[("Rakefile", "")]),
            commands(&[&["rake", "test"]])
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn maven_and_gradle_prefer_the_root_wrapper() {
        assert_eq!(
            suggest(&[("pom.xml", ""), ("mvnw", "")]),
            commands(&[&["./mvnw", "test"]])
        );
        assert_eq!(
            suggest(&[("build.gradle", ""), ("gradlew", "")]),
            commands(&[&["./gradlew", "test"]])
        );
    }

    #[cfg(windows)]
    #[test]
    fn maven_and_gradle_prefer_the_root_wrapper_on_windows() {
        assert_eq!(
            suggest(&[("pom.xml", ""), ("mvnw.cmd", "")]),
            commands(&[&[r".\mvnw.cmd", "test"]])
        );
        assert_eq!(
            suggest(&[("build.gradle", ""), ("gradlew.bat", "")]),
            commands(&[&[r".\gradlew.bat", "test"]])
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_or_symlink_manifest_is_skipped_without_blocking() {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().unwrap();
        let fifo = root.path().join("package.json");
        let c_fifo = CString::new(fifo.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0);
        symlink(&fifo, root.path().join("Makefile")).unwrap();

        assert!(suggest_checks(root.path()).is_empty());
        assert!(read_bounded(&fifo).is_none());
    }
}
