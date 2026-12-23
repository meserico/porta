//! Data written by the .NET versions (1.x) of Porta must stay readable, and the other way round.
use porta_core::profile::{ProfileStore, Protocol};
use porta_core::security::StreamCipher;

#[test]
fn reads_saved_connections() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(".secret.key"), include_bytes!("fixtures/secret.key")).unwrap();
    std::fs::write(dir.path().join("connections.json"), include_bytes!("fixtures/connections.json")).unwrap();
    let mut store = ProfileStore::open(dir.path()).unwrap();
    assert!(store.load_error.is_none());
    let p = store.profiles()[0].clone();
    assert_eq!((p.name.as_str(), p.protocol, p.host.as_str(), p.port), ("Càffè", Protocol::Sftp, "example.com", 2222));
    assert_eq!((p.username.as_str(), p.password.as_str(), p.refresh_token.as_str()), ("user", "pässword", "token"));
    assert_eq!((p.encryption_enabled, p.encryption_passphrase.as_str(), p.root_path.as_str()), (true, "correct horse", "/data"));
    assert_eq!(p.last_used.unwrap().to_rfc3339(), "2026-11-05T10:20:30+01:00");

    // The rewritten file has exactly the properties the .NET version knows.
    store.persist().unwrap();
    let keys = |b: &[u8]| serde_json::from_slice::<serde_json::Value>(b).unwrap()[0].as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    let mut old = keys(include_bytes!("fixtures/connections.json"));
    let mut new = keys(&std::fs::read(dir.path().join("connections.json")).unwrap());
    old.sort();
    new.sort();
    assert_eq!(old, new);
}

#[tokio::test]
async fn decrypts_files() {
    let mut out = vec![];
    StreamCipher::new("correct horse").decrypt(&mut &include_bytes!("fixtures/sample.bin.porta")[..], &mut out).await.unwrap();
    assert_eq!(out, (0..150_000).map(|i| (i * 31 % 251) as u8).collect::<Vec<_>>());
}
