//! SSH host keys the user has trusted: Porta's own list first, then ~/.ssh/known_hosts.
use crate::{Result, paths};
use russh::keys::{HashAlg, PublicKey};
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Debug, PartialEq, Eq)]
pub enum Trust {
    Trusted,
    Unknown,
    Changed,
}

fn file() -> PathBuf {
    paths::data_dir().join("known_hosts.json")
}

fn load() -> BTreeMap<String, String> {
    std::fs::read(file()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

pub fn fingerprint(key: &PublicKey) -> String {
    key.fingerprint(HashAlg::Sha256).to_string()
}

pub fn check(host: &str, port: u16, key: &PublicKey) -> Trust {
    if let Some(known) = load().get(&format!("{host}:{port}")) {
        return if *known == fingerprint(key) { Trust::Trusted } else { Trust::Changed };
    }
    match russh::keys::check_known_hosts(host, port, key) {
        Ok(true) => Trust::Trusted,
        Ok(false) => Trust::Unknown,
        Err(russh::keys::Error::KeyChanged { .. }) => Trust::Changed,
        Err(_) => Trust::Unknown,
    }
}

pub fn trust(host: &str, port: u16, fingerprint: &str) -> Result<()> {
    let mut all = load();
    all.insert(format!("{host}:{port}"), fingerprint.to_string());
    paths::write_private(&file(), &serde_json::to_vec_pretty(&all)?)?;
    Ok(())
}
