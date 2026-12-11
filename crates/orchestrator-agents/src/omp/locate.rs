//! Pure OMP executable resolution and version-gate helpers.
//!
//! Release builds resolve only the bundled OMP binary (next to `current_exe()`
//! or `../Resources/omp/omp` on macOS). Debug builds check
//! `AGENT_ORCH_OMP_PROGRAM`, then the bundled binary, then `PATH`.

use std::path::{Path, PathBuf};

use crate::locate::locate_program;
use crate::omp::{OmpSource, ResolvedOmp, MIN_OMP_VERSION};

/// Environment variable overriding the OMP binary in debug builds.
pub const OMP_PROGRAM_ENV: &str = "AGENT_ORCH_OMP_PROGRAM";

/// Pure resolver used by both debug and release entry points.
pub fn resolve_omp_for_mode(
    debug_build: bool,
    bundled: Option<PathBuf>,
    override_path: Option<PathBuf>,
    path_lookup: Option<PathBuf>,
) -> Option<ResolvedOmp> {
    if !debug_build {
        return bundled.map(|program| ResolvedOmp {
            program,
            source: OmpSource::Bundled,
        });
    }
    if let Some(program) = override_path {
        return Some(ResolvedOmp {
            program,
            source: OmpSource::Override,
        });
    }
    if let Some(program) = bundled {
        return Some(ResolvedOmp {
            program,
            source: OmpSource::Bundled,
        });
    }
    path_lookup.map(|program| ResolvedOmp {
        program,
        source: OmpSource::Path,
    })
}

/// Resolve OMP according to the active build profile (`cfg!(debug_assertions)`).
pub fn resolve_omp(
    bundled: Option<PathBuf>,
    override_path: Option<PathBuf>,
    path_lookup: Option<PathBuf>,
) -> Option<ResolvedOmp> {
    resolve_omp_for_mode(cfg!(debug_assertions), bundled, override_path, path_lookup)
}

/// Candidate locations for the bundled OMP binary relative to `exe_path`.
pub fn bundled_candidates(exe_path: &Path) -> Vec<PathBuf> {
    let binary_name = if cfg!(windows) { "omp.exe" } else { "omp" };
    let mut out = Vec::new();
    if let Some(dir) = exe_path.parent() {
        out.push(dir.join(binary_name));
        out.push(dir.join("omp").join(binary_name));
        if cfg!(target_os = "macos") {
            out.push(
                dir.join("..")
                    .join("Resources")
                    .join("omp")
                    .join(binary_name),
            );
        }
    }
    out
}

/// Locate the bundled OMP binary relative to `current_exe()`.
pub fn find_bundled_omp() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    bundled_candidates(&exe)
        .into_iter()
        .find(|candidate| candidate.is_file())
}

/// Resolve OMP on the current host using the build profile rules.
pub fn locate_omp() -> Option<ResolvedOmp> {
    let override_path = std::env::var_os(OMP_PROGRAM_ENV)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let bundled = find_bundled_omp();
    let path_lookup = if cfg!(debug_assertions) {
        locate_program(Path::new("omp"))
    } else {
        None
    };
    resolve_omp(bundled, override_path, path_lookup)
}

/// Parse an `omp --version` string (e.g. `omp/19.3.0` or `19.4.0`) into `(major, minor, patch)`.
pub fn parse_omp_version(raw: &str) -> Option<(u64, u64, u64)> {
    let token = raw.split_whitespace().next()?;
    let stripped = token
        .strip_prefix("omp/")
        .or_else(|| token.strip_prefix('v'))
        .unwrap_or(token);
    let core = stripped.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    Some((major, minor, patch))
}

/// Parse `raw` as a semver triple (`(major, minor, patch)`) and return whether it meets `MIN_OMP_VERSION`.
pub(crate) fn check_parsed_version(raw: &str) -> Option<bool> {
    parse_omp_version(raw).map(|v| v >= MIN_OMP_VERSION)
}

/// True when `raw` parses as a semver `>= MIN_OMP_VERSION`.
pub fn version_meets_minimum(raw: &str) -> bool {
    check_parsed_version(raw).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_build_uses_only_bundled_and_ignores_override_and_path() {
        let resolved = resolve_omp_for_mode(
            false,
            Some(PathBuf::from("/app/Resources/omp/omp")),
            Some(PathBuf::from("/override/omp")),
            Some(PathBuf::from("/usr/local/bin/omp")),
        );
        assert_eq!(
            resolved,
            Some(ResolvedOmp {
                program: PathBuf::from("/app/Resources/omp/omp"),
                source: OmpSource::Bundled,
            })
        );

        let missing = resolve_omp_for_mode(
            false,
            None,
            Some(PathBuf::from("/override/omp")),
            Some(PathBuf::from("/usr/local/bin/omp")),
        );
        assert_eq!(missing, None);
    }

    #[test]
    fn debug_build_prefers_override_then_bundled_then_path() {
        let from_override = resolve_omp_for_mode(
            true,
            Some(PathBuf::from("/app/omp")),
            Some(PathBuf::from("/override/omp")),
            Some(PathBuf::from("/usr/local/bin/omp")),
        );
        assert_eq!(
            from_override,
            Some(ResolvedOmp {
                program: PathBuf::from("/override/omp"),
                source: OmpSource::Override,
            })
        );

        let from_bundled = resolve_omp_for_mode(
            true,
            Some(PathBuf::from("/app/omp")),
            None,
            Some(PathBuf::from("/usr/local/bin/omp")),
        );
        assert_eq!(
            from_bundled,
            Some(ResolvedOmp {
                program: PathBuf::from("/app/omp"),
                source: OmpSource::Bundled,
            })
        );

        let from_path =
            resolve_omp_for_mode(true, None, None, Some(PathBuf::from("/usr/local/bin/omp")));
        assert_eq!(
            from_path,
            Some(ResolvedOmp {
                program: PathBuf::from("/usr/local/bin/omp"),
                source: OmpSource::Path,
            })
        );
    }

    #[test]
    fn version_gate_checks_minimum() {
        assert_eq!(parse_omp_version("omp/19.3.0\n"), Some((19, 3, 0)));
        assert_eq!(parse_omp_version("omp/19.4.0-rc.1"), Some((19, 4, 0)));
        assert!(version_meets_minimum("omp/19.3.0"));
        assert!(version_meets_minimum("omp/19.4.0"));
        assert!(!version_meets_minimum("omp/19.2.9"));
        assert!(!version_meets_minimum("not-a-version"));
    }
}
