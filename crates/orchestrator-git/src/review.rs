//! The git settings a review checkout runs under.
//!
//! A review slot holds code a remote worker returned, so every git step that writes or resets it
//! runs with the laptop's attributes files and its filter, diff and merge drivers switched off.
//! Git reads `.git/info/attributes` from the shared git directory in every worktree, and no config
//! switches its rules off, so a repository that has rules there is refused instead.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

use crate::error::{stderr_detail, Error};
use crate::git::slot_git_command;
use crate::repository::Repository;

/// The overrides a review runs under, carried as environment config. Git and treehouse both read
/// them, and they win over every config file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewGuard {
    settings: Vec<(String, String)>,
}

impl ReviewGuard {
    /// The guard for `repository`. Refuses while its shared `info/attributes` holds a rule.
    pub fn for_repository(repository: &Repository) -> Result<Self, Error> {
        let shared = repository.git_common_dir().join("info").join("attributes");
        match std::fs::read_to_string(&shared) {
            Ok(text) if text.lines().any(is_rule) => {
                return Err(Error::AttributesNotNeutralised { path: shared });
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let drivers = driver_names(repository.path())?;
        Ok(Self {
            settings: guard_settings(&drivers),
        })
    }

    /// Adds the guard to `command`: no attributes file outside the repository is read, no configured driver
    /// runs, and no replacement object stands in for the commit it replaces.
    pub fn apply(&self, command: &mut Command) {
        command.env("GIT_ATTR_NOSYSTEM", "1");
        command.env("GIT_NO_REPLACE_OBJECTS", "1");
        command.env("GIT_CONFIG_COUNT", self.settings.len().to_string());
        for (index, (key, value)) in self.settings.iter().enumerate() {
            command.env(format!("GIT_CONFIG_KEY_{index}"), key);
            command.env(format!("GIT_CONFIG_VALUE_{index}"), value);
        }
    }
}

/// A line that holds an attribute rule: neither blank nor a comment.
fn is_rule(line: &str) -> bool {
    let line = line.trim();
    !line.is_empty() && !line.starts_with('#')
}

/// The section and name of every filter, diff and merge driver the effective config names.
fn driver_names(repository: &Path) -> Result<BTreeSet<(String, String)>, Error> {
    let output = slot_git_command(repository)
        .args([
            "config",
            "--name-only",
            "--get-regexp",
            r"^(filter|diff|merge)\.",
        ])
        .output()?;
    // Git exits 1 when no key matches, which means no driver at all.
    if output.status.code() == Some(1) {
        return Ok(BTreeSet::new());
    }
    if !output.status.success() {
        return Err(Error::Git {
            step: "list driver config",
            status: output.status,
            stderr: stderr_detail(&output.stderr),
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(driver_key)
        .collect())
}

/// The section and name of a `filter.<name>.<variable>`, `diff.<name>.<variable>` or
/// `merge.<name>.<variable>` key. A name may contain dots, so the variable is the last segment.
fn driver_key(key: &str) -> Option<(String, String)> {
    let (section, rest) = key.split_once('.')?;
    let (name, _variable) = rest.rsplit_once('.')?;
    let driver = matches!(section, "filter" | "diff" | "merge") && !name.is_empty();
    driver.then(|| (section.to_owned(), name.to_owned()))
}

/// The settings a review runs under: no attributes file outside the repository, hooks and the
/// fsmonitor off, and every named driver's commands emptied, so a driver the laptop configures is
/// never run on returned code.
fn guard_settings(drivers: &BTreeSet<(String, String)>) -> Vec<(String, String)> {
    let mut settings = vec![
        ("core.attributesFile".to_owned(), String::new()),
        ("core.fsmonitor".to_owned(), "false".to_owned()),
        ("core.hooksPath".to_owned(), "/dev/null".to_owned()),
        ("core.longpaths".to_owned(), "true".to_owned()),
    ];
    for (section, name) in drivers {
        let commands: &[&str] = match section.as_str() {
            "filter" => &["clean", "smudge", "process"],
            "diff" => &["textconv", "command"],
            _ => &["driver"],
        };
        for variable in commands {
            settings.push((format!("{section}.{name}.{variable}"), String::new()));
        }
        if section == "filter" {
            settings.push((format!("filter.{name}.required"), "false".to_owned()));
        }
    }
    settings
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dotted_driver_name_is_kept_whole_so_its_commands_are_emptied() {
        assert_eq!(
            driver_key("filter.a.b.smudge"),
            Some(("filter".to_owned(), "a.b".to_owned()))
        );
        assert_eq!(
            driver_key("merge.union.driver"),
            Some(("merge".to_owned(), "union".to_owned()))
        );
        assert_eq!(driver_key("core.attributesfile"), None);
        assert_eq!(driver_key("filter.lfs"), None);
    }

    #[test]
    fn a_named_filter_has_its_commands_emptied_and_is_not_required() {
        let drivers = BTreeSet::from([("filter".to_owned(), "lfs".to_owned())]);
        let settings = guard_settings(&drivers);
        for key in [
            "filter.lfs.clean",
            "filter.lfs.smudge",
            "filter.lfs.process",
        ] {
            assert!(settings.contains(&(key.to_owned(), String::new())), "{key}");
        }
        assert!(settings.contains(&("filter.lfs.required".to_owned(), "false".to_owned())));
    }
}
