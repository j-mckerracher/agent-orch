//! Command grammar and dispatch for the standalone CLI. Boundary arguments
//! are parsed here; workflow invariants stay in `workflow`. Updated: 2026-11-07T22:31:40-07:00.

use std::path::PathBuf;

use clap::{Parser, Subcommand};
use orchestrator_core::assignment_profile::AssignmentProfile;

use crate::placement_view::Placement;
use crate::settings;
use crate::workflow;

#[path = "cli_cloud_work.rs"]
mod cloud_work;

#[derive(Debug, Parser)]
#[command(
    name = "agent-orch",
    version,
    about = "Run and inspect isolated agent tasks"
)]
pub struct Cli {
    /// Store and task-worktree root. Defaults to the user's local data directory.
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Run one Codex task in an isolated Git worktree.
    Run {
        /// Git repository to work in.
        #[arg(long)]
        repo: PathBuf,
        /// Stable task identifier. A UUID is generated when omitted.
        #[arg(long)]
        task_id: Option<String>,
        /// Explicit work request passed to Codex.
        #[arg(long)]
        objective: String,
        /// Commit or branch from which to create the candidate worktree.
        #[arg(long, default_value = "main")]
        base_ref: String,
        /// Codex executable path or name resolved through PATH.
        #[arg(long, default_value = "codex")]
        agent_program: PathBuf,
        /// Verification profile: docs-only, small, standard, or high-risk.
        #[arg(long, value_parser = parse_profile, default_value = "standard")]
        profile: AssignmentProfile,
    },
    /// List stored task IDs, states, and placement (local or cloud).
    Tasks {
        /// Show only the tasks placed on this side: `local` or `cloud`.
        #[arg(long)]
        placement: Option<Placement>,
    },
    /// Show one task's attempts, sessions, worktree, and result.
    Inspect {
        /// Task identifier.
        task_id: String,
    },
    /// Find the task a trailer value names: a task id, or the `Correlation-Id` a candidate commit carries.
    Lookup {
        /// A task id, or a `Correlation-Id` trailer value.
        value: String,
    },
    /// Show one task's metadata-only timeline in journal sequence order.
    Timeline {
        /// Task identifier.
        task_id: String,
        /// Print the entries as a JSON array instead of a Markdown table.
        #[arg(long)]
        json: bool,
    },
    /// Count merged, closed-unmerged and reverted pull requests by UTC day and week.
    PrOutcomes {
        /// Count only this project's pull requests.
        #[arg(long)]
        project: Option<String>,
        /// Print the counts as JSON instead of a Markdown table.
        #[arg(long)]
        json: bool,
    },
    /// Print this home's daily activity rollups, one row per UTC day with journal activity.
    /// The rows are keyed by the signed-in GitHub login for the gh-aw join (DPES-745).
    DailyRollups {
        /// Print the rollups as a JSON array instead of a Markdown table.
        #[arg(long)]
        json: bool,
    },
    /// Request owner-routed cancellation of a running task's agent.
    Cancel {
        /// Task identifier.
        task_id: String,
    },
    /// Manually release one unresolved owner after confirming its process tree exited.
    RecoverOwner {
        /// Task identifier.
        task_id: String,
        /// Exact attempt identifier shown by `inspect`.
        #[arg(long)]
        attempt_id: String,
        /// Exact session identifier shown by `inspect`.
        #[arg(long)]
        session_id: String,
        /// Exact owner generation shown by `inspect`.
        #[arg(long)]
        generation: String,
        /// Confirm that both the run owner and its managed process tree have exited.
        #[arg(long)]
        confirm_processes_exited: bool,
        /// Reason for the operator's process-exit confirmation.
        #[arg(long)]
        reason: String,
    },
    /// Show candidate changes relative to the task's base commit.
    Diff {
        /// Task identifier.
        task_id: String,
    },
    /// Remove a clean worktree only after its commit is reachable from base.
    Cleanup {
        /// Task identifier.
        task_id: String,
    },
    /// Submit and inspect owner-only cloud reports and files without a repository.
    CloudWork {
        #[command(subcommand)]
        command: cloud_work::Command,
    },
    /// Show or change the cloud overflow settings.
    Settings {
        #[command(subcommand)]
        command: SettingsCommand,
    },
    /// Clear the SIEM export armed flag so audit rotation may drop journal rows again.
    SiemDisarm,
}

