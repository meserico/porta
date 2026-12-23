//! Keeps Porta up to date from GitHub releases: finds the latest one, downloads the package of this
//! platform in the background, verifies it against the signed SHA256SUMS and records it as pending. The
//! app installs it on restart. A copy that cannot replace itself only announces the new version.
use crate::{Error, Result, paths};
use futures_util::TryStreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::AsyncWriteExt;

pub const REPOSITORY: &str = "meserico/porta";
/// The minisign key that signs the checksums of every release.
const UPDATE_KEY: &str = include_str!("../update.pub");
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Phase {
    #[default]
    Idle,
    Checking,
    Downloading,
    UpToDate,
    /// Downloaded and verified: a restart installs it.
    Ready,
    /// Newer version that Porta cannot install by itself.
    Available,
    Failed,
}

#[derive(Clone, Debug, Default)]
pub struct Status {
    pub phase: Phase,
    pub version: String,
    pub page: String,
    pub error: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Pending {
    pub version: String,
    pub package: PathBuf,
    pub sha256: String,
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
}

pub struct Updater {
    /// Whether this copy can replace itself; otherwise new versions are only announced.
    self_update: bool,
    dir: PathBuf,
    status: Mutex<Status>,
    checking: tokio::sync::Mutex<()>,
    notify: Box<dyn Fn() + Send + Sync>,
}

fn parse_version(v: &str) -> Option<(u32, u32, u32)> {
    let mut parts = v.split('.').map(|p| p.parse::<u32>());
    Some((parts.next()?.ok()?, parts.next()?.ok()?, parts.next().and_then(|p| p.ok()).unwrap_or(0)))
}

pub fn is_newer(version: &str) -> bool {
    parse_version(version) > parse_version(VERSION)
}

/// Package of this platform in a release; None where Porta cannot update itself.
fn asset_name(version: &str) -> Option<String> {
    let arch = if cfg!(target_arch = "aarch64") { "arm64" } else { "x64" };
    if cfg!(target_os = "macos") {
        Some(format!("Porta-{version}-macos-{arch}.dmg"))
    } else if cfg!(windows) {
        Some(format!("Porta-{version}-windows-x64-setup.exe"))
    } else if cfg!(target_os = "linux") {
        Some(format!("Porta-{version}-linux-{}.AppImage", std::env::consts::ARCH))
    } else {
        None
    }
}

/// Checks the signature (.minisig text) of a file with a public key (.pub text).
fn verify_signature(key: &str, data: &[u8], signature: &str) -> Result<()> {
    let invalid = |e: minisign_verify::Error| Error::msg(format!("SHA256SUMS: invalid signature ({e})"));
    let key = minisign_verify::PublicKey::decode(key.trim()).map_err(invalid)?;
    let signature = minisign_verify::Signature::decode(signature.trim()).map_err(invalid)?;
    key.verify(data, &signature, false).map_err(invalid)
}

/// Hash of a file in "hash  name" lines (sha256sum format).
fn find_sum(text: &str, name: &str) -> Option<String> {
    text.lines().find_map(|l| {
        let (hash, file) = l.trim().split_once([' ', '\t'])?;
        (hash.len() == 64 && file.trim().trim_start_matches('*') == name).then(|| hash.to_lowercase())
    })
}

fn hash_file(path: &Path) -> std::io::Result<String> {
    let mut hash = Sha256::new();
    std::io::copy(&mut std::fs::File::open(path)?, &mut hash)?;
    Ok(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

impl Updater {
    pub fn new(self_update: bool, notify: impl Fn() + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self { self_update, dir: paths::data_dir().join("updates"), status: Mutex::default(), checking: Default::default(), notify: Box::new(notify) })
    }

    pub fn status(&self) -> Status {
        self.status.lock().unwrap().clone()
    }

    fn set(&self, f: impl FnOnce(&mut Status)) {
        f(&mut self.status.lock().unwrap());
        (self.notify)();
    }

    /// Checks shortly after the start, then every six hours.
    pub async fn run(self: Arc<Self>) {
        tokio::time::sleep(Duration::from_secs(5)).await;
        loop {
            self.check().await;
            tokio::time::sleep(Duration::from_secs(6 * 3600)).await;
        }
    }

    pub async fn check(&self) {
        let Ok(_running) = self.checking.try_lock() else { return };
        if let Err(e) = self.try_check().await {
            self.set(|s| (s.phase, s.error) = (Phase::Failed, e.to_string()));
        }
    }

    async fn try_check(&self) -> Result<()> {
        if let Some(p) = self.pending() {
            self.set(|s| (s.phase, s.version) = (Phase::Ready, p.version));
            return Ok(());
        }
        self.set(|s| s.phase = Phase::Checking);
        let http = reqwest::Client::builder().user_agent(format!("Porta/{VERSION}")).connect_timeout(Duration::from_secs(30)).read_timeout(Duration::from_secs(60)).build()?;
        // PORTA_UPDATE_URL points at a test server.
        let url = std::env::var("PORTA_UPDATE_URL").unwrap_or_else(|_| format!("https://api.github.com/repos/{REPOSITORY}/releases/latest"));
        let resp = http.get(url).header("Accept", "application/vnd.github+json").send().await?;
        // GitHub answers 404 while a repository has no published release (or is private).
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            self.set(|s| s.phase = Phase::UpToDate);
            return Ok(());
        }
        let release: Release = resp.error_for_status()?.json().await?;
        let version = release.tag_name.trim_start_matches(['v', 'V']).to_string();
        if release.draft || release.prerelease || !is_newer(&version) {
            self.set(|s| s.phase = Phase::UpToDate);
            return Ok(());
        }
        self.set(|s| (s.version, s.page) = (version.clone(), release.html_url.clone().unwrap_or_default()));
        let Some(name) = asset_name(&version).filter(|_| self.self_update) else {
            self.set(|s| s.phase = Phase::Available);
            return Ok(());
        };
        let link = |n: &str| release.assets.iter().find(|a| a.name == n).map(|a| a.browser_download_url.clone()).ok_or_else(|| Error::msg(format!("{n} is missing from the release")));
        let (package, sums, signature) = (link(&name)?, link("SHA256SUMS")?, link("SHA256SUMS.minisig")?);
        self.set(|s| s.phase = Phase::Downloading);
        let sums = http.get(sums).send().await?.error_for_status()?.text().await?;
        let signature = http.get(signature).send().await?.error_for_status()?.text().await?;
        verify_signature(UPDATE_KEY, sums.as_bytes(), &signature)?;
        let sha256 = find_sum(&sums, &name).ok_or_else(|| Error::msg(format!("SHA256SUMS has no entry for {name}")))?;

        std::fs::create_dir_all(&self.dir)?;
        let (target, partial) = (self.dir.join(&name), self.dir.join(format!("{name}.part")));
        let mut file = tokio::fs::File::create(&partial).await?;
        let mut data = http.get(package).send().await?.error_for_status()?.bytes_stream();
        let mut hash = Sha256::new();
        while let Some(chunk) = data.try_next().await? {
            hash.update(&chunk);
            file.write_all(&chunk).await?;
        }
        file.flush().await?;
        drop(file);
        if hash.finalize().iter().map(|b| format!("{b:02x}")).collect::<String>() != sha256 {
            let _ = std::fs::remove_file(&partial);
            return Err(Error::msg(format!("{name}: checksum mismatch")));
        }
        std::fs::rename(&partial, &target)?;
        std::fs::write(self.dir.join("pending.json"), serde_json::to_vec(&Pending { version, package: target, sha256 })?)?;
        self.set(|s| s.phase = Phase::Ready);
        Ok(())
    }

    /// The downloaded update, if it is still newer than this build and its file is intact.
    pub fn pending(&self) -> Option<Pending> {
        let record = std::fs::read(self.dir.join("pending.json")).ok()?;
        let valid = serde_json::from_slice::<Pending>(&record)
            .ok()
            .filter(|p| is_newer(&p.version) && p.package.parent() == Some(&self.dir) && hash_file(&p.package).is_ok_and(|h| h == p.sha256));
        if valid.is_none() {
            self.clear();
        }
        valid
    }

    /// Removes the downloaded packages, once installed or no longer valid.
    pub fn clear(&self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_and_sums() {
        assert!(is_newer("999.0.0") && !is_newer(VERSION) && !is_newer("1.0.3") && !is_newer("rubbish"));
        let hash = "A".repeat(64);
        assert_eq!(find_sum(&format!("{hash}  a.dmg\n{hash} *b.exe\n"), "b.exe"), Some("a".repeat(64)));
        assert_eq!(find_sum("abc  a.dmg", "a.dmg"), None);
    }

    #[test]
    fn only_signed_checksums_are_trusted() {
        let (key, signature) = (include_str!("../tests/fixtures/update/test.pub"), include_str!("../tests/fixtures/update/SHA256SUMS.minisig"));
        let sums = include_bytes!("../tests/fixtures/update/SHA256SUMS");
        verify_signature(key, sums, signature).unwrap();
        assert!(verify_signature(key, &sums[1..], signature).is_err());
        assert!(verify_signature(key, sums, "").is_err());
        let other_key = verify_signature(UPDATE_KEY, sums, signature).unwrap_err().to_string();
        assert!(other_key.contains("invalid signature"), "{other_key}");
        minisign_verify::PublicKey::decode(UPDATE_KEY.trim()).unwrap();
    }
}
