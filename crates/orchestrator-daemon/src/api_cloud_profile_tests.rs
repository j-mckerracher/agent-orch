//! The toolchain profile a run is submitted with (DPES-1032): an explicit daemon setting wins for every task, and
//! otherwise the commit's tree decides. The decision takes the tree as a list of paths, so these tests need no git.

use orchestrator_core::execution_guard::CloudRefusal;
use orchestrator_ipc::RpcError;

use super::cloud::{cloud_refusal, toolchain_profile_for};

fn profile(explicit: Option<&str>, paths: &[&str]) -> String {
    let tree: Vec<String> = paths.iter().map(|path| (*path).to_owned()).collect();
    toolchain_profile_for(explicit, &tree)
}

#[test]
fn an_explicit_profile_wins_over_a_cargo_toml_tree() {
    assert_eq!(
        profile(Some("profile-one"), &["Cargo.toml", "src/lib.rs"]),
        "profile-one"
    );
}

#[test]
fn an_explicit_standard_is_not_overridden_by_a_large_tree() {
    assert_eq!(profile(Some("standard"), &["Cargo.toml"]), "standard");
}

#[test]
fn a_cargo_toml_tree_is_large() {
    assert_eq!(profile(None, &["Cargo.toml", "src/lib.rs"]), "large");
}

#[test]
fn a_plain_tree_is_standard() {
    assert_eq!(profile(None, &["README.md", "src/main.ts"]), "standard");
}

#[test]
fn a_pom_xml_or_csproj_tree_is_large() {
    assert_eq!(profile(None, &["pom.xml"]), "large");
    assert_eq!(profile(None, &["src/App/App.csproj"]), "large");
}

#[test]
fn a_bundle_refusal_reaches_the_rpc_answer_with_its_reason() {
    let refusal = CloudRefusal::BundleRefused {
        detail: "the bundle is too large".to_owned(),
    };
    assert_eq!(
        cloud_refusal(refusal),
        RpcError::InvalidParamsDetail("the bundle is too large".to_owned())
    );
}
