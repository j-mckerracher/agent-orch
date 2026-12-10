//! Cloud overflow wording for the CLI (DPES-1296). The desktop renders the same sentences from the
//! same stored reason, so a change to the wording here must go to `apps/desktop/src/ui/cloudOverflowCopy.ts`.

use orchestrator_core::task::TaskState;
use serde_json::Value;

/// Where a task runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Placement {
    Local,
    Cloud,
}

impl Placement {
    /// Cloud when the store lists the task as placed on the cloud, local otherwise.
    pub fn of(placed: bool) -> Self {
        if placed {
            Self::Cloud
        } else {
            Self::Local
        }
    }

    /// The word the task list prints.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Cloud => "cloud",
        }
    }
}

/// Whether a task that runs at `placement` is listed under the `--placement` filter. No filter lists every task.
pub fn listed(filter: Option<Placement>, placement: Placement) -> bool {
    filter.is_none_or(|wanted| wanted == placement)
}

/// The sentence for a task placed on the cloud whose stored reason is missing or malformed.
const NOT_RECORDED: &str = "Placed on the cloud; the reason was not recorded.";

/// The reason line for a task placed on the cloud, built from its stored reason JSON. The prefix follows the
/// task's state. A missing or malformed reason gets the fixed sentence, with no numbers invented.
pub fn reason_line(state: TaskState, reason_json: Option<&str>) -> String {
    let prefix = match state {
        TaskState::Running => "Running in the cloud because",
        TaskState::Queued => "Queued for the cloud because",
        _ => "Placed on the cloud because",
    };
    if reason_json.is_some_and(orchestrator_store::CloudPlacement::cloud_first_reason) {
        return format!("{prefix} the Workspace is set to try cloud first.");
    }
    let Some(reason) = reason_json.and_then(parse_reason) else {
        return NOT_RECORDED.to_owned();
    };
    format!(
        "{prefix} {}. Held {}.",
        reason_body(&reason),
        format_held(reason.held_ms)
    )
}

/// The stored reason fields the wording reads. The source is stored but not shown.
struct Reason {
    code: String,
    observed: f64,
    limit: f64,
    held_ms: u64,
}

fn parse_reason(text: &str) -> Option<Reason> {
    let value: Value = serde_json::from_str(text).ok()?;
    Some(Reason {
        code: value.get("reason_code")?.as_str()?.to_owned(),
        observed: value.get("observed")?.as_f64()?,
        limit: value.get("limit")?.as_f64()?,
        held_ms: value.get("held_ms")?.as_u64()?,
    })
}

/// The body of the sentence for the reason code. Percents and counts round to the nearest whole number.
/// A code this build does not know gets the generic sentence.
fn reason_body(reason: &Reason) -> String {
    let observed = whole(reason.observed);
    let limit = whole(reason.limit);
    match reason.code.as_str() {
        "cpu_over_threshold" => format!("CPU {observed}% is over the {limit}% limit"),
        "memory_over_threshold" => format!("memory {observed}% is over the {limit}% limit"),
        "disk_over_threshold" => format!("disk {observed}% is over the {limit}% limit"),
        "running_agents_at_limit" => {
            format!("running agents are at the limit of {limit} ({observed} running)")
        }
        _ => "this machine is over its limits".to_owned(),
    }
}

fn whole(value: f64) -> i64 {
    value.round() as i64
}

