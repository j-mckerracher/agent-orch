use super::*;

const HOME: &str = "/home/me/fm";
const UNC: &str = r"\\wsl.localhost\Ubuntu-24.04\home\me\fm";

#[test]
fn builds_exact_wslpath_argv() {
    let cmd = wslpath_command(
        Path::new(r"C:\Windows\System32\wsl.exe"),
        "Ubuntu-24.04",
        "/home/me/fm/state",
    );
    assert_eq!(
        cmd.as_std().get_program(),
        OsStr::new(r"C:\Windows\System32\wsl.exe")
    );
    let args: Vec<String> = cmd
        .as_std()
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        args,
        [
            "--distribution",
            "Ubuntu-24.04",
            "--",
            "wslpath",
            "-w",
            "/home/me/fm/state"
        ]
    );
}

#[test]
fn refuses_paths_outside_pinned_home_and_traversal() {
    for outside in [
        "/etc/passwd",
        "/home/me/fm/../secret",
        "/home/me/fm/..",
        "/home/me/fmx",
        "/",
        "home/me/fm",
        "",
        "/home/me/fm/a\0b",
        "/home/me/fm/a\nb",
    ] {
        assert_eq!(
            validate_wsl_subpath(HOME, outside),
            Err(OpenPathError::OutsideHome),
            "{outside:?}"
        );
    }
    assert_eq!(validate_wsl_subpath(HOME, HOME), Ok(HOME.to_owned()));
    assert_eq!(
        validate_wsl_subpath(HOME, "/home/me/fm/state/"),
        Ok("/home/me/fm/state".to_owned())
    );
    assert_eq!(
        validate_wsl_subpath("home/me/fm", HOME),
        Err(OpenPathError::InvalidHome)
    );
}

#[test]
fn spawns_explorer_with_single_unc_arg() {
    let cmd = explorer_command(OsStr::new(r"C:\Windows"), UNC);
    assert!(cmd
        .get_program()
        .to_string_lossy()
        .ends_with("explorer.exe"));
    assert_eq!(cmd.get_args().collect::<Vec<_>>(), [OsStr::new(UNC)]);
}

#[test]
fn missing_pin_refuses_without_default_fallback() {
    let dir = tempfile::tempdir().expect("temp dir");
    assert_eq!(
        load_pin(&dir.path().join(PIN_FILE_NAME)).err(),
        Some(OpenPathError::DistroNotPinned)
    );
}

#[test]
fn pin_file_rejects_unknown_fields_and_option_like_distros() {
    let dir = tempfile::tempdir().expect("temp dir");
    let pin = dir.path().join(PIN_FILE_NAME);
    let load = |json: &str| {
        std::fs::write(&pin, json).expect("write pin");
        load_pin(&pin).err()
    };
    assert_eq!(
        load(r#"{"distro":"Ubuntu-24.04","home":"/home/me/fm"}"#),
        None
    );
    assert_eq!(
        load(r#"{"distro":"-Ubuntu","home":"/home/me/fm"}"#),
        Some(OpenPathError::PinInvalid)
    );
    assert_eq!(
        load(r#"{"distro":"Ubuntu","home":"/home/me/fm","extra":1}"#),
        Some(OpenPathError::PinInvalid)
    );
}

#[test]
fn translation_output_must_be_one_wsl_unc_line() {
    assert_eq!(
        parse_wslpath_output(format!("{UNC}\r\n").as_bytes()),
        Ok(UNC.to_owned())
    );
    let two_lines = format!("{UNC}\n{UNC}");
    for bad in ["", r"C:\Users\me", r"\\server\share\fm", two_lines.as_str()] {
        assert_eq!(
            parse_wslpath_output(bad.as_bytes()),
            Err(OpenPathError::TranslationFailed),
            "{bad:?}"
        );
    }
}

#[test]
fn scrubbed_env_keeps_only_windows_basics() {
    let vars = [
        ("SystemRoot", r"C:\Windows"),
        ("MCAO_APPROVER_SECRET", "s"),
        ("GITHUB_TOKEN", "t"),
        ("systemroot", "x"),
    ]
    .map(|(key, value)| (OsString::from(key), OsString::from(value)));
    let kept: Vec<String> = scrubbed_env(vars)
        .map(|(key, _)| key.to_string_lossy().into_owned())
        .collect();
    assert_eq!(kept, ["SystemRoot", "systemroot"]);
}

#[cfg(windows)]
#[test]
fn bounded_run_refuses_oversized_output_and_times_out() {
    let system_root = std::env::var_os("SystemRoot").expect("SystemRoot");
    let system32 = Path::new(&system_root).join("System32");
    let mut flood = Command::new(system32.join("cmd.exe"));
    flood.args([
        "/C",
        "for",
        "/L",
        "%i",
        "in",
        "(1,1,3000)",
        "do",
        "@echo",
        "0123456789",
    ]);
    assert_eq!(
        tauri::async_runtime::block_on(run_bounded(&mut flood, Duration::from_secs(60))),
        Err(OpenPathError::TranslationFailed)
    );
    let mut ping = Command::new(system32.join("PING.EXE"));
    ping.args(["-n", "30", "127.0.0.1"]);
    assert_eq!(
        tauri::async_runtime::block_on(run_bounded(&mut ping, Duration::from_millis(300))),
        Err(OpenPathError::TimedOut)
    );
}
