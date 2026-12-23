//! The contract every protocol implements, so that the interface never knows which one it talks to.
//! Paths are logical ("/" is the start folder of the connection); [`Root`] maps them to remote ones.
//! Every operation can be cancelled by dropping its future.
use crate::Result;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use tokio::io::{AsyncRead, AsyncWrite};

pub mod dropbox;
pub mod ftp;
pub mod gdrive;
pub mod object;
pub mod onedrive;
pub mod sftp;
pub mod smb;
pub mod webdav;

pub type Source = Box<dyn AsyncRead + Send + Unpin>;
pub type Sink<'a> = &'a mut (dyn AsyncWrite + Send + Unpin);

#[derive(Clone, Debug, PartialEq)]
pub struct RemoteEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<DateTime<Utc>>,
    /// Identifier of the item in id-based services: two files can share a name there.
    pub id: Option<String>,
    pub encrypted: bool,
}

impl RemoteEntry {
    pub fn new(dir: &str, name: &str, is_dir: bool, size: u64, modified: Option<DateTime<Utc>>) -> Self {
        Self { name: name.into(), path: path::join(dir, name), is_dir, size: if is_dir { 0 } else { size }, modified, id: None, encrypted: false }
    }
}

#[async_trait]
pub trait RemoteFs: Send + Sync {
    async fn connect(&self) -> Result<()>;
    async fn disconnect(&self);
    async fn list(&self, dir: &str) -> Result<Vec<RemoteEntry>>;
    async fn download(&self, entry: &RemoteEntry, to: Sink<'_>) -> Result<()>;
    /// Uploads `len` bytes, replacing an existing file.
    async fn upload(&self, to: &str, from: Source, len: u64) -> Result<()>;
    async fn create_dir(&self, dir: &str) -> Result<()>;
    async fn delete(&self, entry: &RemoteEntry) -> Result<()>;
    /// Renames or moves an item. Never replaces an existing one.
    async fn rename(&self, entry: &RemoteEntry, to: &str) -> Result<()>;
}

/// Listing as shown to the user: folders first, then by name ignoring case.
pub async fn list_sorted(fs: &dyn RemoteFs, dir: &str) -> Result<Vec<RemoteEntry>> {
    let mut items = fs.list(dir).await?;
    items.retain(|e| !matches!(e.name.as_str(), "" | "." | ".."));
    if !crate::demo::is_enabled() {
        items.sort_by_cached_key(|e| (!e.is_dir, e.name.to_lowercase()));
    }
    Ok(items)
}

pub mod path {
    /// Absolute path without "." and ".." segments; it can never climb above "/".
    pub fn normalize(p: &str) -> String {
        let mut stack: Vec<&str> = vec![];
        for seg in p.split(['/', '\\']).filter(|s| !s.is_empty() && *s != ".") {
            if seg == ".." {
                stack.pop();
            } else {
                stack.push(seg);
            }
        }
        format!("/{}", stack.join("/"))
    }

    pub fn join(dir: &str, name: &str) -> String {
        format!("{}/{}", dir.trim_end_matches('/'), name.trim_start_matches('/'))
    }

    pub fn parent(p: &str) -> &str {
        match p.trim_end_matches('/').rfind('/') {
            None | Some(0) => "/",
            Some(i) => &p[..i],
        }
    }

    pub fn name(p: &str) -> &str {
        p.trim_end_matches('/').rsplit('/').next().unwrap_or_default()
    }

    /// Percent-encodes every segment.
    pub fn escape(p: &str) -> String {
        use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
        const SET: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.').remove(b'~');
        p.split('/').map(|s| utf8_percent_encode(s, SET).to_string()).collect::<Vec<_>>().join("/")
    }
}

/// Start folder configured in the profile.
#[derive(Clone, Debug)]
pub(crate) struct Root(String);

impl Root {
    pub fn new(root: &str) -> Self {
        Self(path::normalize(root).trim_end_matches('/').to_string())
    }

    /// Absolute remote path of a logical one.
    pub fn remote(&self, logical: &str) -> String {
        let p = path::normalize(logical);
        match (self.0.as_str(), p.as_str()) {
            ("", _) => p,
            (root, "/") => root.to_string(),
            (root, _) => format!("{root}{p}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_never_escape_the_root() {
        for (input, expected) in [("/../x", "/x"), ("/a/../../etc", "/etc"), ("a//b/./c/", "/a/b/c"), ("", "/"), ("\\a\\b", "/a/b")] {
            assert_eq!(path::normalize(input), expected);
        }
        assert_eq!((path::parent("/a/b"), path::parent("/a"), path::parent("/")), ("/a", "/", "/"));
        let root = Root::new("srv/data/");
        assert_eq!(root.remote("/"), "/srv/data");
        assert_eq!(root.remote("/../x"), "/srv/data/x");
        assert_eq!(Root::new("/").remote("/x"), "/x");
        assert_eq!(path::escape("/a b/ü#"), "/a%20b/%C3%BC%23");
    }
}
