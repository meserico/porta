//! Dropbox (API v2). Large files use upload sessions.
use super::onedrive::read_chunk;
use super::webdav::write_body;
use super::{RemoteEntry, RemoteFs, Root, Sink, Source};
use crate::Result;
use crate::oauth::{Endpoints, OAuthClient};
use crate::profile::Profile;
use async_trait::async_trait;
use bytes::Bytes;
use reqwest::{Method, Response, header};
use serde_json::{Value, json};

const API: &str = "https://api.dropboxapi.com/2/files";
const CONTENT: &str = "https://content.dropboxapi.com/2/files";
const CHUNK: usize = 8 * 1024 * 1024;

pub struct DropboxFs {
    api: OAuthClient,
    root: Root,
}

/// JSON for an HTTP header: everything outside ASCII must be escaped.
fn header_json(v: &Value) -> String {
    let mut out = String::new();
    for c in v.to_string().chars() {
        if (' '..='~').contains(&c) {
            out.push(c);
        } else {
            c.encode_utf16(&mut [0; 2]).iter().for_each(|u| out.push_str(&format!("\\u{u:04x}")));
        }
    }
    out
}

impl DropboxFs {
    pub fn new(p: Profile) -> Self {
        let endpoints = Endpoints {
            authorize: "https://www.dropbox.com/oauth2/authorize",
            token: "https://api.dropboxapi.com/oauth2/token",
            scopes: "",
            extra: &[("token_access_type", "offline")],
            redirect_host: "127.0.0.1",
        };
        Self { api: OAuthClient::new(&p, endpoints), root: Root::new(&p.root_path) }
    }

    /// Dropbox calls the top folder "".
    fn path(&self, logical: &str) -> String {
        let r = self.root.remote(logical);
        if r == "/" { String::new() } else { r }
    }

    async fn call(&self, name: &str, body: Value) -> Result<Value> {
        self.api.json(Method::POST, &format!("{API}/{name}"), Some(body)).await
    }

    async fn content(&self, name: &str, arg: Value, body: Vec<u8>) -> Result<Response> {
        let (url, arg, body) = (format!("{CONTENT}/{name}"), header_json(&arg), Bytes::from(body));
        self.api.send(|h| h.post(&url).header("Dropbox-API-Arg", &arg).header(header::CONTENT_TYPE, "application/octet-stream").body(body.clone())).await
    }
}

#[async_trait]
impl RemoteFs for DropboxFs {
    async fn connect(&self) -> Result<()> {
        self.api.sign_in().await
    }

    async fn disconnect(&self) {}

    async fn list(&self, dir: &str) -> Result<Vec<RemoteEntry>> {
        let mut list = vec![];
        let mut json = self.call("list_folder", json!({ "path": self.path(dir), "limit": 2000 })).await?;
        loop {
            for e in json["entries"].as_array().into_iter().flatten() {
                let modified = e["server_modified"].as_str().and_then(|t| t.parse().ok());
                if let Some(tag @ ("file" | "folder")) = e[".tag"].as_str() {
                    list.push(RemoteEntry::new(dir, e["name"].as_str().unwrap_or_default(), tag == "folder", e["size"].as_u64().unwrap_or(0), modified));
                }
            }
            if json["has_more"] != true {
                return Ok(list);
            }
            json = self.call("list_folder/continue", json!({ "cursor": json["cursor"] })).await?;
        }
    }

    async fn download(&self, entry: &RemoteEntry, to: Sink<'_>) -> Result<()> {
        let arg = header_json(&json!({ "path": self.path(&entry.path) }));
        let url = format!("{CONTENT}/download");
        write_body(self.api.send(|h| h.post(&url).header("Dropbox-API-Arg", &arg)).await?, to).await
    }

    async fn upload(&self, to: &str, mut from: Source, len: u64) -> Result<()> {
        let commit = json!({ "path": self.path(to), "mode": "overwrite", "mute": true });
        let first = read_chunk(&mut from, CHUNK).await?;
        if len <= CHUNK as u64 {
            return self.content("upload", commit, first).await.map(drop);
        }
        let mut offset = first.len() as u64;
        let started: Value = self.content("upload_session/start", json!({ "close": false }), first).await?.json().await?;
        loop {
            let chunk = read_chunk(&mut from, CHUNK).await?;
            let cursor = json!({ "session_id": started["session_id"], "offset": offset });
            offset += chunk.len() as u64;
            if chunk.len() < CHUNK || offset >= len {
                return self.content("upload_session/finish", json!({ "cursor": cursor, "commit": commit }), chunk).await.map(drop);
            }
            self.content("upload_session/append_v2", json!({ "cursor": cursor, "close": false }), chunk).await?;
        }
    }

    async fn create_dir(&self, dir: &str) -> Result<()> {
        self.call("create_folder_v2", json!({ "path": self.path(dir) })).await.map(drop)
    }

    async fn delete(&self, entry: &RemoteEntry) -> Result<()> {
        self.call("delete_v2", json!({ "path": self.path(&entry.path) })).await.map(drop)
    }

    async fn rename(&self, entry: &RemoteEntry, to: &str) -> Result<()> {
        self.call("move_v2", json!({ "from_path": self.path(&entry.path), "to_path": self.path(to) })).await.map(drop)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn header_is_ascii() {
        assert_eq!(super::header_json(&serde_json::json!({ "path": "/è😀" })), r#"{"path":"/\u00e8\ud83d\ude00"}"#);
    }
}
