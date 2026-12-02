//! Command-line interface. The subcommands and flags follow DESIGN.md section 8, plus the four extra flags
//! `--daemon-bin`, `--out`, `--budget-usd` and `--baseline-bin`. Run it from the repository root, where `evals/` lives.

use crate::manifest::Tier;
use crate::model::{Result, RunRequest};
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
    /// Runs one tier's tasks against the daemon and writes a run record under --out.
    Run(RunArgs),
    /// Checks every task manifest and runs its controls on the daemon.
    Validate(ValidateArgs),
    /// Grades a saved run again from its committed evidence, into regrades/.
    Regrade {
        /// A run record directory, such as evals/runs/<run-id>.
        run_dir: PathBuf,
    },
    /// Writes report.md and the static viewer for a run.
    Report {
        /// A run record directory.
        run_dir: PathBuf,
        /// A baseline run record to compare against.
        #[arg(long)]
        compare: Option<PathBuf>,
    },
}

#[derive(Debug, Args)]
pub struct RunArgs {
    /// `workflow` runs the scripted agent. `live` runs the real agent through the allowlist proxy.
    #[arg(long, value_enum)]
    pub tier: TierArg,
    /// Runs only this task id.
    #[arg(long)]
    pub task: Option<String>,
    /// Trials per task.
    #[arg(long, default_value_t = 3)]
    pub trials: u32,
    /// Model id, for tasks that do not pin one.
    #[arg(long)]
    pub model: Option<String>,
    /// The daemon binary under test.
    #[arg(long)]
    pub daemon_bin: PathBuf,
    /// The directory that receives the run record.
    #[arg(long, default_value = "evals/runs")]
    pub out: PathBuf,
    /// Best-effort budget for the run, in estimated dollars.
    #[arg(long, default_value_t = 30.0)]
    pub budget_usd: f64,
    /// A baseline daemon binary. Its trials run interleaved with the candidate's, on the same budget.
    #[arg(long)]
    pub baseline_bin: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct ValidateArgs {
    /// The daemon binary that the controls run against.
    #[arg(long)]
    pub daemon_bin: PathBuf,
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

impl From<RunArgs> for RunRequest {
    fn from(args: RunArgs) -> Self {
        Self {
            tier: args.tier.into(),
            task: args.task,
            trials: args.trials,
            model: args.model,
            daemon_bin: args.daemon_bin,
            out: args.out,
            budget_usd: args.budget_usd,
            baseline_bin: args.baseline_bin,
            evals_dir: PathBuf::from(EVALS_DIR),
        }
    }
}

/// Runs one parsed command line.
pub fn dispatch(cli: Cli) -> Result<()> {
    match cli.command {
        Command::Run(args) => crate::driver::run_schedule(&RunRequest::from(args)),
        Command::Validate(args) => crate::validate::run(Path::new(EVALS_DIR), &args.daemon_bin),
        Command::Regrade { run_dir } => crate::regrade::run(&run_dir),
        Command::Report { run_dir, compare } => crate::report::write(&run_dir, compare.as_deref()),
    }
}
