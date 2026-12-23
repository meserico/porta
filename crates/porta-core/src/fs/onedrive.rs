//! Microsoft OneDrive through Microsoft Graph, which addresses items by path.
use super::webdav::write_body;
use super::{RemoteEntry, RemoteFs, Root, Sink, Source, path};
use crate::oauth::{self, Endpoints, OAuthClient};
use crate::profile::Profile;
use crate::{Error, Result};
use async_trait::async_trait;
use reqwest::{Method, header};
use serde_json::json;
use tokio::io::AsyncReadExt;

const GRAPH: &str = "https://graph.microsoft.com/v1.0/me/drive";
/// 10 MiB; Graph wants a multiple of 320 KiB.
const CHUNK: usize = 320 * 1024 * 32;
const SIMPLE_LIMIT: u64 = 4 * 1024 * 1024;

pub struct OneDriveFs {
    api: OAuthClient,
    root: Root,
}

impl OneDriveFs {
    pub fn new(p: Profile) -> Self {
        let endpoints = Endpoints {
            authorize: "https://login.microsoftonline.com/common/oauth2/v2.0/authorize",
            token: "https://login.microsoftonline.com/common/oauth2/v2.0/token",
            scopes: "offline_access Files.ReadWrite.All User.Read",
            extra: &[],
            redirect_host: "localhost",
        };
        Self { api: OAuthClient::new(&p, endpoints), root: Root::new(&p.root_path) }
    }

    fn item(&self, logical: &str) -> String {
        match self.root.remote(logical).as_str() {
            "/" => format!("{GRAPH}/root"),
            r => format!("{GRAPH}/root:{}:", path::escape(r)),
        }
    }
}

/// Reads up to `size` bytes; fewer only at the end.
pub(super) async fn read_chunk(from: &mut Source, size: usize) -> std::io::Result<Vec<u8>> {
    let mut buf = Vec::with_capacity(size);
    from.take(size as u64).read_to_end(&mut buf).await?;
    Ok(buf)
}

#[async_trait]
impl RemoteFs for OneDriveFs {
    async fn connect(&self) -> Result<()> {
        self.api.sign_in().await
    }

    async fn disconnect(&self) {}

    async fn list(&self, dir: &str) -> Result<Vec<RemoteEntry>> {
        let mut list = vec![];
        let mut url = Some(format!("{}/children?$top=999&$select=id,name,size,folder,lastModifiedDateTime", self.item(dir)));
        while let Some(u) = url {
            let json = self.api.json(Method::GET, &u, None).await?;
            for i in json["value"].as_array().into_iter().flatten() {
                let modified = i["lastModifiedDateTime"].as_str().and_then(|t| t.parse().ok());
                list.push(RemoteEntry::new(dir, i["name"].as_str().unwrap_or_default(), i["folder"].is_object(), i["size"].as_u64().unwrap_or(0), modified));
            }
            url = json["@odata.nextLink"].as_str().map(Into::into);
        }
        Ok(list)
    }

    async fn download(&self, entry: &RemoteEntry, to: Sink<'_>) -> Result<()> {
        let url = format!("{}/content", self.item(&entry.path));
        write_body(self.api.send(|h| h.get(&url)).await?, to).await
    }

    async fn upload(&self, to: &str, mut from: Source, len: u64) -> Result<()> {
        if len <= SIMPLE_LIMIT {
            let data = bytes::Bytes::from(read_chunk(&mut from, SIMPLE_LIMIT as usize).await?);
            let url = format!("{}/content", self.item(to));
            return self.api.send(|h| h.put(&url).header(header::CONTENT_TYPE, "application/octet-stream").body(data.clone())).await.map(drop);
        }
        let options = json!({ "item": { "@microsoft.graph.conflictBehavior": "replace" } });
        let session = self.api.json(Method::POST, &format!("{}/createUploadSession", self.item(to)), Some(options)).await?;
        let url = session["uploadUrl"].as_str().ok_or_else(|| Error::msg("OneDrive: missing upload session"))?;
        let send = async {
            let mut offset = 0;
            while offset < len {
                let chunk = read_chunk(&mut from, CHUNK.min((len - offset) as usize)).await?;
                if chunk.is_empty() {
                    return Err(Error::msg("The file became shorter while it was uploaded."));
                }
                let end = offset + chunk.len() as u64;
                // The upload URL is already signed and must not receive the token.
                let req = self.api.http.put(url).header(header::CONTENT_RANGE, format!("bytes {offset}-{}/{len}", end - 1)).body(chunk);
                oauth::check(req.send().await?).await?;
                offset = end;
            }
            Ok(())
        };
        let result = send.await;
        if result.is_err() {
            let _ = self.api.http.delete(url).send().await;
        }
        result
    }

    async fn create_dir(&self, dir: &str) -> Result<()> {
        let body = json!({ "name": path::name(dir), "folder": {}, "@microsoft.graph.conflictBehavior": "fail" });
        self.api.json(Method::POST, &format!("{}/children", self.item(path::parent(dir))), Some(body)).await.map(drop)
    }

    async fn delete(&self, entry: &RemoteEntry) -> Result<()> {
        self.api.json(Method::DELETE, &self.item(&entry.path), None).await.map(drop)
    }

    async fn rename(&self, entry: &RemoteEntry, to: &str) -> Result<()> {
        let parent = self.root.remote(path::parent(to));
        let parent = format!("/drive/root:{}", if parent == "/" { "" } else { &parent });
        let body = json!({ "name": path::name(to), "parentReference": { "path": parent }, "@microsoft.graph.conflictBehavior": "fail" });
        self.api.json(Method::PATCH, &self.item(&entry.path), Some(body)).await.map(drop)
    }
}
