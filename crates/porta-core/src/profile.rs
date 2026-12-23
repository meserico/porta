//! Saved connections, stored as JSON with encrypted secrets in the format of the .NET versions.
use crate::security::SecretProtector;
use crate::{Error, Result, paths};
use chrono::{DateTime, FixedOffset};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum Protocol {
    #[default]
    Ftp,
    FtpTls,
    Sftp,
    WebDav,
    Smb,
    AmazonS3,
    GoogleCloudStorage,
    AzureBlob,
    GoogleDrive,
    OneDrive,
    Dropbox,
    Nextcloud,
    OwnCloud,
}

/// Fields that do not apply to a protocol are left empty; [`crate::providers`] tells which ones do.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct Profile {
    pub id: Uuid,
    pub name: String,
    pub protocol: Protocol,
    pub host: String,
    pub port: u16,
    pub username: String,
    #[serde(skip)]
    pub password: String,
    pub root_path: String,
    /// SMB share, S3/GCS bucket, Azure container.
    pub bucket: String,
    pub region: String,
    /// Custom endpoint (S3-compatible storage, WebDAV URL, Azure connection string).
    pub endpoint: String,
    pub domain: String,
    /// SFTP private key path; GCS service-account JSON path.
    pub key_file: String,
    pub client_id: String,
    #[serde(skip)]
    pub client_secret: String,
    #[serde(skip)]
    pub refresh_token: String,
    pub accept_any_certificate: bool,
    pub encryption_enabled: bool,
    #[serde(skip)]
    pub encryption_passphrase: String,
    pub last_used: Option<DateTime<FixedOffset>>,
    #[serde(rename = "secrets")]
    pub protected_secrets: Option<String>,
}

impl Default for Profile {
    fn default() -> Self {
        Profile {
            id: Uuid::new_v4(),
            name: String::new(),
            protocol: Protocol::Ftp,
            host: String::new(),
            port: 0,
            username: String::new(),
            password: String::new(),
            root_path: "/".into(),
            bucket: String::new(),
            region: String::new(),
            endpoint: String::new(),
            domain: String::new(),
            key_file: String::new(),
            client_id: String::new(),
            client_secret: String::new(),
            refresh_token: String::new(),
            accept_any_certificate: false,
            encryption_enabled: false,
            encryption_passphrase: String::new(),
            last_used: None,
            protected_secrets: None,
        }
    }
}

#[derive(Serialize, Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct Secrets {
    password: String,
    client_secret: String,
    refresh_token: String,
    encryption_passphrase: String,
}

pub struct ProfileStore {
    file: PathBuf,
    protector: SecretProtector,
    profiles: Vec<Profile>,
    /// Profiles whose secrets could not be decrypted keep their original ciphertext untouched.
    undecryptable: HashSet<Uuid>,
    read_only: bool,
    /// Set when the stored list could not be loaded.
    pub load_error: Option<String>,
}

impl ProfileStore {
    pub fn open_default() -> Result<Self> {
        Self::open(paths::data_dir())
    }

    pub fn open(dir: &Path) -> Result<Self> {
        let mut store = ProfileStore {
            file: dir.join("connections.json"),
            protector: SecretProtector::open(&dir.join(".secret.key"))?,
            profiles: vec![],
            undecryptable: HashSet::new(),
            read_only: false,
            load_error: None,
        };
        store.load();
        Ok(store)
    }

    pub fn profiles(&self) -> &[Profile] {
        &self.profiles
    }

    pub fn get(&self, id: Uuid) -> Option<&Profile> {
        self.profiles.iter().find(|p| p.id == id)
    }

    fn load(&mut self) {
        if !self.file.exists() {
            return;
        }
        let parsed = std::fs::read(&self.file).map_err(Error::from).and_then(|b| {
            let b = b.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&b);
            Ok(serde_json::from_slice::<Vec<Profile>>(b)?)
        });
        match parsed {
            Ok(list) => {
                for mut p in list {
                    if let Some(s) = p.protected_secrets.as_deref().filter(|s| !s.is_empty()) {
                        let secrets = self.protector.unprotect(s).ok().and_then(|t| serde_json::from_str::<Secrets>(&t).ok());
                        match secrets {
                            Some(s) => {
                                p.password = s.password;
                                p.client_secret = s.client_secret;
                                p.refresh_token = s.refresh_token;
                                p.encryption_passphrase = s.encryption_passphrase;
                            }
                            None => {
                                self.undecryptable.insert(p.id);
                            }
                        }
                    }
                    self.profiles.push(p);
                }
            }
            Err(e) => {
                // Keep the unreadable file aside instead of overwriting it on the next save.
                self.load_error = Some(e.to_string());
                let mut aside = self.file.clone().into_os_string();
                aside.push(format!(".corrupt-{}", chrono::Local::now().format("%Y%m%d%H%M%S")));
                self.read_only = std::fs::copy(&self.file, aside).is_err();
            }
        }
    }

    pub fn save(&mut self, profile: Profile) -> Result<()> {
        match self.profiles.iter_mut().find(|p| p.id == profile.id) {
            Some(p) => *p = profile,
            None => self.profiles.push(profile),
        }
        self.persist()
    }

    pub fn remove(&mut self, id: Uuid) -> Result<()> {
        self.profiles.retain(|p| p.id != id);
        self.persist()
    }

    pub fn set_refresh_token(&mut self, id: Uuid, token: String) -> Result<()> {
        if let Some(p) = self.profiles.iter_mut().find(|p| p.id == id) {
            p.refresh_token = token;
        }
        self.persist()
    }

    pub fn persist(&mut self) -> Result<()> {
        if self.read_only {
            let why = self.load_error.as_deref().unwrap_or_default();
            return Err(Error::msg(format!("The connection list could not be loaded and is read-only: {why}")));
        }
        for p in &mut self.profiles {
            let has_secrets = [&p.password, &p.client_secret, &p.refresh_token, &p.encryption_passphrase].iter().any(|s| !s.is_empty());
            if self.undecryptable.contains(&p.id) && !has_secrets {
                continue;
            }
            self.undecryptable.remove(&p.id);
            let secrets = Secrets {
                password: p.password.clone(),
                client_secret: p.client_secret.clone(),
                refresh_token: p.refresh_token.clone(),
                encryption_passphrase: p.encryption_passphrase.clone(),
            };
            p.protected_secrets = Some(self.protector.protect(&serde_json::to_string(&secrets)?));
        }
        paths::write_private(&self.file, &serde_json::to_vec_pretty(&self.profiles)?)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_survive_a_missing_key() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = ProfileStore::open(dir.path()).unwrap();
        store.save(Profile { host: "h".into(), password: "secret".into(), ..Default::default() }).unwrap();
        let file = dir.path().join("connections.json");
        let original = std::fs::read_to_string(&file).unwrap();
        assert!(!original.contains("secret\""));
        assert_eq!(ProfileStore::open(dir.path()).unwrap().profiles()[0].password, "secret");

        std::fs::write(dir.path().join(".secret.key"), [7u8; 32]).unwrap();
        ProfileStore::open(dir.path()).unwrap().persist().unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), original);
    }

    #[test]
    fn unreadable_list_is_kept_aside() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("connections.json"), "{oops").unwrap();
        let store = ProfileStore::open(dir.path()).unwrap();
        assert!(store.load_error.is_some());
        assert!(std::fs::read_dir(dir.path()).unwrap().any(|f| f.unwrap().file_name().to_string_lossy().contains(".corrupt-")));
    }
}
