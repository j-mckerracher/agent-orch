/// Every failure the cloud client reports. No message carries a token, a response body, a signed
/// URL, or a credential path.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A local rule refused the request before anything was sent or written.
    #[error("refused: {0}")]
    Refused(String),
    /// Application Default Credentials could not produce a token. No control call was sent.
    #[error("credentials: {0}")]
    Credentials(String),
    /// The service answered with a refusal. `code` is its typed code, or `http_<status>`.
    #[error("the service refused ({code}): {message}")]
    Http {
        status: u16,
        code: String,
        message: String,
        retryable: bool,
    },
    /// No complete answer arrived, or a 2xx answer was not JSON. The outcome is unknown; a submit
    /// retries with the same request id.
    #[error("the service did not answer, so the outcome is unknown")]
    NoAnswer,
    /// A local git, filesystem, or download step failed.
    #[error("{0}")]
    Local(String),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