#[derive(Debug, Subcommand)]
enum SettingsCommand {
    /// Print the cloud overflow settings and the standing consent the cloud runs with.
    Get,
    /// Change one cloud overflow setting, by key.
    Set {
        /// Setting key, such as `cloud_overflow.enabled`.
        key: String,
        /// New value.
        value: String,
    },
}

fn parse_profile(value: &str) -> Result<AssignmentProfile, String> {
    serde_json::from_value(serde_json::Value::String(value.to_owned())).map_err(|_| {
        format!("unknown profile `{value}`: use docs-only, small, standard, or high-risk")
    })
}

pub async fn execute(cli: Cli) -> Result<i32, String> {
    let data_dir = workflow::data_dir(cli.data_dir)?;
    let _reset_access = match &cli.command {
        // Run must reject a data directory inside the primary checkout before creating the lock file.
        Commands::Run { .. } => None,
        _ => Some(workflow::acquire_factory_reset_access(&data_dir)?),
    };
    match cli.command {
        Commands::Run {
            repo,
            task_id,
            objective,
            base_ref,
            agent_program,
            profile,
        } => {
            workflow::run_task(
                &data_dir,
                &repo,
                task_id.as_deref(),
                &objective,
                &base_ref,
                &agent_program,
                profile,
            )
            .await
        }
        Commands::Tasks { placement } => {
            workflow::list_tasks(&data_dir, placement)?;
            Ok(0)
        }
        Commands::Inspect { task_id } => {
            workflow::inspect_task(&data_dir, &task_id)?;
            Ok(0)
        }
        Commands::Lookup { value } => {
            workflow::lookup_task(&data_dir, &value)?;
            Ok(0)
        }
        Commands::Timeline { task_id, json } => {
            workflow::show_timeline(&data_dir, &task_id, json)?;
            Ok(0)
        }
        Commands::PrOutcomes { project, json } => {
            workflow::show_pr_outcomes(&data_dir, project.as_deref(), json)?;
            Ok(0)
        }
        Commands::DailyRollups { json } => {
            workflow::show_daily_rollups(&data_dir, json)?;
            Ok(0)
        }
        Commands::Cancel { task_id } => {
            workflow::cancel_task(&data_dir, &task_id)?;
            Ok(0)
        }
        Commands::RecoverOwner {
            task_id,
            attempt_id,
            session_id,
            generation,
            confirm_processes_exited,
            reason,
        } => {
            workflow::recover_cancellation_owner(
                &data_dir,
                &task_id,
                &attempt_id,
                &session_id,
                &generation,
                confirm_processes_exited,
                &reason,
            )?;
            Ok(0)
        }
        Commands::Diff { task_id } => {
            workflow::show_diff(&data_dir, &task_id)?;
            Ok(0)
        }
        Commands::Cleanup { task_id } => {
            workflow::cleanup_task(&data_dir, &task_id)?;
            Ok(0)
        }
        Commands::SiemDisarm => {
            workflow::siem_disarm(&data_dir)?;
            Ok(0)
        }
        Commands::CloudWork { command } => cloud_work::execute(&data_dir, command),
        Commands::Settings { command } => {
            match command {
                SettingsCommand::Get => settings::show_settings(&data_dir)?,
                SettingsCommand::Set { key, value } => {
                    settings::set_setting(&data_dir, &key, &value)?
                }
            }
            Ok(0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_every_command_and_global_data_directory() {
        let common = ["agent-orch", "--data-dir", "/tmp/agent-orch-data"];
        let commands = [
            vec!["tasks"],
            vec!["inspect", "task-1"],
            vec!["lookup", "task-1"],
            vec!["timeline", "task-1", "--json"],
            vec!["pr-outcomes"],
            vec!["pr-outcomes", "--project", "project-1", "--json"],
            vec!["cancel", "task-1"],
            vec![
                "recover-owner",
                "task-1",
                "--attempt-id",
                "attempt-1",
                "--session-id",
                "session-1",
                "--generation",
                "0123456789abcdef0123456789abcdef",
                "--confirm-processes-exited",
                "--reason",
                "verified process tree exited",
            ],
            vec!["diff", "task-1"],
            vec!["cleanup", "task-1"],
            vec!["siem-disarm"],
        ];
        for command in commands {
            let args = common.into_iter().chain(command).collect::<Vec<_>>();
            assert!(Cli::try_parse_from(args).is_ok());
        }
        assert!(Cli::try_parse_from([
            "agent-orch",
            "run",
            "--repo",
            "/tmp/repo",
            "--task-id",
            "task-1",
            "--objective",
            "edit file",
        ])
        .is_ok());
    }

    #[test]
    fn cloud_work_cli_names_an_explicit_draft_and_reviewed_preview() {
        let base = [
            "agent-orch",
            "cloud-work",
            "submit",
            "--draft",
            "draft.json",
        ];
        assert!(Cli::try_parse_from(base).is_err());
        assert!(Cli::try_parse_from(base.into_iter().chain([
            "--preview",
            "preview.json",
            "--attest",
        ]))
        .is_ok());
        assert!(Cli::try_parse_from([
            "agent-orch",
            "cloud-work",
            "save",
            "--receipt",
            "receipt.json",
            "--package-sha256",
            "digest",
            "--name",
            "result.csv",
            "--directory",
            "/tmp/results",
        ])
        .is_ok());
    }

    #[test]
    fn rejects_run_without_repository_or_objective() {
        assert!(Cli::try_parse_from(["agent-orch", "run"]).is_err());
        assert!(Cli::try_parse_from(["agent-orch", "run", "--repo", "/tmp/repo",]).is_err());
    }

    #[test]
    fn run_profile_defaults_to_standard_and_accepts_wire_names() {
        let run_profile = |extra: &[&str]| {
            let args = [
                "agent-orch",
                "run",
                "--repo",
                "/tmp/repo",
                "--objective",
                "edit file",
            ]
            .into_iter()
            .chain(extra.iter().copied())
            .collect::<Vec<_>>();
            match Cli::try_parse_from(args).expect("run parses").command {
                Commands::Run { profile, .. } => profile,
                _ => panic!("expected the run command"),
            }
        };
        assert_eq!(run_profile(&[]), AssignmentProfile::Standard);
        assert_eq!(
            run_profile(&["--profile", "docs-only"]),
            AssignmentProfile::DocsOnly
        );
        assert_eq!(
            run_profile(&["--profile", "high-risk"]),
            AssignmentProfile::HighRisk
        );
        assert!(Cli::try_parse_from([
            "agent-orch",
            "run",
            "--repo",
            "/tmp/repo",
            "--objective",
            "edit file",
            "--profile",
            "docs",
        ])
        .is_err());
    }

    #[test]
    fn tasks_placement_filter_accepts_local_and_cloud_only() {
        assert!(Cli::try_parse_from(["agent-orch", "tasks", "--placement", "cloud"]).is_ok());
        assert!(Cli::try_parse_from(["agent-orch", "tasks", "--placement", "local"]).is_ok());
        assert!(Cli::try_parse_from(["agent-orch", "tasks", "--placement", "remote"]).is_err());
    }

    #[test]
    fn settings_get_and_set_parse_a_key_and_value() {
        assert!(Cli::try_parse_from(["agent-orch", "settings", "get"]).is_ok());
        assert!(Cli::try_parse_from([
            "agent-orch",
            "settings",
            "set",
            "cloud_overflow.enabled",
            "false",
        ])
        .is_ok());
        assert!(
            Cli::try_parse_from(["agent-orch", "settings", "set", "cloud_overflow.enabled",])
                .is_err()
        );
    }
}
