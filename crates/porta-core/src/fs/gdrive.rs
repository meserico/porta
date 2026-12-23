//! Google Drive (REST v3). Drive works with ids, so paths are resolved and cached.
use super::webdav::{body, write_body};
use super::{RemoteEntry, RemoteFs, Root, Sink, Source, path};
use crate::oauth::{Endpoints, OAuthClient};
use crate::profile::Profile;
use crate::{Error, Result};
use async_trait::async_trait;
use reqwest::{Method, header};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Mutex;

const API: &str = "https://www.googleapis.com/drive/v3/files";
const UPLOAD: &str = "https://www.googleapis.com/upload/drive/v3/files";
const APPS: &str = "application/vnd.google-apps.";
const FOLDER: &str = "application/vnd.google-apps.folder";

/// Google documents have no content of their own: they are exported to an Office or PDF file.
fn export_format(mime: &str) -> Option<(&'static str, &'static str)> {
    Some(match mime.strip_prefix(APPS)? {
        "folder" => return None,
        "document" => ("application/vnd.openxmlformats-officedocument.wordprocessingml.document", ".docx"),
        "spreadsheet" => ("application/vnd.openxmlformats-officedocument.spreadsheetml.sheet", ".xlsx"),
        "presentation" => ("application/vnd.openxmlformats-officedocument.presentationml.presentation", ".pptx"),
        "drawing" => ("image/png", ".png"),
        _ => ("application/pdf", ".pdf"),
    })
}

pub struct GoogleDriveFs {
    api: OAuthClient,
    root: Root,
    /// Remote folder path → id.
    folders: Mutex<HashMap<String, String>>,
    /// Id of a Google document → export format and the extension shown in its name.
    exports: Mutex<HashMap<String, (&'static str, &'static str)>>,
}

struct Item {
    id: String,
    name: String,
    mime: String,
    size: u64,
    modified: Option<chrono::DateTime<chrono::Utc>>,
}

impl GoogleDriveFs {
    pub fn new(p: Profile) -> Self {
        let endpoints = Endpoints {
            authorize: "https://accounts.google.com/o/oauth2/v2/auth",
            token: "https://oauth2.googleapis.com/token",
            scopes: "https://www.googleapis.com/auth/drive",
            extra: &[("access_type", "offline"), ("prompt", "consent")],
            redirect_host: "127.0.0.1",
        };
        Self { api: OAuthClient::new(&p, endpoints), root: Root::new(&p.root_path), folders: Mutex::default(), exports: Mutex::default() }
    }

    async fn query(&self, q: &str) -> Result<Vec<Item>> {
        let (mut items, mut page) = (vec![], None::<String>);
        loop {
            let mut url = url::Url::parse(API)?;
            url.query_pairs_mut()
                .append_pair("q", q)
                .append_pair("pageSize", "1000")
                .append_pair("fields", "nextPageToken,files(id,name,mimeType,size,modifiedTime)")
                .append_pair("supportsAllDrives", "true")
                .append_pair("includeItemsFromAllDrives", "true");
            if let Some(p) = &page {
                url.query_pairs_mut().append_pair("pageToken", p);
            }
            let json = self.api.json(Method::GET, url.as_str(), None).await?;
            let text = |f: &Value, k: &str| f[k].as_str().unwrap_or_default().to_string();
            items.extend(json["files"].as_array().into_iter().flatten().map(|f| Item {
                id: text(f, "id"),
                name: text(f, "name"),
                mime: text(f, "mimeType"),
                size: text(f, "size").parse().unwrap_or(0),
                modified: text(f, "modifiedTime").parse().ok(),
            }));
            page = json["nextPageToken"].as_str().map(Into::into);
            if page.is_none() {
                return Ok(items);
            }
        }
    }

    async fn named(&self, parent: &str, name: &str) -> Result<Vec<Item>> {
        let name = name.replace('\\', "\\\\").replace('\'', "\\'");
        self.query(&format!("name='{name}' and '{parent}' in parents and trashed=false")).await
    }

    async fn folder_id(&self, remote: &str) -> Result<String> {
        if remote == "/" {
            return Ok("root".into());
        }
        if let Some(id) = self.folders.lock().unwrap().get(remote) {
            return Ok(id.clone());
        }
        let parent = Box::pin(self.folder_id(path::parent(remote))).await?;
        let id = self.named(&parent, path::name(remote)).await?.into_iter().find(|i| i.mime == FOLDER).ok_or_else(|| Error::NotFound(remote.into()))?.id;
        self.folders.lock().unwrap().insert(remote.into(), id.clone());
        Ok(id)
    }

    fn forget(&self, remote: &str) {
        let below = format!("{remote}/");
        self.folders.lock().unwrap().retain(|k, _| k != remote && !k.starts_with(&below));
    }

    fn id_of<'a>(&self, e: &'a RemoteEntry) -> Result<&'a str> {
        e.id.as_deref().ok_or_else(|| Error::NotFound(e.path.clone()))
    }
}

