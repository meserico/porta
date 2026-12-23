//! The supported protocols: names, colours, the fields each one needs and how to open it.
use crate::fs::{self, RemoteFs};
use crate::profile::{Profile, Protocol};
use crate::security::{EncryptedFs, StreamCipher};
use crate::{Error, Result, demo};
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Field {
    Host,
    Port,
    Username,
    Password,
    RootPath,
    Bucket,
    Region,
    Endpoint,
    Domain,
    KeyFile,
    ClientId,
    ClientSecret,
    AcceptAnyCertificate,
}
use Field::*;

pub struct Provider {
    pub protocol: Protocol,
    pub name: &'static str,
    pub badge: &'static str,
    pub accent: u32,
    pub default_port: u16,
    pub fields: &'static [Field],
    /// Protocol-specific names of generic fields (e.g. "Username" → "Access key").
    labels: &'static [(Field, &'static str)],
}

impl Provider {
    pub fn has(&self, f: Field) -> bool {
        self.fields.contains(&f)
    }

    pub fn label_key(&self, f: Field) -> String {
        match self.labels.iter().find(|l| l.0 == f) {
            Some(l) => l.1.to_string(),
            None => format!("Field.{f:?}"),
        }
    }

    pub fn is_oauth(&self) -> bool {
        self.has(ClientId)
    }
}

const fn p(protocol: Protocol, name: &'static str, badge: &'static str, accent: u32, default_port: u16, fields: &'static [Field], labels: &'static [(Field, &'static str)]) -> Provider {
    Provider { protocol, name, badge, accent, default_port, fields, labels }
}

const NEXTCLOUD: (&[Field], &[(Field, &str)]) =
    (&[Endpoint, Username, Password, RootPath, AcceptAnyCertificate], &[(Endpoint, "Field.ServerUrl"), (Password, "Field.AppPassword")]);
const OAUTH: &[Field] = &[ClientId, ClientSecret, RootPath];

#[rustfmt::skip]
pub static ALL: [Provider; 13] = [
    p(Protocol::Ftp, "FTP", "FTP", 0x4F8CFF, 21, &[Host, Port, Username, Password, RootPath], &[]),
    p(Protocol::FtpTls, "FTP-TLS (FTPS)", "FTPS", 0x2E6BE6, 21, &[Host, Port, Username, Password, RootPath, AcceptAnyCertificate], &[]),
    p(Protocol::Sftp, "SFTP", "SSH", 0x16B39A, 22, &[Host, Port, Username, Password, RootPath, KeyFile], &[(KeyFile, "Field.PrivateKey")]),
    p(Protocol::WebDav, "WebDAV", "DAV", 0xF59E0B, 443, &[Endpoint, Username, Password, RootPath, AcceptAnyCertificate], &[(Endpoint, "Field.Url")]),
    p(Protocol::Smb, "SMB / CIFS", "SMB", 0x8B5CF6, 445, &[Host, Username, Password, Domain, Bucket, RootPath], &[(Bucket, "Field.Share")]),
    p(Protocol::AmazonS3, "Amazon S3", "S3", 0xFF9900, 0, &[Username, Password, Bucket, Region, Endpoint, RootPath],
      &[(Username, "Field.AccessKey"), (Password, "Field.SecretKey"), (Endpoint, "Field.CustomEndpoint")]),
    p(Protocol::GoogleCloudStorage, "Google Cloud Storage", "GCS", 0x4285F4, 0, &[KeyFile, Bucket, RootPath], &[(KeyFile, "Field.ServiceAccount")]),
    p(Protocol::AzureBlob, "Microsoft Azure Blob", "AZ", 0x0078D4, 0, &[Username, Password, Bucket, Endpoint, RootPath],
      &[(Username, "Field.AccountName"), (Password, "Field.AccountKey"), (Bucket, "Field.Container"), (Endpoint, "Field.ConnectionString")]),
    p(Protocol::GoogleDrive, "Google Drive", "GD", 0x0F9D58, 0, OAUTH, &[]),
    p(Protocol::OneDrive, "Microsoft OneDrive", "OD", 0x0364B8, 0, OAUTH, &[]),
    p(Protocol::Dropbox, "Dropbox", "DB", 0x0061FF, 0, OAUTH, &[(ClientId, "Field.AppKey"), (ClientSecret, "Field.AppSecret")]),
    p(Protocol::Nextcloud, "Nextcloud", "NC", 0x0082C9, 0, NEXTCLOUD.0, NEXTCLOUD.1),
    p(Protocol::OwnCloud, "ownCloud", "OC", 0x041E42, 0, NEXTCLOUD.0, NEXTCLOUD.1),
];

pub fn get(protocol: Protocol) -> &'static Provider {
    ALL.iter().find(|p| p.protocol == protocol).expect("every protocol is listed")
}

/// Creates the file system of a profile, wrapped in encryption when the profile asks for it.
pub fn open(profile: &Profile) -> Result<Arc<dyn RemoteFs>> {
    if demo::is_enabled() {
        return Ok(Arc::new(demo::DemoFs::new(profile)));
    }
    let p = profile.clone();
    let inner: Arc<dyn RemoteFs> = match profile.protocol {
        Protocol::Ftp => Arc::new(fs::ftp::FtpFs::new(p, false)),
        Protocol::FtpTls => Arc::new(fs::ftp::FtpFs::new(p, true)),
        Protocol::Sftp => Arc::new(fs::sftp::SftpFs::new(p)),
        Protocol::WebDav => Arc::new(fs::webdav::WebDavFs::new(p, false)?),
        Protocol::Nextcloud | Protocol::OwnCloud => Arc::new(fs::webdav::WebDavFs::new(p, true)?),
        Protocol::Smb => Arc::new(fs::smb::SmbFs::new(p)),
        Protocol::AmazonS3 | Protocol::GoogleCloudStorage | Protocol::AzureBlob => Arc::new(fs::object::ObjectFs::new(p)?),
        Protocol::GoogleDrive => Arc::new(fs::gdrive::GoogleDriveFs::new(p)),
        Protocol::OneDrive => Arc::new(fs::onedrive::OneDriveFs::new(p)),
        Protocol::Dropbox => Arc::new(fs::dropbox::DropboxFs::new(p)),
    };
    if !profile.encryption_enabled {
        return Ok(inner);
    }
    // Never fall back to plain uploads when the passphrase is missing.
    if profile.encryption_passphrase.is_empty() {
        return Err(Error::msg("Client-side encryption is enabled but no passphrase is stored for this connection. Edit the connection and enter it again."));
    }
    Ok(Arc::new(EncryptedFs { inner, cipher: StreamCipher::new(&profile.encryption_passphrase) }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encryption_without_passphrase_is_refused() {
        let p = Profile { protocol: Protocol::Sftp, host: "h".into(), encryption_enabled: true, ..Default::default() };
        assert!(open(&p).is_err());
    }
}
