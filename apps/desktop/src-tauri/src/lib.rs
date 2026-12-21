//! Tauri host for the agent orchestrator.
//!
//! A thin desktop shell. It must not import `orchestrator-core` or other
//! engine crates for orchestration logic: commands forward the webview's
//! JSON-RPC to the engine daemon over local IPC, and the daemon keeps running
//! agent work whether or not any window exists.
//!
//! Lifecycle: closing a window closes only that window's connections. On
//! macOS the app stays running after its last window closes and reopening
//! (dock click) makes a new window, which reconnects and reauthenticates. On
//! Windows closing the last window quits the app; launching it again reconnects.
//! Closing a window only drops its connections. An explicit quit (see `quit`),
//! including closing the last Windows window, asks when work is running, and
//! Stop, the default answer, stops the daemon and every agent it started.

mod bridge;
mod debug_logs;
mod firstmate_link;
mod launch;
mod notifications;
mod open_path;
mod open_url;
mod quit;
mod reset;
mod updates;
mod window_geometry;

use bridge::{Bridge, HostError, Opened};
use debug_logs::desktop_export_debug_logs;
use notifications::{
    decision_notifications_get, decision_notifications_notice, decision_notifications_session,
    decision_notifications_set, Service,
};
use open_path::open_wsl_folder;
use open_url::open_external_url;
use orchestrator_ipc::Capability;
use reset::desktop_factory_reset;
use serde_json::Value;
use tauri::ipc::Channel;
use tauri::{AppHandle, Manager, RunEvent, State, WebviewWindow, Window, WindowEvent};
use updates::{desktop_update_check, desktop_update_install};

const DESKTOP_IDENTIFIER: &str = "com.agent-orch.desktop";

fn debug_profile(identifier: &str, debug: bool) -> Option<&'static str> {
    (debug && identifier == DESKTOP_IDENTIFIER).then_some("com.agent-orch.desktop.dev")
}

/// Opens an authenticated daemon connection for the calling window. Frames
/// arrive on `on_frame` as `{kind: "message", message}` and one final
/// `{kind: "closed", reason}`.
#[tauri::command]
async fn daemon_open(
    window: WebviewWindow,
    bridge: State<'_, Bridge>,
    requested: Vec<Capability>,
    on_frame: Channel<Value>,
) -> Result<Opened, HostError> {
    let bridge = bridge.inner().clone();
    let label = window.label().to_owned();
    tauri::async_runtime::spawn_blocking(move || {
        bridge.open(&label, &requested, move |payload| {
            on_frame.send(payload).is_ok()
        })
    })
    .await
    .map_err(|_| HostError {
        code: "io",
        message: "the connection task failed".into(),
    })?
}

#[tauri::command]
fn daemon_send(
    window: Window,
    bridge: State<'_, Bridge>,
    connection_id: u64,
    message: Value,
) -> Result<(), HostError> {
    bridge.send(window.label(), connection_id, message)
}

#[tauri::command]
fn daemon_close(window: Window, bridge: State<'_, Bridge>, connection_id: u64) {
    bridge.close(window.label(), connection_id);
}

fn open_main_window(app: &AppHandle) -> tauri::Result<()> {
    if let Some(config) = app.config().app.windows.first() {
        tauri::WebviewWindowBuilder::from_config(app, config)?.build()?;
    }
    Ok(())
}

/// A second launch of the same desktop profile surfaces the running instance.
#[cfg(any(target_os = "macos", target_os = "windows"))]
fn show_main_window(app: &AppHandle) {
    if reset::active(app) {
        return;
    }
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    } else {
        #[cfg(target_os = "macos")]
        let _ = open_main_window(app);
    }
}