#[async_trait]
impl RemoteFs for GoogleDriveFs {
    async fn connect(&self) -> Result<()> {
        self.api.sign_in().await
    }

    async fn disconnect(&self) {}

    async fn list(&self, dir: &str) -> Result<Vec<RemoteEntry>> {
        let id = self.folder_id(&self.root.remote(dir)).await?;
        let items = self.query(&format!("'{id}' in parents and trashed=false")).await?;
        let (mut folders, mut exports) = (self.folders.lock().unwrap(), self.exports.lock().unwrap());
        Ok(items
            .into_iter()
            .map(|i| {
                let is_dir = i.mime == FOLDER;
                let mut name = i.name;
                if let Some(format) = export_format(&i.mime) {
                    name += format.1;
                    exports.insert(i.id.clone(), format);
                }
                let mut e = RemoteEntry::new(dir, &name, is_dir, i.size, i.modified);
                // Drive allows slashes in names, which would read as folders.
                e.path = path::join(dir, &name.replace('/', "_"));
                if is_dir {
                    folders.entry(self.root.remote(&e.path)).or_insert_with(|| i.id.clone());
                }
                e.id = Some(i.id);
                e
            })
            .collect())
    }

    async fn download(&self, entry: &RemoteEntry, to: Sink<'_>) -> Result<()> {
        let id = self.id_of(entry)?;
        let export = self.exports.lock().unwrap().get(id).copied();
        let url = match export {
            Some((mime, _)) => format!("{API}/{id}/export?mimeType={}", path::escape(mime).replace('/', "%2F")),
            None => format!("{API}/{id}?alt=media&supportsAllDrives=true"),
        };
        write_body(self.api.send(|h| h.get(&url)).await?, to).await
    }

    async fn upload(&self, to: &str, from: Source, len: u64) -> Result<()> {
        let parent = self.folder_id(&self.root.remote(path::parent(to))).await?;
        let name = path::name(to);
        // Google documents and folders with the same name are never replaced.
        let existing = self.named(&parent, name).await?.into_iter().find(|i| !i.mime.starts_with(APPS));
        let start = match &existing {
            Some(i) => {
                let url = format!("{UPLOAD}/{}?uploadType=resumable&supportsAllDrives=true", i.id);
                self.api.send(|h| h.patch(&url).json(&json!({ "name": name }))).await?
            }
            None => {
                let url = format!("{UPLOAD}?uploadType=resumable&supportsAllDrives=true");
                self.api.send(|h| h.post(&url).json(&json!({ "name": name, "parents": [parent] }))).await?
            }
        };
        let session = start.headers().get(header::LOCATION).and_then(|l| l.to_str().ok()).ok_or_else(|| Error::msg("Drive: missing upload session"))?.to_string();
        self.api.send_once(|h| h.put(session).header(header::CONTENT_LENGTH, len).body(body(from))).await.map(drop)
    }

    async fn create_dir(&self, dir: &str) -> Result<()> {
        let remote = self.root.remote(dir);
        // Drive would happily create a second folder with the same name.
        self.folders.lock().unwrap().remove(&remote);
        match self.folder_id(&remote).await {
            Ok(_) => return Err(Error::Exists(path::name(dir).into())),
            Err(Error::NotFound(_)) => {}
            Err(e) => return Err(e),
        }
        let parent = self.folder_id(path::parent(&remote)).await?;
        let made = self.api.json(Method::POST, &format!("{API}?supportsAllDrives=true"), Some(json!({ "name": path::name(&remote), "mimeType": FOLDER, "parents": [parent] }))).await?;
        if let Some(id) = made["id"].as_str() {
            self.folders.lock().unwrap().insert(remote, id.into());
        }
        Ok(())
    }

    /// Moves to the Drive trash, from which the item can be recovered.
    async fn delete(&self, entry: &RemoteEntry) -> Result<()> {
        let url = format!("{API}/{}?supportsAllDrives=true", self.id_of(entry)?);
        self.api.json(Method::PATCH, &url, Some(json!({ "trashed": true }))).await?;
        self.forget(&self.root.remote(&entry.path));
        Ok(())
    }

    async fn rename(&self, entry: &RemoteEntry, to: &str) -> Result<()> {
        let id = self.id_of(entry)?;
        let old = self.folder_id(&self.root.remote(path::parent(&entry.path))).await?;
        let new = self.folder_id(&self.root.remote(path::parent(to))).await?;
        // The extension of an exported document is not part of its real name.
        let export = self.exports.lock().unwrap().get(id).copied();
        let name = path::name(to);
        let name = export.and_then(|(_, ext)| name.strip_suffix(ext)).unwrap_or(name);
        if !self.named(&new, name).await?.iter().all(|i| i.id == id) {
            return Err(Error::Exists(name.into()));
        }
        let moved = if old == new { String::new() } else { format!("&addParents={new}&removeParents={old}") };
        self.api.json(Method::PATCH, &format!("{API}/{id}?supportsAllDrives=true{moved}"), Some(json!({ "name": name }))).await?;
        self.forget(&self.root.remote(&entry.path));
        Ok(())
    }
}
