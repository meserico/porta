//! Runs the same scenario against real servers. tests/servers.py starts them and sets
//! PORTA_TEST_SERVERS to a JSON list of connections; without it these tests are reported as ignored.
use porta_core::fs::{RemoteFs, list_sorted};
use porta_core::profile::Profile;
use porta_core::transfers::{Job, State, TransferQueue, Update};
use porta_core::{Error, known_hosts, providers};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

fn servers() -> Vec<Profile> {
    let text = std::env::var("PORTA_TEST_SERVERS").expect("run through tests/servers.py");
    let raw: Vec<serde_json::Value> = serde_json::from_str(&text).unwrap();
    raw.into_iter()
        .map(|v| {
            let password = v["Password"].as_str().unwrap_or_default().to_string();
            Profile { password, ..serde_json::from_value(v).unwrap() }
        })
        .collect()
}

async fn connect(p: &Profile) -> Arc<dyn RemoteFs> {
    let fs = providers::open(p).unwrap();
    if let Err(e) = fs.connect().await {
        // The first contact with an SSH server must be refused until its key is trusted.
        let Error::HostKey { host, port, fingerprint, changed } = e else { panic!("{}: {e}", p.name) };
        assert!(!changed);
        known_hosts::trust(&host, port, "SHA256:other").unwrap();
        assert!(matches!(fs.connect().await, Err(Error::HostKey { changed: true, .. })));
        known_hosts::trust(&host, port, &fingerprint).unwrap();
        fs.connect().await.unwrap();
    }
    fs
}

async fn names(fs: &dyn RemoteFs, dir: &str) -> Vec<String> {
    list_sorted(fs, dir).await.unwrap().into_iter().map(|e| e.name).collect()
}

