//! SFTP over SSH, with password, keyboard-interactive and private-key authentication.
use super::{RemoteEntry, RemoteFs, Root, Sink, Source, path};
use crate::known_hosts::{self, Trust};
use crate::profile::Profile;
use crate::{Error, Result};
use async_trait::async_trait;
use russh::client::{self, Handle, KeyboardInteractiveAuthResponse};
use russh::keys::{PrivateKeyWithHashAlg, PublicKeyOrCertificate, load_secret_key};
use russh_sftp::client::SftpSession;
use russh_sftp::protocol::OpenFlags;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::sync::RwLock;

pub struct SftpFs {
    profile: Profile,
    root: Root,
    session: RwLock<Option<Session>>,
}

struct Session {
    sftp: Arc<SftpSession>,
    ssh: Handle<HostCheck>,
}

struct HostCheck {
    host: String,
    port: u16,
}

impl client::Handler for HostCheck {
    type Error = Error;

    async fn check_server_key(&mut self, key: &PublicKeyOrCertificate) -> Result<bool> {
        let key = key.public_key();
        match known_hosts::check(&self.host, self.port, &key) {
            Trust::Trusted => Ok(true),
            trust => Err(Error::HostKey {
                host: self.host.clone(),
                port: self.port,
                fingerprint: known_hosts::fingerprint(&key),
                changed: trust == Trust::Changed,
            }),
        }
    }
}

impl SftpFs {
    pub fn new(profile: Profile) -> Self {
        Self { root: Root::new(&profile.root_path), profile, session: RwLock::new(None) }
    }

    async fn sftp(&self) -> Result<Arc<SftpSession>> {
        self.session.read().await.as_ref().map(|s| s.sftp.clone()).ok_or_else(|| Error::msg("Not connected."))
    }

    async fn authenticate(&self, ssh: &mut Handle<HostCheck>) -> Result<bool> {
        let p = &self.profile;
        if !p.key_file.trim().is_empty() {
            let secret = Some(p.password.as_str()).filter(|s| !s.is_empty());
            // A key without passphrase must not fail because a password is set too.
            let key = load_secret_key(p.key_file.trim(), secret).or_else(|e| load_secret_key(p.key_file.trim(), None).map_err(|_| e))?;
            let hash = ssh.best_supported_rsa_hash().await?.flatten();
            if ssh.authenticate_publickey(&p.username, PrivateKeyWithHashAlg::new(Arc::new(key), hash)).await?.success() {
                return Ok(true);
            }
        }
        if p.password.is_empty() {
            return Ok(ssh.authenticate_none(&p.username).await?.success());
        }
        if ssh.authenticate_password(&p.username, &p.password).await?.success() {
            return Ok(true);
        }
        // Servers with PAM often offer only this variant of password login.
        let mut answer = ssh.authenticate_keyboard_interactive_start(&p.username, None).await?;
        for _ in 0..5 {
            answer = match answer {
                KeyboardInteractiveAuthResponse::Success => return Ok(true),
                KeyboardInteractiveAuthResponse::Failure { .. } => return Ok(false),
                KeyboardInteractiveAuthResponse::InfoRequest { prompts, .. } => {
                    ssh.authenticate_keyboard_interactive_respond(prompts.iter().map(|_| p.password.clone()).collect()).await?
                }
            };
        }
        Ok(false)
    }

    async fn delete_dir(&self, sftp: &SftpSession, remote: String) -> Result<()> {
        for e in sftp.read_dir(remote.as_str()).await? {
            let name = e.file_name().to_string();
            if name == "." || name == ".." {
                continue;
            }
            let child = path::join(&remote, &name);
            // Links to folders are not followed: the link itself is deleted.
            if e.metadata().is_dir() {
                Box::pin(self.delete_dir(sftp, child)).await?;
            } else {
                sftp.remove_file(child).await?;
            }
        }
        Ok(sftp.remove_dir(remote).await?)
    }
}

