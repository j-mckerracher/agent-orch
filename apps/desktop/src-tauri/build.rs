fn main() {
    // The UI may call only these app commands; capabilities grant them by name.
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(
        tauri_build::AppManifest::new().commands(&[
            "daemon_open",
            "daemon_send",
            "daemon_close",
            "desktop_update_check",
            "desktop_update_install",
            "desktop_factory_reset",
            "desktop_export_debug_logs",
            "open_external_url",
            "open_wsl_folder",
        ]),
    ))
    .expect("failed to run tauri-build");
}
