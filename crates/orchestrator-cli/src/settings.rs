//! `settings get` and `settings set` for the cloud overflow settings (DPES-1296). The CLI reads and writes the
//! settings row directly, and the daemon reads the same row on each pass.

use std::path::Path;

use orchestrator_core::contract::CloudOverflowConsent;
use orchestrator_store::SettingsPatch;

use crate::workflow;

/// The shortest hold the store accepts for `cloud_overflow.after_seconds` (migration 0148).
const MIN_AFTER_SECONDS: u32 = 30;

/// One setting `settings set` may change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingChange {
    CloudOverflowEnabled(bool),
    CloudOverflowAfterSeconds(u32),
}

/// Reads one `settings set` key and value into a change, or says why the value is refused.
pub fn parse_change(key: &str, value: &str) -> Result<SettingChange, String> {
    match key {
        "cloud_overflow.enabled" => match value {
            "true" => Ok(SettingChange::CloudOverflowEnabled(true)),
            "false" => Ok(SettingChange::CloudOverflowEnabled(false)),
            _ => Err(format!(
                "cloud_overflow.enabled takes true or false, not `{value}`"
            )),
        },
        "cloud_overflow.after_seconds" => {
            parse_after_seconds(value).map(SettingChange::CloudOverflowAfterSeconds)
        }
        _ => Err(format!(
            "unknown setting `{key}`: use cloud_overflow.enabled or cloud_overflow.after_seconds"
        )),
    }
}

fn parse_after_seconds(value: &str) -> Result<u32, String> {
    if !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(after_seconds_refused(value));
    }
    match value.parse::<u32>() {
        Ok(seconds) if seconds >= MIN_AFTER_SECONDS => Ok(seconds),
        _ => Err(after_seconds_refused(value)),
    }
}

fn after_seconds_refused(value: &str) -> String {
    format!("cloud_overflow.after_seconds takes whole seconds, 30 or more, not `{value}`")
}

/// The store patch that changes only the named setting.
fn patch_for(change: SettingChange) -> SettingsPatch {
    match change {
        SettingChange::CloudOverflowEnabled(enabled) => SettingsPatch {
            cloud_overflow_enabled: Some(enabled),
            ..SettingsPatch::default()
        },
        SettingChange::CloudOverflowAfterSeconds(seconds) => SettingsPatch {
            cloud_overflow_after_seconds: Some(seconds),
            ..SettingsPatch::default()
        },
    }
}

/// Prints the cloud overflow settings and the standing consent the cloud runs with. Writes nothing.
pub fn show_settings(data_dir: &Path) -> Result<(), String> {
    let store = workflow::open_store(data_dir)?;
    let settings = store
        .orchestrator_settings()
        .map_err(|error| format!("cannot read settings in {}: {error}", data_dir.display()))?;
    let consent = CloudOverflowConsent::standing();
    println!(
        "cloud_overflow.enabled: {}",
        settings.cloud_overflow_enabled
    );
    println!(
        "cloud_overflow.after_seconds: {}",
        settings.cloud_overflow_after_seconds
    );
    println!("cloud_overflow.agent: {}", consent.agent);
    println!("cloud_overflow.model: {}", consent.model);
    println!("cloud_overflow.thinking: {}", consent.thinking);
    Ok(())
}

/// Changes one cloud overflow setting. The value is checked before anything is written, and the stored value
/// is printed after the write.
pub fn set_setting(data_dir: &Path, key: &str, value: &str) -> Result<(), String> {
    let change = parse_change(key, value)?;
    let store = workflow::open_store(data_dir)?;
    let stored = store
        .update_orchestrator_settings(&patch_for(change))
        .map_err(|error| format!("cannot write {key}: {error}"))?;
    match change {
        SettingChange::CloudOverflowEnabled(_) => {
            println!("cloud_overflow.enabled: {}", stored.cloud_overflow_enabled);
        }
        SettingChange::CloudOverflowAfterSeconds(_) => {
            println!(
                "cloud_overflow.after_seconds: {}",
                stored.cloud_overflow_after_seconds
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enabled_accepts_only_true_or_false() {
        let enabled = |value: &str| parse_change("cloud_overflow.enabled", value);
        assert_eq!(
            enabled("true"),
            Ok(SettingChange::CloudOverflowEnabled(true))
        );
        assert_eq!(
            enabled("false"),
            Ok(SettingChange::CloudOverflowEnabled(false))
        );
        for refused in ["True", "1", "yes", ""] {
            assert!(enabled(refused).is_err(), "{refused:?} should be refused");
        }
    }

    #[test]
    fn after_seconds_refuses_29_and_accepts_30() {
        let seconds = |value: &str| parse_change("cloud_overflow.after_seconds", value);
        assert!(seconds("29").is_err());
        assert_eq!(
            seconds("30"),
            Ok(SettingChange::CloudOverflowAfterSeconds(30))
        );
        assert_eq!(
            seconds("120"),
            Ok(SettingChange::CloudOverflowAfterSeconds(120))
        );
    }

    #[test]
    fn after_seconds_refuses_values_that_are_not_whole_numbers() {
        let seconds = |value: &str| parse_change("cloud_overflow.after_seconds", value);
        for refused in ["30.5", "abc", "-30", "+30", "", "99999999999999"] {
            assert!(seconds(refused).is_err(), "{refused:?} should be refused");
        }
    }

    #[test]
    fn unknown_and_read_only_keys_are_refused() {
        for key in [
            "cloud_overflow.agent",
            "cloud_overflow.model",
            "cloud_overflow.thinking",
            "cloud_overflow",
        ] {
            assert!(parse_change(key, "x").is_err(), "{key} should be refused");
        }
    }

    #[test]
    fn patch_names_only_the_changed_setting() {
        assert_eq!(
            patch_for(SettingChange::CloudOverflowAfterSeconds(45)),
            SettingsPatch {
                cloud_overflow_after_seconds: Some(45),
                ..SettingsPatch::default()
            }
        );
        assert_eq!(
            patch_for(SettingChange::CloudOverflowEnabled(false)),
            SettingsPatch {
                cloud_overflow_enabled: Some(false),
                ..SettingsPatch::default()
            }
        );
    }
}
