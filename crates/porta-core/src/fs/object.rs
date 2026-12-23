//! Object stores: Amazon S3 (and compatible services), Google Cloud Storage and Azure Blob.
//! They have no folders: a folder is a common "name/" prefix, possibly with an empty marker object.
use super::{RemoteEntry, RemoteFs, Root, Sink, Source, path};
use crate::profile::{Profile, Protocol};
use crate::{Error, Result};
use async_trait::async_trait;
use futures_util::{StreamExt, TryStreamExt};
use opendal::{Operator, services};
use tokio::io::AsyncReadExt;

const CHUNK: usize = 8 * 1024 * 1024;

pub struct ObjectFs {
    op: Operator,
    root: Root,
}

impl ObjectFs {
    pub fn new(p: Profile) -> Result<Self> {
        static INSTALL: std::sync::Once = std::sync::Once::new();
        INSTALL.call_once(opendal::install_default);
        let text = |s: &str| Some(s.trim().to_string()).filter(|s| !s.is_empty());
        let op = match p.protocol {
            Protocol::GoogleCloudStorage => {
                use base64::prelude::*;
                let key = std::fs::read(p.key_file.trim()).map_err(|e| Error::msg(format!("{}: {e}", p.key_file)))?;
                Operator::new(services::Gcs::default().bucket(&p.bucket).credential(&BASE64_STANDARD.encode(key)).disable_vm_metadata().disable_config_load())?
            }
            Protocol::AzureBlob => {
                let builder = if p.endpoint.contains('=') {
                    services::Azblob::from_connection_string(p.endpoint.trim())?
                } else {
                    services::Azblob::default()
                        .endpoint(&format!("https://{}.blob.core.windows.net", p.username.trim()))
                        .account_name(p.username.trim())
                        .account_key(p.password.trim())
                };
                Operator::new(builder.container(&p.bucket))?
            }
            _ => {
                let mut s3 = services::S3::default()
                    .bucket(&p.bucket)
                    .region(&text(&p.region).unwrap_or_else(|| "us-east-1".into()))
                    .access_key_id(p.username.trim())
                    .secret_access_key(p.password.trim())
                    .disable_config_load()
                    .disable_ec2_metadata();
                if let Some(endpoint) = text(&p.endpoint) {
                    s3 = s3.endpoint(&endpoint);
                }
                Operator::new(s3)?
            }
        };
        Ok(Self { op, root: Root::new(&p.root_path) })
    }

    fn key(&self, logical: &str) -> String {
        self.root.remote(logical).trim_start_matches('/').to_string()
    }

    /// Prefix of a folder: "" for the top of the bucket, otherwise "a/b/".
    fn prefix(&self, logical: &str) -> String {
        let key = self.key(logical);
        if key.is_empty() { key } else { key + "/" }
    }

    /// Every key below a folder, including its own marker.
    async fn keys(&self, prefix: &str) -> Result<Vec<String>> {
        let lister = self.op.lister_with(prefix).recursive(true).await?;
        Ok(lister.map_ok(|e| e.path().to_string()).try_collect().await?)
    }

    async fn exists(&self, logical: &str) -> Result<bool> {
        if self.op.exists(&self.key(logical)).await? {
            return Ok(true);
        }
        let mut below = self.op.lister_with(&self.prefix(logical)).limit(1).await?;
        Ok(below.try_next().await?.is_some())
    }
}

#[async_trait]
impl RemoteFs for ObjectFs {
    async fn connect(&self) -> Result<()> {
        self.op.lister_with("/").limit(1).await?.try_next().await?;
        Ok(())
    }

    async fn disconnect(&self) {}

    async fn list(&self, dir: &str) -> Result<Vec<RemoteEntry>> {
        let prefix = self.prefix(dir);
        let mut list = vec![];
        let mut lister = self.op.lister_with(if prefix.is_empty() { "/" } else { &prefix }).await?;
        while let Some(e) = lister.try_next().await? {
            // The marker of the folder itself is not one of its items.
            let Some(name) = e.path().strip_prefix(&prefix).map(|n| n.trim_end_matches('/')).filter(|n| !n.is_empty()) else { continue };
            let meta = e.metadata();
            let modified = meta.last_modified().map(|t| std::time::SystemTime::from(t).into());
            list.push(RemoteEntry::new(dir, name, meta.is_dir(), meta.content_length(), modified));
        }
        Ok(list)
    }

    async fn download(&self, entry: &RemoteEntry, to: Sink<'_>) -> Result<()> {
        let mut data = self.op.reader(&self.key(&entry.path)).await?.into_bytes_stream(..).await?;
        while let Some(chunk) = data.next().await {
            tokio::io::AsyncWriteExt::write_all(to, &chunk?).await?;
        }
        Ok(())
    }

    async fn upload(&self, to: &str, mut from: Source, _: u64) -> Result<()> {
        let mut writer = self.op.writer_with(&self.key(to)).chunk(CHUNK).concurrent(4).await?;
        loop {
            let mut part = Vec::with_capacity(CHUNK);
            if let Err(e) = (&mut from).take(CHUNK as u64).read_to_end(&mut part).await {
                let _ = writer.abort().await;
                return Err(e.into());
            }
            if part.is_empty() {
                break;
            }
            if let Err(e) = writer.write(part).await {
                let _ = writer.abort().await;
                return Err(e.into());
            }
        }
        // The object only appears here, so an interrupted upload never replaces a good file.
        writer.close().await?;
        Ok(())
    }

    async fn create_dir(&self, dir: &str) -> Result<()> {
        Ok(self.op.create_dir(&self.prefix(dir)).await?)
    }

    async fn delete(&self, entry: &RemoteEntry) -> Result<()> {
        if !entry.is_dir {
            return Ok(self.op.delete(&self.key(&entry.path)).await?);
        }
        let prefix = self.prefix(&entry.path);
        let mut keys = self.keys(&prefix).await?;
        keys.push(prefix);
        futures_util::stream::iter(keys).map(Ok::<_, Error>).try_for_each_concurrent(8, async |k| Ok(self.op.delete(&k).await?)).await
    }

    async fn rename(&self, entry: &RemoteEntry, to: &str) -> Result<()> {
        if self.exists(to).await? {
            return Err(Error::Exists(path::name(to).into()));
        }
        if !entry.is_dir {
            let from = self.key(&entry.path);
            self.op.copy(&from, &self.key(to)).await?;
            return Ok(self.op.delete(&from).await?);
        }
        let (from, to) = (self.prefix(&entry.path), self.prefix(to));
        if to.starts_with(&from) {
            return Err(Error::msg("A folder cannot be moved into itself."));
        }
        let keys = self.keys(&from).await?;
        // Copy everything first: a failure never leaves the folder split between two names.
        for k in &keys {
            let target = format!("{to}{}", &k[from.len()..]);
            if k.ends_with('/') { self.op.create_dir(&target).await? } else { self.op.copy(k, &target).await.map(drop)? }
        }
        self.delete(entry).await
    }
}
