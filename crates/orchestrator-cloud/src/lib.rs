//! Client for the motif-mcao-cloud v1 control API.
//!
//! Application Default Credentials refresh into an access token. IAM Credentials then mints an ID
//! token for the invoker service account, with the control origin as audience. That ID token is the
//! only bearer sent to the control API. Signed storage requests carry no credential. No gcloud
//! binary runs at any point.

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

#[cfg(test)]
mod client_tests;
#[cfg(test)]
mod fake;
#[cfg(test)]
mod github_tests;

pub use api::Client;
pub use error::{Error, Result};
