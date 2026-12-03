//! Command-line interface. Run it from the repository root, where `evals/` lives. The workflow tier runs the scripted agent. The
//! live tier runs the real Claude Code agent through the allowlist proxy, under the budget that `suite.toml` declares.

use crate::manifest::Tier;
use crate::model::Result;
#[cfg(target_os = "macos")]
use crate::model::{LiveChoice, RunRequest};
use clap::{Args, Parser, Subcommand, ValueEnum};
use std::path::{Path, PathBuf};

/// The `evals/` directory, relative to the repository root.
const EVALS_DIR: &str = "evals";

#[derive(Debug, Parser)]
#[command(
    name = "mcao-evals",
    about = "Eval harness for the MCAO coding workflow"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Runs a tier's scenarios and tasks and writes a run record under --out.
    Run(RunArgs),
    /// Checks every task manifest and runs its controls on the daemon. With --judge, also calibrates the judge.
    Validate(ValidateArgs),
    /// Grades a saved run again from its committed evidence, into regrades/.
    Regrade {
        /// A run record directory, such as evals/runs/<run-id>.
        run_dir: PathBuf,
    },
    /// Writes report.md, summary.json and the static viewer for a run, and refreshes its manifest.
    Report {
        /// A run record directory.
        run_dir: PathBuf,
        /// The name of a baseline that `evals/baselines.toml` pins, such as `workflow-clean`.
        #[arg(long)]
        compare: Option<String>,
    },
    /// Packs a run record's `trials/` and `inputs/` into `evidence.tar.gz`, then rewrites its report and manifest.
    Pack {
        /// A run record directory, such as evals/runs/<run-id>.
        run_dir: PathBuf,
    },
}

#[derive(Debug, Args)]
pub struct RunArgs {
    /// The tier to run. `workflow` runs the scripted agent. `live` runs the real Claude Code agent, and it spends money.
    #[arg(long, value_enum)]
    pub tier: TierArg,
    /// Runs only this scenario or task id. Repeat the flag to name several. Omitted runs them all.
    #[arg(long = "task")]
    pub task: Vec<String>,
    /// Trials per task. Workflow scenarios run once.
    #[arg(long, default_value_t = 3)]
    pub trials: u32,
    /// The live tier's Claude model, in place of the pin in suite.toml. Rejected for the workflow tier.
    #[arg(long)]
    pub model: Option<String>,
    /// The live tier's budget in USD, an estimate, in place of suite.toml. Rejected for the workflow tier.
    #[arg(long)]
    pub budget_usd: Option<f64>,
    /// The daemon binary under test. Defaults to `debug/orchestrator-daemon` under `CARGO_TARGET_DIR`, or under `target`.
    #[arg(long)]
    pub daemon_bin: Option<PathBuf>,
    /// The checkout that the daemon binary was built from. The run records its commit and whether it had local changes.
    /// Defaults to the harness checkout.
    #[arg(long)]
    pub daemon_repo: Option<PathBuf>,
    /// The directory that receives the run record.
    #[arg(long, default_value = "evals/runs")]
    pub out: PathBuf,
}

#[derive(Debug, Args)]
pub struct ValidateArgs {
    /// The daemon binary that the controls run against.
    #[arg(long)]
    pub daemon_bin: PathBuf,
    /// Also calibrates the judge on its labelled set. Each item is one model call, so this spends money.
    #[arg(long)]
    pub judge: bool,
}

/// The tier names on the command line.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum TierArg {
    Workflow,
    Live,
}

impl From<TierArg> for Tier {
    fn from(arg: TierArg) -> Self {
        match arg {
            TierArg::Workflow => Self::Workflow,
            TierArg::Live => Self::Live,
        }
    }
}

/// Runs one parsed command line.
pub fn dispatch(cli: Cli) -> Result<()> {
    match cli.command {
        Command::Run(args) => run(args),
        Command::Validate(args) => {
            crate::validate::run(Path::new(EVALS_DIR), &args.daemon_bin)?;
            if args.judge {
                crate::judge::calibrate(Path::new(EVALS_DIR))?;
            }
            Ok(())
        }
        Command::Regrade { run_dir } => crate::regrade::run(&run_dir),
        Command::Report { run_dir, compare } => {
            crate::report::write(Path::new(EVALS_DIR), &run_dir, compare.as_deref())
        }
        Command::Pack { run_dir } => {
            crate::archive::pack(&run_dir)?;
            crate::report::write(Path::new(EVALS_DIR), &run_dir, None)
        }
    }
}

#[cfg(target_os = "macos")]
fn run(args: RunArgs) -> Result<()> {
    let tier: Tier = args.tier.into();
    if tier == Tier::Workflow && (args.model.is_some() || args.budget_usd.is_some()) {
        return Err(crate::model::Error::Message(
            "--model and --budget-usd apply to the live tier only".into(),
        ));
    }
    let daemon_bin = args.daemon_bin.unwrap_or_else(|| {
        std::env::var_os("CARGO_TARGET_DIR")
            .map_or_else(|| PathBuf::from("target"), PathBuf::from)
            .join("debug/orchestrator-daemon")
    });
    let request = RunRequest {
        tier,
        task: args.task,
        trials: args.trials,
        daemon_bin,
        out: args.out,
        evals_dir: PathBuf::from(EVALS_DIR),
        daemon_repo: args.daemon_repo,
        live: LiveChoice {
            model: args.model,
            budget_usd: args.budget_usd,
        },
    };
    crate::driver::run_schedule(&request)
}

#[cfg(not(target_os = "macos"))]
fn run(_args: RunArgs) -> Result<()> {
    Err(crate::model::Error::Message(
        "both tiers need macOS: they run the daemon under sandbox-exec".into(),
    ))
}
