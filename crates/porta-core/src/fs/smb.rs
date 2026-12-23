//! SMB 2/3 shares.
use super::{RemoteEntry, RemoteFs, Root, Sink, Source};
use crate::profile::Profile;
use crate::{Error, Result};
use async_trait::async_trait;
use smb2::{ClientConfig, SmbClient, Tree};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{Mutex, MutexGuard};

pub struct SmbFs {
    profile: Profile,
    root: Root,
    /// Held only while a request is prepared: transfers then run on their own handle.
    share: Mutex<Option<(SmbClient, Tree)>>,
}

impl SmbFs {
    pub fn new(profile: Profile) -> Self {
        Self { root: Root::new(&profile.root_path), profile, share: Mutex::new(None) }
    }

    fn path(&self, logical: &str) -> String {
        self.root.remote(logical).trim_matches('/').to_string()
    }

    async fn share(&self) -> Result<tokio::sync::MappedMutexGuard<'_, (SmbClient, Tree)>> {
        MutexGuard::try_map(self.share.lock().await, Option::as_mut).map_err(|_| Error::msg("Not connected."))
    }
}

#[async_trait]
impl RemoteFs for SmbFs {
    async fn connect(&self) -> Result<()> {
        let p = &self.profile;
        let share = p.bucket.trim_matches(['\\', '/', ' ']);
        if share.is_empty() {
            return Err(Error::msg("SMB: share name is required"));
        }
        let config = ClientConfig {
            addr: format!("{}:{}", p.host, if p.port > 0 { p.port } else { 445 }),
            timeout: Duration::from_secs(30),
            username: p.username.clone(),
            password: p.password.clone(),
            domain: p.domain.clone(),
            auto_reconnect: true,
            dfs_enabled: true,
            ..Default::default()
        };
        let mut client = SmbClient::connect(config).await?;
        let tree = client.connect_share(share).await?;
        *self.share.lock().await = Some((client, tree));
        Ok(())
    }

    async fn disconnect(&self) {
        if let Some((mut client, tree)) = self.share.lock().await.take() {
            let _ = client.disconnect_share(&tree).await;
        }
    }

    async fn list(&self, dir: &str) -> Result<Vec<RemoteEntry>> {
        let mut share = self.share().await?;
        let (client, tree) = &mut *share;
        let items = client.list_directory(tree, &self.path(dir)).await?;
        let own = |name: &str| name == "." || name == "..";
        Ok(items.iter().filter(|e| !own(&e.name)).map(|e| RemoteEntry::new(dir, &e.name, e.is_directory, e.size, e.modified.to_system_time().map(Into::into))).collect())
    }

    async fn download(&self, entry: &RemoteEntry, to: Sink<'_>) -> Result<()> {
        let mut file = {
            let mut share = self.share().await?;
            let (client, tree) = &mut *share;
            client.open_file_download(tree, &self.path(&entry.path)).await?
        };
        while let Some(chunk) = file.next_chunk().await {
            to.write_all(&chunk?).await?;
        }
        Ok(())
    }

    async fn upload(&self, to: &str, mut from: Source, _: u64) -> Result<()> {
        let mut file = {
            let mut share = self.share().await?;
            let (client, tree) = &mut *share;
            client.create_file_writer(tree, &self.path(to)).await?
        };
        let mut buf = vec![0; 1 << 20];
        loop {
            match from.read(&mut buf).await {
                Ok(0) => break,
                Ok(n) => file.write_chunk(&buf[..n]).await?,
                Err(e) => {
                    let _ = file.abort().await;
                    return Err(e.into());
                }
            }
        }
        file.finish().await?;
        Ok(())
    }

    async fn create_dir(&self, dir: &str) -> Result<()> {
        let mut share = self.share().await?;
        let (client, tree) = &mut *share;
        Ok(client.create_directory(tree, &self.path(dir)).await?)
    }

    async fn delete(&self, entry: &RemoteEntry) -> Result<()> {
        let mut share = self.share().await?;
        let (client, tree) = &mut *share;
        // Depth first, without following junctions and symbolic links.
        let mut pending = vec![(self.path(&entry.path), entry.is_dir, false)];
        if client.stat(tree, &pending[0].0).await?.is_link() {
            return Ok(client.delete_link(tree, &pending[0].0).await?);
        }
        while let Some((path, is_dir, emptied)) = pending.pop() {
            if !is_dir {
                client.delete_file(tree, &path).await?;
            } else if emptied {
                client.delete_directory(tree, &path).await?;
            } else {
                let children = client.list_directory(tree, &path).await?;
                pending.push((path.clone(), true, true));
                for c in children.iter().filter(|c| c.name != "." && c.name != "..") {
                    let child = format!("{path}/{}", c.name);
                    if c.is_link() {
                        client.delete_link(tree, &child).await?;
                    } else {
                        pending.push((child, c.is_directory, false));
                    }
                }
            }
        }
        Ok(())
    }

    async fn rename(&self, entry: &RemoteEntry, to: &str) -> Result<()> {
        let mut share = self.share().await?;
        let (client, tree) = &mut *share;
        Ok(client.rename(tree, &self.path(&entry.path), &self.path(to)).await?)
    }
}
