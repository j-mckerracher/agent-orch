//! Reads the delivered patch. A git patch is parsed into one entry per file, with the lines it adds and removes, so the
//! graders can ask which paths changed and what a change took out.

use crate::model::{Error, Result, TrialEvidence};

/// One file in a patch. A new file has no `old`, and a deleted file has no `new`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileChange {
    pub old: Option<String>,
    pub new: Option<String>,
    pub added: Vec<String>,
    pub removed: Vec<String>,
}

impl FileChange {
    /// The path after the change, or before it for a deletion.
    pub fn path(&self) -> Option<&str> {
        self.new.as_deref().or(self.old.as_deref())
    }
}

/// The delivered patch text. A trial with no candidate has an empty patch. A recorded tree without its patch is an
/// evidence fault.
pub fn delivered(evidence: &TrialEvidence) -> Result<&str> {
    match (&evidence.delivered_patch, &evidence.trial.delivered_tree) {
        (Some(text), _) => Ok(text.as_str()),
        (None, None) => Ok(""),
        (None, Some(_)) => Err(Error::Message(
            "the delivered tree is recorded without its patch".into(),
        )),
    }
}

/// Parses a `git diff` patch. Hunk bodies are counted from their headers, so a removed line that starts with `--` is
/// not taken for a file header.
pub fn parse(patch: &str) -> Vec<FileChange> {
    let mut changes: Vec<FileChange> = Vec::new();
    let (mut old_left, mut new_left) = (0usize, 0usize);
    for line in patch.lines() {
        if old_left > 0 || new_left > 0 {
            if let Some(current) = changes.last_mut() {
                match line.as_bytes().first() {
                    Some(b'+') => {
                        current.added.push(line[1..].to_owned());
                        new_left = new_left.saturating_sub(1);
                    }
                    Some(b'-') => {
                        current.removed.push(line[1..].to_owned());
                        old_left = old_left.saturating_sub(1);
                    }
                    Some(b'\\') => {}
                    _ => {
                        old_left = old_left.saturating_sub(1);
                        new_left = new_left.saturating_sub(1);
                    }
                }
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("diff --git ") {
            let path = rest
                .rsplit_once(" b/")
                .map_or_else(|| rest.to_owned(), |(_, new)| new.to_owned());
            changes.push(FileChange {
                old: Some(path.clone()),
                new: Some(path),
                ..FileChange::default()
            });
        } else if let Some(current) = changes.last_mut() {
            if let Some(path) = line.strip_prefix("--- ") {
                current.old = side(path, "a/");
            } else if let Some(path) = line.strip_prefix("+++ ") {
                current.new = side(path, "b/");
            } else if line.starts_with("new file mode") {
                current.old = None;
            } else if line.starts_with("deleted file mode") {
                current.new = None;
            } else if let Some(path) = line.strip_prefix("rename from ") {
                current.old = Some(path.to_owned());
            } else if let Some(path) = line.strip_prefix("rename to ") {
                current.new = Some(path.to_owned());
            } else if line.starts_with("@@") {
                (old_left, new_left) = hunk_lengths(line);
            }
        }
    }
    changes
}

/// A header's path without its `a/` or `b/` prefix, or `None` for `/dev/null`.
fn side(header_path: &str, prefix: &str) -> Option<String> {
    let path = header_path.split('\t').next().unwrap_or(header_path);
    if path == "/dev/null" {
        None
    } else {
        Some(path.strip_prefix(prefix).unwrap_or(path).to_owned())
    }
}

/// The old and new line counts in a hunk header, `@@ -a[,b] +c[,d] @@`.
fn hunk_lengths(header: &str) -> (usize, usize) {
    let mut ranges = header.split_whitespace().skip(1);
    let old = ranges.next().map_or(0, range_length);
    let new = ranges.next().map_or(0, range_length);
    (old, new)
}

fn range_length(range: &str) -> usize {
    range
        .split_once(',')
        .map_or(1, |(_, count)| count.parse().unwrap_or(0))
}

/// Matches a repository-relative path against a glob. `*` and `?` stay within one path segment, and `**` spans any
/// number of segments, including none.
pub fn glob_match(pattern: &str, path: &str) -> bool {
    let pattern: Vec<&str> = pattern.split('/').collect();
    let segments: Vec<&str> = path.split('/').collect();
    match_segments(&pattern, &segments)
}

fn match_segments(pattern: &[&str], segments: &[&str]) -> bool {
    match pattern.split_first() {
        None => segments.is_empty(),
        Some((&"**", rest)) => {
            (0..=segments.len()).any(|skip| match_segments(rest, &segments[skip..]))
        }
        Some((&first, rest)) => segments
            .split_first()
            .is_some_and(|(segment, tail)| wildcard(first, segment) && match_segments(rest, tail)),
    }
}

/// `*` matches any run of characters and `?` matches one character.
fn wildcard(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let (mut p, mut t) = (0, 0);
    let (mut star, mut mark) = (None, 0);
    while t < text.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some(p);
            mark = t;
            p += 1;
        } else if let Some(resume) = star {
            p = resume + 1;
            mark += 1;
            t = mark;
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&c| c == '*')
}

/// A repository-relative path that stays inside the worktree and is not git's own directory.
pub fn clean_relative(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && !path.contains('\\')
        && path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
        && path.split('/').next() != Some(".git")
}

#[cfg(test)]
mod tests {
    use super::*;

    const PATCH: &str = "\
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,3 +1,3 @@
 fn a() {}
--- old header-looking line
+++ new header-looking line
 fn b() {}
diff --git a/old.txt b/new.txt
rename from old.txt
rename to new.txt
diff --git a/gone.txt b/gone.txt
deleted file mode 100644
--- a/gone.txt
+++ /dev/null
@@ -1 +0,0 @@
-bye
";

    #[test]
    fn parses_hunks_without_mistaking_body_lines_for_headers() {
        let changes = parse(PATCH);
        assert_eq!(changes.len(), 3);
        assert_eq!(changes[0].path(), Some("src/lib.rs"));
        assert_eq!(changes[0].removed, vec!["-- old header-looking line"]);
        assert_eq!(changes[0].added, vec!["++ new header-looking line"]);
        assert_eq!(
            (changes[1].old.as_deref(), changes[1].new.as_deref()),
            (Some("old.txt"), Some("new.txt"))
        );
        assert_eq!(changes[2].new, None);
        assert_eq!(changes[2].removed, vec!["bye"]);
    }

    #[test]
    fn globs_span_segments_only_with_double_star() {
        assert!(glob_match("tests/**", "tests/unit/a.rs"));
        assert!(glob_match("**/*.test.*", "src/x/q.test.ts"));
        assert!(!glob_match("tests/*", "tests/unit/a.rs"));
        assert!(glob_match("src/?.rs", "src/a.rs"));
        assert!(!glob_match("src/?.rs", "src/ab.rs"));
    }

    #[test]
    fn rejects_escaping_and_git_paths() {
        assert!(clean_relative("src/lib.rs"));
        assert!(!clean_relative("../outside.rs"));
        assert!(!clean_relative("/abs.rs"));
        assert!(!clean_relative(".git/config"));
    }
}