/// The held time in the sentence: "45s" under a minute, then "2m 10s".
fn format_held(held_ms: u64) -> String {
    let seconds = held_ms / 1000;
    if seconds < 60 {
        format!("{seconds}s")
    } else {
        format!("{}m {}s", seconds / 60, seconds % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stored reason in the shape the daemon writes (`api_cloud.rs`).
    fn stored_reason(code: &str, observed: f64, limit: f64, held_ms: u64) -> String {
        let value = serde_json::json!({
            "source": "load",
            "reason_code": code,
            "observed": observed,
            "limit": limit,
            "held_ms": held_ms,
        });
        value.to_string()
    }

    #[test]
    fn cpu_reason_names_the_percent_and_the_limit() {
        let text = stored_reason("cpu_over_threshold", 96.4, 90.0, 130_000);
        assert_eq!(
            reason_line(TaskState::Running, Some(text.as_str())),
            "Running in the cloud because CPU 96% is over the 90% limit. Held 2m 10s."
        );
    }

    #[test]
    fn memory_reason_names_the_percent_and_the_limit() {
        let text = stored_reason("memory_over_threshold", 88.0, 85.0, 45_000);
        assert_eq!(
            reason_line(TaskState::Running, Some(text.as_str())),
            "Running in the cloud because memory 88% is over the 85% limit. Held 45s."
        );
    }

    #[test]
    fn disk_reason_names_the_percent_and_the_limit() {
        let text = stored_reason("disk_over_threshold", 97.0, 95.0, 0);
        assert_eq!(
            reason_line(TaskState::Running, Some(text.as_str())),
            "Running in the cloud because disk 97% is over the 95% limit. Held 0s."
        );
    }

    #[test]
    fn running_agents_reason_names_the_limit_and_the_count() {
        let text = stored_reason("running_agents_at_limit", 4.0, 4.0, 60_000);
        assert_eq!(
            reason_line(TaskState::Running, Some(text.as_str())),
            "Running in the cloud because running agents are at the limit of 4 (4 running). Held 1m 0s."
        );
    }

    #[test]
    fn queued_task_uses_the_queued_prefix() {
        let text = stored_reason("cpu_over_threshold", 96.4, 90.0, 130_000);
        assert_eq!(
            reason_line(TaskState::Queued, Some(text.as_str())),
            "Queued for the cloud because CPU 96% is over the 90% limit. Held 2m 10s."
        );
    }

    #[test]
    fn other_states_use_the_placed_prefix() {
        let text = stored_reason("disk_over_threshold", 97.0, 95.0, 45_000);
        assert_eq!(
            reason_line(TaskState::Succeeded, Some(text.as_str())),
            "Placed on the cloud because disk 97% is over the 95% limit. Held 45s."
        );
    }

    #[test]
    fn percents_round_to_the_nearest_whole_number() {
        let text = stored_reason("cpu_over_threshold", 96.6, 90.0, 0);
        assert_eq!(
            reason_line(TaskState::Running, Some(text.as_str())),
            "Running in the cloud because CPU 97% is over the 90% limit. Held 0s."
        );
    }

    #[test]
    fn unknown_reason_code_degrades_to_the_generic_sentence() {
        let text = stored_reason("gpu_over_threshold", 50.0, 40.0, 45_999);
        assert_eq!(
            reason_line(TaskState::Running, Some(text.as_str())),
            "Running in the cloud because this machine is over its limits. Held 45s."
        );
    }

    #[test]
    fn missing_reason_degrades_to_not_recorded() {
        assert_eq!(
            reason_line(TaskState::Running, None),
            "Placed on the cloud; the reason was not recorded."
        );
    }

    #[test]
    fn unparseable_reason_degrades_to_not_recorded() {
        assert_eq!(
            reason_line(TaskState::Queued, Some("{not json")),
            "Placed on the cloud; the reason was not recorded."
        );
    }

    #[test]
    fn reason_missing_its_held_time_degrades_to_not_recorded() {
        let text = r#"{"reason_code":"cpu_over_threshold","observed":96,"limit":90}"#;
        assert_eq!(
            reason_line(TaskState::Running, Some(text)),
            "Placed on the cloud; the reason was not recorded."
        );
    }

    #[test]
    fn reason_with_a_wrong_type_degrades_to_not_recorded() {
        let text = r#"{"reason_code":"cpu_over_threshold","observed":"96","limit":9,"held_ms":1}"#;
        assert_eq!(
            reason_line(TaskState::Running, Some(text)),
            "Placed on the cloud; the reason was not recorded."
        );
    }

    #[test]
    fn held_time_reads_seconds_below_a_minute_then_minutes_and_seconds() {
        assert_eq!(format_held(0), "0s");
        assert_eq!(format_held(45_999), "45s");
        assert_eq!(format_held(60_000), "1m 0s");
        assert_eq!(format_held(130_000), "2m 10s");
    }

    #[test]
    fn no_filter_lists_local_and_cloud_tasks() {
        assert!(listed(None, Placement::Local));
        assert!(listed(None, Placement::Cloud));
    }

    #[test]
    fn cloud_filter_keeps_only_placed_tasks() {
        assert!(listed(Some(Placement::Cloud), Placement::Cloud));
        assert!(!listed(Some(Placement::Cloud), Placement::Local));
    }

    #[test]
    fn local_filter_keeps_only_unplaced_tasks() {
        assert!(listed(Some(Placement::Local), Placement::Local));
        assert!(!listed(Some(Placement::Local), Placement::Cloud));
    }

    #[test]
    fn placed_flag_maps_to_cloud_and_the_word_the_list_prints() {
        assert_eq!(Placement::of(true), Placement::Cloud);
        assert_eq!(Placement::of(false), Placement::Local);
        assert_eq!(Placement::Cloud.as_str(), "cloud");
        assert_eq!(Placement::Local.as_str(), "local");
    }
}
