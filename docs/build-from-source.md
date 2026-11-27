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
| `--no-build` | Open the app built last time. |
| `--keep-data` | Reuse the data from the last run instead of starting empty. |
| `--data-dir DIR` | Use `DIR` instead of `<tmp>/mcao-smoke-data`. |
| `--dry-run` | Print the steps and run nothing. |

The script refuses to run on your real data directory, and it empties a directory only if that directory is missing, empty or was made by the script before. It also refuses to start a second instance on the same directory, and a build when less than 30 GiB of disk is free. Quit the app from its own window when you are done. The instance's log is `daemon.log` in its data directory.

The instance starts with an empty store. A copy of your real store is not offered on purpose: the app would start with your real settings (monitoring and autonomous actions on) and could act on the tasks in it.

## Package the installers

```sh
npm --prefix apps/desktop run package:mac   # macOS .app
npm --prefix apps/desktop run package:win   # Windows NSIS installer
```

The script builds the release daemon first. Release publishing is described in [Release process](RELEASE.md).
