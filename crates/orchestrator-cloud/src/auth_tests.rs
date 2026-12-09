//! The gcloud identity token and the gcloud program it comes from. No test runs gcloud: the program is
//! located from injected paths, and the spawn is pointed at a file that does not exist.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::auth::{locate_gcloud, parse_identity_token, run_gcloud_identity_token};
use crate::error::Error;

const IDENTITY_TOKEN: &str = "header.payload.signature";

fn touch(dir: &Path, name: &str) -> PathBuf {
    std::fs::create_dir_all(dir).expect("a scratch directory");
    let file = dir.join(name);
    std::fs::write(&file, b"").expect("a file in the scratch directory");
    file
}

#[test]
fn the_identity_token_is_read_without_the_whitespace_gcloud_prints_around_it() {
    for output in [
        format!("{IDENTITY_TOKEN}\n"),
        format!("  {IDENTITY_TOKEN}\r\n"),
        format!("\t{IDENTITY_TOKEN} \n"),
    ] {
        let token = parse_identity_token(output.as_bytes()).expect("the token is read");
        assert_eq!(token, IDENTITY_TOKEN);
    }
}

#[test]
fn output_that_is_not_a_compact_jws_is_refused_as_credentials() {
    for output in [
        "",
        " \n",
        "no-dots-here",
        "two.parts",
        "a.b.c.d",
        "a..c",
        "a.b.c!",
    ] {
        let error = parse_identity_token(output.as_bytes())
            .err()
            .expect("the output is refused");
        assert!(
            matches!(error, Error::Credentials(_)),
            "{output:?} gave {error:?}"
        );
    }
}

#[test]
fn output_that_is_not_utf8_is_refused_as_credentials() {
    let error = parse_identity_token(&[0xff, b'.', b'b', b'.', b'c'])
        .err()
        .expect("the output is refused");
    assert!(matches!(error, Error::Credentials(_)), "got {error:?}");
}

#[test]
fn a_refused_output_is_not_echoed_into_its_error() {
    let output = "leaked-output-value";
    let error = parse_identity_token(output.as_bytes())
        .err()
        .expect("the output is refused");
    assert!(!error.to_string().contains(output), "{error}");
}

#[test]
fn a_missing_gcloud_program_is_credentials_that_names_the_sign_in_command() {
    let error = run_gcloud_identity_token(Path::new("/nonexistent/mcao-test/gcloud"))
        .err()
        .expect("the sign-in is refused");
    assert!(matches!(error, Error::Credentials(_)), "got {error:?}");
    assert!(error.to_string().contains("gcloud auth login"), "{error}");
}

#[test]
fn the_gcloud_override_is_used_before_path_or_the_sdk_folders() {
    let root = tempfile::tempdir().expect("a scratch directory");
    let path_dir = root.path().join("path");
    let sdk_dir = root.path().join("sdk");
    touch(&path_dir, "gcloud");
    touch(&sdk_dir, "gcloud");
    let located = locate_gcloud(
        Some(OsString::from("/opt/custom/gcloud")),
        Some(path_dir.as_os_str()),
        &[sdk_dir],
        false,
    );
    assert_eq!(located, PathBuf::from("/opt/custom/gcloud"));
}

#[test]
fn gcloud_on_path_is_used_before_the_sdk_folders() {
    let root = tempfile::tempdir().expect("a scratch directory");
    let path_dir = root.path().join("path");
    let sdk_dir = root.path().join("sdk");
    let on_path = touch(&path_dir, "gcloud");
    touch(&sdk_dir, "gcloud");
    let located = locate_gcloud(None, Some(path_dir.as_os_str()), &[sdk_dir], false);
    assert_eq!(located, on_path);
}

#[test]
fn the_sdk_folders_are_searched_when_path_has_no_gcloud() {
    let root = tempfile::tempdir().expect("a scratch directory");
    let path_dir = root.path().join("path");
    std::fs::create_dir_all(&path_dir).expect("a scratch directory");
    let sdk_dir = root.path().join("sdk");
    let installed = touch(&sdk_dir, "gcloud");
    let located = locate_gcloud(None, Some(path_dir.as_os_str()), &[sdk_dir], false);
    assert_eq!(located, installed);
}

#[test]
fn on_windows_the_program_is_gcloud_cmd_and_a_bare_gcloud_is_never_taken() {
    let root = tempfile::tempdir().expect("a scratch directory");
    let sdk_dir = root.path().join("sdk");
    touch(&sdk_dir, "gcloud");
    let command = touch(&sdk_dir, "gcloud.cmd");
    let located = locate_gcloud(None, None, &[sdk_dir], true);
    assert_eq!(located, command);
}

#[test]
fn without_an_install_the_program_is_its_bare_name() {
    assert_eq!(
        locate_gcloud(None, None, &[], false),
        PathBuf::from("gcloud")
    );
    assert_eq!(
        locate_gcloud(None, None, &[], true),
        PathBuf::from("gcloud.cmd")
    );
}
