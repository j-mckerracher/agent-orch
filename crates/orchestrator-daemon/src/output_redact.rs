//! Best-effort credential redaction for retained agent output (DPES-848).
//!
//! The output ring passes every completed line through [`Redactor::redact`]
//! before storing it, so `sessions.output_tail` does not return a matched secret.
//! This is best-effort pattern matching, not a guarantee. Known limits:
//! - credential formats not listed here are not recognised;
//! - an unquoted value ends at its first space, so later words of a multi-word
//!   unquoted secret stay;
//! - a single-dash flag such as `-p <value>` is not matched, because `-p` also
//!   names ordinary options (ports, paths);
//! - a flag and its value in separate JSON array elements are not matched;
//! - a secret that spans lines is matched only inside PEM/PGP private key blocks.
//!
//! Each match becomes `[REDACTED]`; the field name, scheme or URL around it stays:
//! - `Authorization` and `Proxy-Authorization` values, and `Bearer <token>`;
//! - the password in a URL's userinfo, up to the last `@` before the host
//!   (`scheme://user:[REDACTED]@host`);
//! - GitHub, AWS, Google, Slack, Anthropic and OpenAI style keys, and JWTs;
//! - values of fields whose name ends in a secret word (`password`, `token`,
//!   `api_key`, `client_secret`, ...), as `name=value`, `name: value` or JSON.
//!   A quoted value may hold escaped quotes; one with no closing quote is
//!   redacted to the end of the line;
//! - the value after `--password`, `--token`, `--secret`, `--api-key`,
//!   `--apikey` and `--client-secret`, separated by a space or `=`;
//! - private key bodies, from a BEGIN line containing `PRIVATE KEY` (RSA, EC,
//!   PGP `PRIVATE KEY BLOCK`, ...) to its END line. A block that never ends
//!   blanks the rest of that stream's output.

use std::borrow::Cow;
use std::sync::LazyLock;

use regex::Regex;

const REDACTED: &str = "[REDACTED]";
/// `pre` and `post` keep the context a rule captures around the secret; a rule
/// without those groups expands them to nothing.
const REPLACEMENT: &str = "${pre}[REDACTED]${post}";

/// Redaction state for one output stream: whether a PEM private key block is open.
#[derive(Default)]
pub(crate) struct Redactor {
    in_pem: bool,
}

impl Redactor {
    /// Returns `line` with every matched credential replaced.
    pub(crate) fn redact(&mut self, line: String) -> String {
        let mut text = self.blank_pem_bodies(line);
        for rule in &PATTERNS.rules {
            if let Cow::Owned(next) = rule.replace_all(&text, REPLACEMENT) {
                text = next;
            }
        }
        text
    }

    /// Blanks PEM private key bodies, keeping the BEGIN and END marker lines.
    fn blank_pem_bodies(&mut self, line: String) -> String {
        if !self.in_pem && !PATTERNS.pem_begin.is_match(&line) {
            return line;
        }
        let mut out = String::with_capacity(line.len());
        let mut rest = line.as_str();
        loop {
            if !self.in_pem {
                let Some(begin) = PATTERNS.pem_begin.find(rest) else {
                    out.push_str(rest);
                    return out;
                };
                out.push_str(&rest[..begin.end()]);
                rest = &rest[begin.end()..];
                self.in_pem = true;
            }
            let Some(end) = PATTERNS.pem_end.find(rest) else {
                out.push_str(blank(rest));
                return out;
            };
            out.push_str(blank(&rest[..end.start()]));
            out.push_str(end.as_str());
            rest = &rest[end.end()..];
            self.in_pem = false;
        }
    }
}

/// Key material becomes `[REDACTED]`; whitespace-only spans are kept as they are.
fn blank(span: &str) -> &str {
    if span.trim().is_empty() {
        span
    } else {
        REDACTED
    }
}

struct Patterns {
    pem_begin: Regex,
    pem_end: Regex,
    rules: Vec<Regex>,
}