#[async_trait]
impl RemoteFs for SftpFs {
    async fn connect(&self) -> Result<()> {
        let p = &self.profile;
        let port = if p.port > 0 { p.port } else { 22 };
        let mut config = client::Config::default();
        config.keepalive_interval = Some(Duration::from_secs(30));
        config.nodelay = true;
        let check = HostCheck { host: p.host.clone(), port };
        let connect = async {
            let mut ssh = client::connect(Arc::new(config), (p.host.as_str(), port), check).await?;
            if !self.authenticate(&mut ssh).await? {
                return Err(Error::msg("Permission denied: the server rejected the credentials."));
            }
            let channel = ssh.channel_open_session().await?;
            channel.request_subsystem(true, "sftp").await?;
            let sftp = SftpSession::new(channel.into_stream()).await?;
            sftp.set_timeout(60);
            Ok(Session { sftp: Arc::new(sftp), ssh })
        };
        let session = tokio::time::timeout(Duration::from_secs(60), connect).await.map_err(|_| Error::msg("Connection timed out"))??;
        *self.session.write().await = Some(session);
        Ok(())
    }

    async fn disconnect(&self) {
        if let Some(s) = self.session.write().await.take() {
            let _ = s.sftp.close().await;
            let _ = s.ssh.disconnect(russh::Disconnect::ByApplication, "", "").await;
        }
    }

    async fn list(&self, dir: &str) -> Result<Vec<RemoteEntry>> {
        let sftp = self.sftp().await?;
        let mut list = vec![];
        for e in sftp.read_dir(self.root.remote(dir)).await? {
            let name = e.file_name().to_string();
            let mut meta = e.metadata();
            if meta.is_symlink() {
                // Show what the link points to; a broken link is listed as a file.
                if let Ok(target) = sftp.metadata(self.root.remote(&path::join(dir, &name))).await {
                    meta = target;
                }
            } else if !meta.is_dir() && !meta.is_regular() {
                continue;
            }
            let modified = meta.mtime.and_then(|t| chrono::DateTime::from_timestamp(t as i64, 0));
            list.push(RemoteEntry::new(dir, &name, meta.is_dir(), meta.size.unwrap_or(0), modified));
        }
        Ok(list)
    }

    async fn download(&self, entry: &RemoteEntry, to: Sink<'_>) -> Result<()> {
        let mut file = self.sftp().await?.open(self.root.remote(&entry.path)).await?;
        tokio::io::copy_buf(&mut tokio::io::BufReader::with_capacity(1 << 18, &mut file), to).await?;
        Ok(())
    }

    async fn upload(&self, to: &str, from: Source, _: u64) -> Result<()> {
        let flags = OpenFlags::CREATE | OpenFlags::TRUNCATE | OpenFlags::WRITE;
        let mut file = self.sftp().await?.open_with_flags(self.root.remote(to), flags).await?;
        tokio::io::copy_buf(&mut tokio::io::BufReader::with_capacity(1 << 18, from), &mut file).await?;
        file.flush().await?;
        file.shutdown().await?;
        Ok(())
    }

    async fn create_dir(&self, dir: &str) -> Result<()> {
        Ok(self.sftp().await?.create_dir(self.root.remote(dir)).await?)
    }

    async fn delete(&self, entry: &RemoteEntry) -> Result<()> {
        let sftp = self.sftp().await?;
        let remote = self.root.remote(&entry.path);
        if entry.is_dir && !sftp.symlink_metadata(remote.as_str()).await?.is_symlink() {
            self.delete_dir(&sftp, remote).await
        } else {
            Ok(sftp.remove_file(remote).await?)
        }
    }

    async fn rename(&self, entry: &RemoteEntry, to: &str) -> Result<()> {
        let sftp = self.sftp().await?;
        let target = self.root.remote(to);
        if sftp.symlink_metadata(target.as_str()).await.is_ok() {
            return Err(Error::Exists(path::name(to).into()));
        }
        Ok(sftp.rename(self.root.remote(&entry.path), target).await?)
    }
}
