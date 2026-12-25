pub type Result<T, E = Error> = std::result::Result<T, E>;

/// `code` strings are part of the public API: clients and the console match on them.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{message}")]
    Invalid { code: &'static str, message: String },
    #[error("{message}")]
    Unauthorized { code: &'static str, message: &'static str },
    #[error("{message}")]
    Forbidden { code: &'static str, message: &'static str },
    #[error("{0} not found")]
    NotFound(&'static str),
    #[error("{message}")]
    Conflict { code: &'static str, message: &'static str },
    #[error("too many attempts, retry in {retry_after} seconds")]
    RateLimited { retry_after: u64 },
    /// The project's own script refused, with a code of its choosing.
    #[error("{message}")]
    Refused { code: String, message: String },
    /// The script crashed or took too long. Details are in the script's log.
    #[error("the game's script failed")]
    ScriptFailed,
    /// Another server of the cluster is needed and does not answer.
    #[error("{0}")]
    Unavailable(String),
    /// This server does not hold the data: another one of the cluster is the main.
    #[error("another server of this cluster has to answer that")]
    NotMain,
    /// As another server of the cluster reported it.
    #[error("{message}")]
    Remote { status: u16, code: String, message: String },
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
    #[error("valkey error: {0}")]
    Cache(#[from] redis::RedisError),
    #[error("internal error: {0}")]
    Internal(String),
}

impl Error {
    pub fn invalid(code: &'static str, message: impl Into<String>) -> Self {
        Self::Invalid { code, message: message.into() }
    }
    pub const fn unauthorized(code: &'static str, message: &'static str) -> Self {
        Self::Unauthorized { code, message }
    }
    pub const fn forbidden(code: &'static str, message: &'static str) -> Self {
        Self::Forbidden { code, message }
    }
    /// HTTP status and public code.
    pub fn status_and_code(&self) -> (u16, &str) {
        match self {
            Self::Invalid { code, .. } => (400, code),
            Self::Refused { code, .. } => (400, code),
            Self::Unauthorized { code, .. } => (401, code),
            Self::Forbidden { code, .. } => (403, code),
            Self::NotFound(_) => (404, "not_found"),
            Self::Conflict { code, .. } => (409, code),
            Self::RateLimited { .. } => (429, "rate_limited"),
            Self::Remote { status, code, .. } => (*status, code),
            Self::ScriptFailed => (500, "script_error"),
            Self::Unavailable(_) => (503, "server_unavailable"),
            Self::NotMain => (503, "not_main"),
            Self::Database(_) | Self::Cache(_) | Self::Internal(_) => (500, "internal"),
        }
    }

    pub fn internal(e: impl std::fmt::Display) -> Self {
        Self::Internal(e.to_string())
    }
}
