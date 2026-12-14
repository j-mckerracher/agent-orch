# Build from source

Build MCAO yourself to run the desktop app in development or to get the [command-line client](cli.md).

## Requirements

- Rust 1.96.0 and Node.js 22.20.0. These are the versions CI pins.
- Windows only: the Visual Studio C++ build tools and the WebView2 runtime.
- Agent CLIs you want to use, installed and signed in. See [Install](install.md#before-you-install).

## Build the engine

```sh
cargo build --workspace
```

This builds every crate in the root workspace, including the daemon (`target/debug/orchestrator-daemon`) and the CLI.

## Build the desktop frontend

```sh
npm --prefix apps/desktop install
npm --prefix apps/desktop run build
```

## Build the desktop host

The Tauri host is a standalone Cargo package with its own lockfile, so it builds separately from the engine.

```sh
cargo build --manifest-path apps/desktop/src-tauri/Cargo.toml
```

## Run the desktop app in development

```sh
AGENT_ORCH_DAEMON_BIN="$PWD/target/debug/orchestrator-daemon" \
AGENT_ORCH_DATA_DIR="$HOME/agent-orch-dev" \
npm --prefix apps/desktop run tauri dev
```

A debug build launches the daemon named by `AGENT_ORCH_DAEMON_BIN`. `AGENT_ORCH_DATA_DIR` keeps development runs away from your real data. Release builds ignore `AGENT_ORCH_DAEMON_BIN`.

### On Windows

Use `npm.cmd` in place of `npm`. Set the variables in PowerShell:

```powershell
$env:AGENT_ORCH_DAEMON_BIN = "C:\path\to\orchestrator-daemon.exe"
$env:AGENT_ORCH_DATA_DIR = "C:\path\to\agent-orch-dev"
```

## Use the CLI against the development data

```sh
cargo run -p orchestrator-cli -- --data-dir "$HOME/agent-orch-dev" tasks
```

## Smoke test a build

On macOS, one command builds the app and opens it on a throwaway data directory, so a smoke test never touches your real data:

```sh
CARGO_TARGET_DIR="$HOME/cargo-target/motif-mcao" node scripts/smoke/local-instance.mjs
```

| Option | Effect |
| --- | --- |
| `--no-build` | Open the smoke build made last time. |
| `--keep-data` | Reuse the data from the last run instead of starting empty. |
| `--data-dir DIR` | Use `DIR` instead of `<tmp>/mcao-smoke-data`. |
| `--dry-run` | Print the steps and run nothing. |

The build carries its own application identifier, `com.agent-orch.desktop.smoke`. The app keeps its notification history and window state in a folder named after that identifier, outside the data directory, so a smoke build never reads or rewrites the installed app's. It also starts while the installed app is open. `--no-build` refuses an app that does not carry the smoke identifier. A smoke build replaces the app at `release/bundle/macos/MCAO.app` in the target directory, and the next `package:mac` build replaces it again.

The script compares directories by what they are on disk, not by how they are spelled, so a symlink or a differently cased path does not get past it. It refuses to run on your real data directory (the default location, or `AGENT_ORCH_DATA_DIR`), on a directory that holds it, and on one inside it. It empties a directory only if that directory is missing, empty or was made by the script before, and it checks that again just before deleting, because a build can take minutes. It refuses to start a second instance on the same directory, and refuses a build when less than 30 GiB is free on the disk the build writes to. Quit the app from its own window when you are done. The instance's log is `daemon.log` in its data directory.

The instance starts with an empty store. A copy of your real store is not offered on purpose: the app would start with your real settings (monitoring and autonomous actions on) and could act on the tasks in it.

### Smoke test a commit on GitHub

To test what is on GitHub instead of your checkout, run:

```sh
scripts/smoke/github-instance.sh [ref] [options]
```

It downloads the commit with `gh`, so you need `gh` signed in with read access to the repository. The ref is a branch, tag, or commit, and defaults to the default branch. When you leave it out, the options can come first, as in `scripts/smoke/github-instance.sh --dry-run`. The options are the ones in the table above. The script prints the commit it builds, then runs that commit's own `local-instance.mjs`, so the build and the launcher always match. The downloaded source is deleted when the script ends. It builds into `CARGO_TARGET_DIR`, or `$HOME/cargo-target/motif-mcao` when that is not set. Set `MCAO_REPO` to build from a fork. To have a computer-use agent run the basic smoke tests on the build, paste the prompt in [Smoke test runner prompt](manual-tests/SMOKE.md).

## Package the installers

```sh
npm --prefix apps/desktop run package:mac   # macOS .app
npm --prefix apps/desktop run package:win   # Windows NSIS installer
```

The script builds the release daemon first. Release publishing is described in [Release process](RELEASE.md).