fn on_run_event(app: &AppHandle, event: RunEvent) {
    match event {
        RunEvent::ExitRequested { code, api, .. }
            if code != Some(tauri::RESTART_EXIT_CODE) && reset::active(app) =>
        {
            api.prevent_exit();
        }
        // Last window closed: keep the app (and its dock icon) alive.
        #[cfg(target_os = "macos")]
        RunEvent::ExitRequested {
            code: None, api, ..
        } => api.prevent_exit(),
        #[cfg(target_os = "macos")]
        RunEvent::Reopen {
            has_visible_windows: false,
            ..
        } if app.webview_windows().is_empty() && !reset::active(app) => {
            let _ = open_main_window(app);
        }
        RunEvent::Exit => {
            if let Some(service) = app.try_state::<Result<Service, String>>() {
                if let Ok(service) = service.inner() {
                    service.stop();
                }
            }
        }
        _ => {}
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let mut context = tauri::generate_context!();
    if let Some(identifier) = debug_profile(&context.config().identifier, cfg!(debug_assertions)) {
        context.config_mut().identifier = identifier.to_owned();
    }
    let updates_enabled = updates::enabled(context.config());
    // During reset recovery, load only a blank WebView. The application page
    // would otherwise read and could repopulate the preferences being cleared.
    for window in &mut context.config_mut().app.windows {
        window.create = false;
    }
    let mut builder = tauri::Builder::default();
    // A second instance must not write the desktop profile during reset.
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, _, _| {
            show_main_window(app)
        }));
    }
    if updates_enabled {
        builder = builder.plugin(tauri_plugin_updater::Builder::new().build());
    }
    builder
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(
            tauri_plugin_window_state::Builder::default()
                .with_state_flags(
                    tauri_plugin_window_state::StateFlags::SIZE
                        | tauri_plugin_window_state::StateFlags::POSITION
                        | tauri_plugin_window_state::StateFlags::MAXIMIZED,
                )
                .build(),
        )
        .plugin(window_geometry::plugin())
        .manage(Bridge::from_environment())
        .manage(updates::Operation::default())
        .manage(quit::QuitState::default())
        .manage(reset::ResetState::default())
        .on_page_load(reset::on_page_load)
        .setup(|app| {
            #[cfg(target_os = "macos")]
            quit::install_terminate_hook(app.handle());
            match reset::recovery_at_boot(app.handle()) {
                Ok(None) => {}
                Ok(Some(recovery)) => {
                    return Ok(reset::start_recovery(app.handle(), Ok(recovery))?)
                }
                Err(error) => return Ok(reset::start_recovery(app.handle(), Err(error))?),
            }
            let service = notifications::create_tray(app.handle())
                .map_err(|_| "Unable to create the notification tray.".to_owned())
                .and_then(|()| Service::new(app.handle().clone(), launch::data_dir()))
                .and_then(|service| {
                    service.start()?;
                    Ok(service)
                });
            app.manage(service);
            open_main_window(app.handle())?;
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            daemon_open,
            daemon_send,
            daemon_close,
            decision_notifications_get,
            decision_notifications_session,
            decision_notifications_set,
            decision_notifications_notice,
            desktop_update_check,
            desktop_update_install,
            desktop_factory_reset,
            desktop_export_debug_logs,
            open_external_url,
            open_wsl_folder
        ])
        .on_window_event(|window, event| match event {
            WindowEvent::Destroyed => window.state::<Bridge>().close_window(window.label()),
            WindowEvent::CloseRequested { api, .. } if reset::active(window.app_handle()) => {
                api.prevent_close();
            }
            #[cfg(not(target_os = "macos"))]
            WindowEvent::CloseRequested { api, .. } => quit::on_close_requested(window, api),
            _ => {}
        })
        .build(context)
        .expect("error while building tauri application")
        .run(on_run_event);
}

#[cfg(test)]
mod tests {
    use super::{debug_profile, DESKTOP_IDENTIFIER};

    #[test]
    fn debug_builds_do_not_share_the_installed_singleton_or_replace_smoke_profiles() {
        assert_eq!(
            debug_profile(DESKTOP_IDENTIFIER, true),
            Some("com.agent-orch.desktop.dev")
        );
        assert_eq!(debug_profile(DESKTOP_IDENTIFIER, false), None);
        assert_eq!(debug_profile("com.agent-orch.desktop.smoke", true), None);
    }
}