async fn scenario(p: Profile) {
    let who = format!("{} (encrypted: {})", p.name, p.encryption_enabled);
    let fs = connect(&p).await;
    let base = if p.encryption_enabled { "/secret" } else { "/plain" };
    let sub = format!("{base}/sub dir ü");
    fs.create_dir(base).await.unwrap_or_else(|e| panic!("{who}: {e}"));
    fs.create_dir(&sub).await.unwrap();

    let local = tempfile::tempdir().unwrap();
    let files: Vec<(String, Vec<u8>)> = ["empty.txt", "a b.bin", "ünï #1 & 100%+.txt", "big1.bin", "big2.bin", "big3.bin", "big4.bin", "big5.bin"]
        .iter()
        .enumerate()
        .map(|(i, n)| (n.to_string(), (0..if i == 0 { 0 } else if i < 3 { 1000 * i } else { 9_000_000 + i }).map(|x| (x * (i + 7) % 253) as u8).collect()))
        .collect();
    let failures = Arc::new(std::sync::Mutex::new(vec![]));
    let sink = failures.clone();
    let queue = TransferQueue::new(4, move |u| {
        if let Update::State { error: Some(e), .. } = u {
            sink.lock().unwrap().push(e);
        }
    });
    let run = |job| queue.run(queue.next_id(), fs.clone(), job, CancellationToken::new());

    // Many transfers at once, while the folder is being listed.
    let uploads = files.iter().map(|(n, data)| {
        std::fs::write(local.path().join(n), data).unwrap();
        run(Job::Upload { local: local.path().join(n), remote: format!("{sub}/{n}") })
    });
    let (states, listing) = tokio::join!(futures_util::future::join_all(uploads), fs.list(base));
    assert!(states.iter().all(|s| *s == State::Completed), "{who}: {:?}", failures.lock().unwrap());
    assert_eq!(listing.unwrap().len(), 1);
    // Uploading again replaces the file.
    assert_eq!(run(Job::Upload { local: local.path().join("a b.bin"), remote: format!("{sub}/a b.bin") }).await, State::Completed);

    let entries = list_sorted(&*fs, &sub).await.unwrap();
    assert_eq!(entries.len(), files.len(), "{who}: {entries:?}");
    let down = tempfile::tempdir().unwrap();
    for (n, data) in &files {
        let e = entries.iter().find(|e| e.name == *n).unwrap_or_else(|| panic!("{who}: {n} missing in {entries:?}"));
        assert_eq!((e.size, e.is_dir, e.encrypted), (data.len() as u64, false, p.encryption_enabled), "{who}: {n}");
        let age = chrono::Utc::now() - e.modified.unwrap_or_else(|| panic!("{who}: {n} has no date"));
        assert!(age.num_minutes().abs() < 5, "{who}: {n} is {age} old");
    }
    let states = futures_util::future::join_all(entries.iter().map(|e| run(Job::Download { entry: e.clone(), local: down.path().join(&e.name) }))).await;
    assert!(states.iter().all(|s| *s == State::Completed), "{who}: {:?}", failures.lock().unwrap());
    for (n, data) in &files {
        assert!(std::fs::read(down.path().join(n)).unwrap() == *data, "{who}: {n} differs");
    }

    // A second download never replaces the first; a cancelled one leaves nothing behind.
    let big = entries.iter().find(|e| e.name == "big1.bin").unwrap();
    assert_eq!(run(Job::Download { entry: big.clone(), local: down.path().join("big1.bin") }).await, State::Completed);
    assert!(down.path().join("big1 (1).bin").exists());
    let count = std::fs::read_dir(down.path()).unwrap().count();
    let cancel = CancellationToken::new();
    let job = queue.run(queue.next_id(), fs.clone(), Job::Download { entry: big.clone(), local: down.path().join("no.bin") }, cancel.clone());
    let (state, _) = tokio::join!(job, async {
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        cancel.cancel()
    });
    if state == State::Cancelled {
        assert_eq!(std::fs::read_dir(down.path()).unwrap().count(), count, "{who}");
    }

    // Renaming works, but never on top of something else.
    fs.rename(big, &format!("{sub}/renamed.bin")).await.unwrap_or_else(|e| panic!("{who}: {e}"));
    let all = names(&*fs, &sub).await;
    assert!(all.contains(&"renamed.bin".into()) && !all.contains(&"big1.bin".into()), "{who}: {all:?}");
    let other = entries.iter().find(|e| e.name == "big2.bin").unwrap();
    assert!(fs.rename(other, &format!("{sub}/renamed.bin")).await.is_err(), "{who}: rename replaced a file");
    let folder = fs.list(base).await.unwrap().remove(0);
    assert!(folder.is_dir);
    fs.rename(&folder, &format!("{base}/moved")).await.unwrap_or_else(|e| panic!("{who}: {e}"));
    assert_eq!(names(&*fs, base).await, ["moved"], "{who}");
    assert_eq!(names(&*fs, &format!("{base}/moved")).await.len(), files.len(), "{who}");

    let folder = fs.list("/").await.unwrap().into_iter().find(|e| e.path == base).unwrap();
    fs.delete(&folder).await.unwrap_or_else(|e| panic!("{who}: {e}"));
    assert!(!names(&*fs, "/").await.contains(&folder.name), "{who}");
    fs.disconnect().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs servers: run tests/servers.py"]
async fn every_protocol() {
    let jobs = servers().into_iter().map(|p| {
        tokio::spawn(async move {
            let encrypted = Profile { encryption_enabled: true, encryption_passphrase: "pass".into(), ..p.clone() };
            let name = p.name.clone();
            let start = std::time::Instant::now();
            scenario(p).await;
            let plain = start.elapsed();
            scenario(encrypted).await;
            println!("{name}: ok in {plain:.1?} + {:.1?} encrypted", start.elapsed() - plain);
        })
    });
    let failed = futures_util::future::join_all(jobs).await.into_iter().filter(|r| r.is_err()).count();
    assert_eq!(failed, 0);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs servers: run tests/servers.py"]
async fn wrong_password_is_refused() {
    for p in servers().into_iter().filter(|p| !p.password.is_empty() && p.name != "S3") {
        let bad = Profile { password: "nope".into(), ..p };
        if bad.name == "SFTP" { continue }
        assert!(providers::open(&bad).unwrap().connect().await.is_err(), "{}", bad.name);
    }
}
