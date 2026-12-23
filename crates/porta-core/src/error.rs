pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, Clone, thiserror::Error)]
pub enum Error {
    /// The SSH server's key is not trusted yet, or differs from the one trusted earlier.
    #[error("{host}: {fingerprint}")]
    HostKey { host: String, port: u16, fingerprint: String, changed: bool },
    #[error("Not found: {0}")]
    NotFound(String),
    #[error("Already exists: {0}")]
    Exists(String),
    #[error("{0}")]
    Other(String),
}

impl Error {
    pub fn msg(m: impl std::fmt::Display) -> Self {
        Error::Other(m.to_string())
    }
}

/// Text of an error followed by its causes: SDK errors often hide the useful part in the source.
fn chain(e: &dyn std::error::Error) -> String {
    let mut text = e.to_string();
    let mut source = e.source();
    while let Some(s) = source {
        let s_text = s.to_string();
        if !text.contains(&s_text) {
            text = format!("{text}: {s_text}");
        }
        source = s.source();
    }
    text
}

macro_rules! from {
    ($($t:ty),* $(,)?) => { $(impl From<$t> for Error { fn from(e: $t) -> Self { Error::Other(chain(&e)) } })* };
}
from!(
    std::io::Error,
    serde_json::Error,
    reqwest::Error,
    url::ParseError,
    russh::Error,
    russh::keys::Error,
    russh_sftp::client::error::Error,
    suppaftp::FtpError,
    quick_xml::Error,
    rustls::Error,
);

impl From<opendal::Error> for Error {
    fn from(e: opendal::Error) -> Self {
        match e.kind() {
            opendal::ErrorKind::NotFound => Error::NotFound(e.message().to_string()),
            _ => Error::Other(format!("{}: {}", e.kind(), e.message())),
        }
    }
}

impl From<smb2::Error> for Error {
    fn from(e: smb2::Error) -> Self {
        match e.kind() {
            smb2::ErrorKind::NotFound => Error::NotFound(chain(&e)),
            smb2::ErrorKind::AlreadyExists => Error::Exists(chain(&e)),
            _ => Error::Other(chain(&e)),
        }
    }
}
