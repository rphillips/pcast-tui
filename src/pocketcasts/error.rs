use reqwest::StatusCode;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("HTTP request failed: {0}")]
    Http(#[from] reqwest::Error),

    #[error("Pocket Casts API error ({status}): {message}")]
    Api { status: StatusCode, message: String },

    #[error("not logged in; call login() first")]
    NotAuthenticated,

    #[error("the session expired, and logging in again failed: {0}")]
    SessionExpired(#[source] Box<Error>),

    #[error("the login token contains invalid characters")]
    InvalidToken,

    #[error("the file is too large")]
    TooLarge,

    #[error(transparent)]
    Middleware(anyhow::Error),
}

impl From<reqwest_middleware::Error> for Error {
    fn from(err: reqwest_middleware::Error) -> Self {
        match err {
            reqwest_middleware::Error::Reqwest(err) => Self::Http(err),
            // Errors from our own middleware are ours already.
            reqwest_middleware::Error::Middleware(err) => {
                err.downcast().unwrap_or_else(Self::Middleware)
            }
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;
