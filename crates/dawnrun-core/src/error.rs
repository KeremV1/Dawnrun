use crate::i18n::tf;

/// Errors of the queue store. `Display` is translated (these texts reach the window).
#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    Json(serde_json::Error),
    LockTimeout,
    /// A job or file that does not exist.
    NotFound(String),
    /// The operation is not allowed in the current state; the text says why.
    Busy(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Io(e) => f.write_str(&tf("error.io", &[("error", &e.to_string())])),
            Error::Json(e) => f.write_str(&tf("error.json", &[("error", &e.to_string())])),
            Error::LockTimeout => f.write_str(&crate::i18n::t("error.lock_timeout")),
            Error::NotFound(what) => f.write_str(&tf("error.not_found", &[("what", what)])),
            Error::Busy(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io(e) => Some(e),
            Error::Json(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Error::Json(e)
    }
}