static PATTERNS: LazyLock<Patterns> = LazyLock::new(|| Patterns {
    pem_begin: compile(r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY[A-Z0-9 ]*-----"),
    pem_end: compile(r"-----END [A-Z0-9 ]*PRIVATE KEY[A-Z0-9 ]*-----"),
    rules: rule_sources()
        .iter()
        .map(|source| compile(source))
        .collect(),
});

fn compile(source: &str) -> Regex {
    Regex::new(source).expect("redaction pattern compiles")
}

/// Rule sources in application order. The regex engine runs each rule in time
/// linear in the line length.
fn rule_sources() -> Vec<String> {
    // The secret word must end the field name and be followed by a separator,
    // so `token_count`, `input_tokens` and `passwords_reset` do not match.
    let name = "[A-Za-z0-9_.-]*(?i-u:password|passwd|secret|token|api[_.-]?key|access[_.-]?key|private[_.-]?key|credentials?|client[_.-]?secret|secret[_.-]?key)";
    let mut rules: Vec<String> = [
        // Authorization and Proxy-Authorization values; an optional scheme is kept.
        r#"(?P<pre>(?i-u:proxy-authorization|authorization)["']?[ \t]*[:=][ \t]*["']?(?:(?i-u:bearer|basic|token|digest)[ \t]+)?)[A-Za-z0-9._~+/=-][^ \t\r\n"',;]*"#,
        // `Bearer <token>` anywhere in text.
        r"(?P<pre>(?i-u:\bbearer)[ \t]+)[A-Za-z0-9._~+/-]{8,}=*",
        // Password in URL userinfo: scheme://user:password@host. The password runs
        // to the last `@` before the host, so it may contain `@`.
        r"(?P<pre>[A-Za-z][A-Za-z0-9+.-]*://[^ \t\r\n/?#@:]*:)[^ \t\r\n/?#]+(?P<post>@)",
        // Value of a secret flag, separated by a space; `--flag=value` is a field rule.
        r#"(?P<pre>(?:^|[ \t])--(?i-u:password|token|secret|api-key|apikey|client-secret)[ \t]+)(?:"(?:[^"\\\r\n]|\\.?)*(?:"|$)|'[^'\r\n]*(?:'|$)|[^ \t\r\n]+)"#,
        r"gh[pousr]_[A-Za-z0-9]{20,}",
        r"github_pat_[A-Za-z0-9_]{20,}",
        r"(?-u:\b)(?:AKIA|ASIA)[0-9A-Z]{16}",
        r"AIza[0-9A-Za-z_-]{30,}",
        r"ya29\.[0-9A-Za-z_-]{20,}",
        // Google OAuth refresh tokens.
        r"(?-u:\b)1//[0-9A-Za-z_-]{20,}",
        r"xox[baprs]-[0-9A-Za-z-]{10,}",
        // Anthropic (sk-ant-...) and OpenAI (sk-..., sk-proj-...) keys.
        r"(?-u:\b)sk-[A-Za-z0-9_-]{20,}",
        // JWT: header and payload are JSON objects, so both start with eyJ.
        r"eyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]*",
    ]
    .map(str::to_owned)
    .into();
    // Secret-named fields. A quoted value keeps its quotes, may hold spaces and
    // backslash escapes, and ends at the line end if it is never closed.
    rules.push(format!(
        r#"(?P<pre>{name}["']?[ \t]*[:=][ \t]*")(?:[^"\\\r\n]|\\.?)+(?P<post>"|$)"#
    ));
    rules.push(format!(
        r#"(?P<pre>{name}["']?[ \t]*[:=][ \t]*')(?:[^'\\\r\n]|\\.?)+(?P<post>'|$)"#
    ));
    rules.push(format!(
        r#"(?P<pre>{name}["']?[ \t]*[:=][ \t]*)[^ \t\r\n"',;}}\[\]]+"#
    ));
    rules
}

#[cfg(test)]
mod tests {
    use super::*;

    fn redact_one(line: &str) -> String {
        Redactor::default().redact(line.to_owned())
    }

    /// Secrets are built at runtime so no token-shaped literal is in the source.
    #[test]
    fn each_credential_pattern_is_replaced_and_its_context_kept() {
        let cases = [
            (
                format!("Authorization: Bearer {}", "a".repeat(20)),
                "Authorization: Bearer [REDACTED]",
            ),
            (
                format!("Proxy-Authorization: Basic {}", "b".repeat(20)),
                "Proxy-Authorization: Basic [REDACTED]",
            ),
            (
                format!("Authorization: {}", "c".repeat(20)),
                "Authorization: [REDACTED]",
            ),
            (
                format!("call with Bearer {} today", "d".repeat(24)),
                "call with Bearer [REDACTED] today",
            ),
            (
                format!("clone ghp_{} now", "e".repeat(36)),
                "clone [REDACTED] now",
            ),
            (format!("gho_{}", "f".repeat(36)), "[REDACTED]"),
            (format!("ghu_{}", "g".repeat(36)), "[REDACTED]"),
            (format!("ghs_{}", "h".repeat(36)), "[REDACTED]"),
            (format!("ghr_{}", "i".repeat(36)), "[REDACTED]"),
            (
                format!("github_pat_{}_{}", "j".repeat(22), "k".repeat(59)),
                "[REDACTED]",
            ),
            (
                format!("key {}{}", "AKIA", "L".repeat(16)),
                "key [REDACTED]",
            ),
            (
                format!("{}{} tail", "ASIA", "M".repeat(16)),
                "[REDACTED] tail",
            ),
            (
                format!("aws_secret_access_key = {}", "n".repeat(40)),
                "aws_secret_access_key = [REDACTED]",
            ),
            (format!("maps AIza{}", "o".repeat(35)), "maps [REDACTED]"),
            (format!("ya29.{}", "p".repeat(30)), "[REDACTED]"),
            (
                format!("refresh 1//{}", "q".repeat(30)),
                "refresh [REDACTED]",
            ),
            (format!("slack xoxb-{}", "1".repeat(12)), "slack [REDACTED]"),
            (format!("sk-ant-{}", "r".repeat(24)), "[REDACTED]"),
            (format!("sk-proj-{}", "s".repeat(24)), "[REDACTED]"),
            (
                format!(
                    "jwt eyJ{}.eyJ{}.{}",
                    "t".repeat(12),
                    "u".repeat(12),
                    "v".repeat(12)
                ),
                "jwt [REDACTED]",
            ),
            (
                format!("https://alice:{}@example.com/x", "w".repeat(12)),
                "https://alice:[REDACTED]@example.com/x",
            ),
            (format!("password={}", "hunter2"), "password=[REDACTED]"),
            (
                format!(r#"{{"api_key": "{}"}}"#, "abc123xyz"),
                r#"{"api_key": "[REDACTED]"}"#,
            ),
            (
                format!("client_secret: {}", "s3cr3t"),
                "client_secret: [REDACTED]",
            ),
            (
                format!("export DB_PASSWORD={}", "hunter2"),
                "export DB_PASSWORD=[REDACTED]",
            ),
            (
                r#""passwd": "two words here""#.to_owned(),
                r#""passwd": "[REDACTED]""#,
            ),
            (
                format!("private_key: {}", "keymaterial"),
                "private_key: [REDACTED]",
            ),
            (format!("SECRET_KEY={}", "abc"), "SECRET_KEY=[REDACTED]"),
        ];
        for (input, expected) in cases {
            assert_eq!(redact_one(&input), expected, "input: {input}");
        }
    }

    #[test]
    fn ordinary_text_and_code_pass_through_unchanged() {
        for line in [
            "compiling orchestrator-daemon v0.1.0",
            "let token_count = input_tokens + 1;",
            "fn bearer_auth(req: &Request) -> bool {",
            "max_tokens: 4096, passwords_reset: 2",
            "task-manager-description-for-the-long-name",
            "see https://example.com:8443/docs?q=1",
            "Authorization header is required",
            "password: ",
            "docker run -p 8080:80 --token-count 5 --tokens 2 --password-file /run/key",
            r#"{"type":"item.completed","item":{"id":"i1"}}"#,
        ] {
            assert_eq!(redact_one(line), line);
        }
    }

    #[test]
    fn a_pem_private_key_is_blanked_line_by_line_with_its_markers_kept() {
        let begin = format!("-----BEGIN {}PRIVATE KEY-----", "RSA ");
        let end = format!("-----END {}PRIVATE KEY-----", "RSA ");
        let body = "m".repeat(64);
        let mut redactor = Redactor::default();
        let out: Vec<String> = [
            "before",
            begin.as_str(),
            body.as_str(),
            body.as_str(),
            end.as_str(),
            "after",
        ]
        .into_iter()
        .map(|line| redactor.redact(line.to_owned()))
        .collect();
        assert_eq!(
            out,
            [
                "before",
                begin.as_str(),
                "[REDACTED]",
                "[REDACTED]",
                end.as_str(),
                "after"
            ]
        );
    }

    #[test]
    fn a_key_body_sharing_the_end_line_is_blanked_up_to_the_marker() {
        let begin = format!("-----BEGIN {}PRIVATE KEY-----", "EC ");
        let end = format!("-----END {}PRIVATE KEY-----", "EC ");
        let mut redactor = Redactor::default();
        redactor.redact(begin);
        assert_eq!(
            redactor.redact(format!("tailchunk{end}")),
            format!("[REDACTED]{end}")
        );
    }

    #[test]
    fn a_single_line_private_key_block_is_blanked_between_its_markers() {
        let begin = format!("-----BEGIN {}PRIVATE KEY-----", "RSA ");
        let end = format!("-----END {}PRIVATE KEY-----", "RSA ");
        let line = format!("key: {begin}{}{end} trailing", "m".repeat(64));
        assert_eq!(
            redact_one(&line),
            format!("key: {begin}[REDACTED]{end} trailing")
        );
    }

    #[test]
    fn an_unterminated_private_key_block_redacts_the_rest_of_the_output() {
        let begin = format!("-----BEGIN {}PRIVATE KEY-----", "RSA ");
        let mut redactor = Redactor::default();
        let out: Vec<String> = [begin.as_str(), "after the key", "still in it"]
            .into_iter()
            .map(|line| redactor.redact(line.to_owned()))
            .collect();
        assert_eq!(out, [begin.as_str(), "[REDACTED]", "[REDACTED]"]);
    }

    #[test]
    fn a_url_password_holding_at_signs_is_redacted_up_to_the_last_one() {
        let line = format!("https://u:{}@example.com/a@b", "pa@ss@word");
        assert_eq!(redact_one(&line), "https://u:[REDACTED]@example.com/a@b");
    }

    #[test]
    fn a_quoted_value_holding_escaped_quotes_is_redacted_whole() {
        let cases = [
            (
                format!(r#"{{"password":"{}"}}"#, r#"ab\"cd"#),
                r#"{"password":"[REDACTED]"}"#,
            ),
            (
                format!(r#"{{"password":"{}"}}"#, r#"ab\\"#),
                r#"{"password":"[REDACTED]"}"#,
            ),
            (
                format!("token: '{}' done", r"it\'s"),
                "token: '[REDACTED]' done",
            ),
            (
                format!(r#""password": "{}"#, "two words he"),
                r#""password": "[REDACTED]"#,
            ),
        ];
        for (input, expected) in cases {
            assert_eq!(redact_one(&input), expected, "input: {input}");
        }
    }

    #[test]
    fn a_pgp_private_key_block_is_blanked_until_its_end_line() {
        let begin = format!("-----BEGIN {} KEY BLOCK-----", "PGP PRIVATE");
        let end = format!("-----END {} KEY BLOCK-----", "PGP PRIVATE");
        let mut redactor = Redactor::default();
        let out: Vec<String> = [
            "Version: x",
            begin.as_str(),
            "Version: y",
            "",
            "bWF0ZXJpYWw=",
            end.as_str(),
            "after",
        ]
        .into_iter()
        .map(|line| redactor.redact(line.to_owned()))
        .collect();
        assert_eq!(
            out,
            [
                "Version: x",
                begin.as_str(),
                "[REDACTED]",
                "",
                "[REDACTED]",
                end.as_str(),
                "after"
            ]
        );
    }

    #[test]
    fn a_secret_flag_value_is_redacted_after_a_space_or_an_equals_sign() {
        for flag in [
            "--password",
            "--token",
            "--secret",
            "--api-key",
            "--apikey",
            "--client-secret",
        ] {
            assert_eq!(
                redact_one(&format!("run {flag} hunter2 --verbose")),
                format!("run {flag} [REDACTED] --verbose")
            );
            assert_eq!(
                redact_one(&format!("run {flag}=hunter2 --verbose")),
                format!("run {flag}=[REDACTED] --verbose")
            );
        }
        assert_eq!(
            redact_one(r#"--password "two words" -p 80"#),
            r#"--password [REDACTED] -p 80"#
        );
    }

    #[test]
    fn very_long_lines_are_redacted_in_linear_time() {
        let at_signs = format!("https://u:{}@host", "a@".repeat(200_000));
        assert_eq!(redact_one(&at_signs), "https://u:[REDACTED]@host");
        let escapes = format!(r#"password: "{}""#, r#"\""#.repeat(200_000));
        assert_eq!(redact_one(&escapes), r#"password: "[REDACTED]""#);
        let flags = format!("{}--password x", "--token ".repeat(100_000));
        assert!(!redact_one(&flags).contains(" x"));
    }

    #[test]
    fn a_long_line_is_redacted_all_the_way_to_its_end() {
        let line = format!("{}token={}", "a ".repeat(2000), "ghost");
        assert_eq!(
            redact_one(&line),
            format!("{}token=[REDACTED]", "a ".repeat(2000))
        );
    }
}
