//! Client for the motif-mcao-cloud v1 control API.
//!
//! With an invoker service account, Application Default Credentials refresh into an access token, and IAM
//! Credentials mints an ID token for that account, with the control origin as audience. The invoker path runs
//! no gcloud binary. Without an invoker, `gcloud auth print-identity-token --quiet` mints the ID token from the
//! caller's own sign-in. Either ID token is the only bearer sent to the control API. Signed storage requests
//! carry no credential.

pub mod api;
pub mod auth;
pub mod dependencies;
pub mod error;
pub mod github;
pub mod import;
pub mod limits;
pub mod source;
pub mod submit;
pub mod toolchain;
pub mod transport;
pub mod work;

#[cfg(test)]
mod auth_tests;
#[cfg(test)]
mod client_tests;
#[cfg(test)]
mod fake;
#[cfg(test)]
mod github_tests;
#[cfg(test)]
mod work_tests;

pub use api::Client;
pub use error::{Error, Result};
