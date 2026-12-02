//! `mcao-evals`: the eval harness command line. The subcommands are in `orchestrator_evals::cli`.

use clap::Parser;
use orchestrator_evals::cli::{dispatch, Cli};
use std::process::ExitCode;

fn main() -> ExitCode {
    match dispatch(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("mcao-evals: {error}");
            ExitCode::FAILURE
        }
    }
}
