//! Demo mode (PORTA_DEMO): sample connections and an in-memory file system, so that real profiles
//! and servers are never touched. "browse" opens a few connections, "encrypted" the encrypted one
//! and "editor" its editor.
use crate::fs::{RemoteEntry, RemoteFs, Sink, Source, path};
use crate::profile::{Profile, ProfileStore, Protocol};
use crate::{Error, Result};
use async_trait::async_trait;
use chrono::{DateTime, Duration, Local, TimeZone, Utc};
use std::sync::{LazyLock, Mutex};

static SCENARIO: LazyLock<Option<String>> = LazyLock::new(|| std::env::var("PORTA_DEMO").ok().filter(|v| !v.is_empty()).map(|v| v.to_lowercase()));

pub fn scenario() -> Option<&'static str> {
    SCENARIO.as_deref()
}

pub fn is_enabled() -> bool {
    SCENARIO.is_some()
}

/// Adds the sample connections to an empty store.
pub fn seed(store: &mut ProfileStore) -> Result<()> {
    if !store.profiles().is_empty() {
        return Ok(());
    }
    let new = |name: &str, protocol| Profile { name: name.into(), protocol, ..Default::default() };
    let samples = [
        Profile { host: "web01.example.com".into(), port: 22, username: "deploy".into(), ..new("Company website", Protocol::Sftp) },
        Profile { client_id: "demo".into(), ..new("Team Drive", Protocol::GoogleDrive) },
        Profile {
            bucket: "acme-backups".into(),
            region: "eu-west-1".into(),
            username: "AKIAEXAMPLE".into(),
            password: "demo-secret-key".into(),
            encryption_enabled: true,
            encryption_passphrase: "correct horse battery staple".into(),
            ..new("Backups", Protocol::AmazonS3)
        },
        Profile { host: "nas.local".into(), bucket: "projects".into(), username: "studio".into(), ..new("Office NAS", Protocol::Smb) },
        Profile { endpoint: "https://cloud.example.org".into(), username: "alex".into(), ..new("Nextcloud", Protocol::Nextcloud) },
        Profile { bucket: "archive".into(), username: "acmestorage".into(), ..new("Archive", Protocol::AzureBlob) },
        Profile { client_id: "demo".into(), ..new("Dropbox", Protocol::Dropbox) },
        Profile { host: "ftp.example.net".into(), port: 21, username: "upload".into(), ..new("Legacy FTP", Protocol::FtpTls) },
    ];
    samples.into_iter().try_for_each(|p| store.save(p))
}

#[derive(Clone)]
struct Node {
    name: String,
    size: u64,
    modified: DateTime<Utc>,
    children: Option<Vec<Node>>,
}

pub struct DemoFs {
    root: Mutex<Node>,
    encrypted: bool,
}

impl DemoFs {
    pub fn new(profile: &Profile) -> Self {
        Self { root: Mutex::new(build(profile)), encrypted: profile.encryption_enabled }
    }

    fn with_dir<T>(&self, dir: &str, f: impl FnOnce(&mut Vec<Node>) -> T) -> Result<T> {
        let mut root = self.root.lock().unwrap();
        let mut node = &mut *root;
        for part in dir.split('/').filter(|s| !s.is_empty()) {
            node = node.children.iter_mut().flatten().find(|n| n.name == part).ok_or_else(|| Error::NotFound(dir.into()))?;
        }
        Ok(f(node.children.as_mut().ok_or_else(|| Error::NotFound(dir.into()))?))
    }
}

#[async_trait]
impl RemoteFs for DemoFs {
    async fn connect(&self) -> Result<()> {
        tokio::time::sleep(std::time::Duration::from_millis(350)).await; // a short, believable handshake
        Ok(())
    }

    async fn disconnect(&self) {}

    async fn list(&self, dir: &str) -> Result<Vec<RemoteEntry>> {
        self.with_dir(dir, |nodes| {
            nodes
                .iter()
                .map(|n| RemoteEntry {
                    name: n.name.clone(),
                    path: path::join(dir, &n.name),
                    is_dir: n.children.is_some(),
                    size: n.size,
                    modified: Some(n.modified),
                    id: None,
                    encrypted: self.encrypted && n.children.is_none(),
                })
                .collect()
        })
    }

    async fn download(&self, _: &RemoteEntry, _: Sink<'_>) -> Result<()> {
        Err(Error::msg("Downloads are not available in demo mode"))
    }

    async fn upload(&self, to: &str, mut from: Source, len: u64) -> Result<()> {
        tokio::io::copy(&mut from, &mut tokio::io::sink()).await?;
        let node = Node { name: path::name(to).into(), size: len, modified: Utc::now(), children: None };
        self.with_dir(path::parent(to), |nodes| {
            nodes.retain(|n| n.name != node.name);
            nodes.push(node)
        })
    }

    async fn create_dir(&self, dir: &str) -> Result<()> {
        let node = Node { name: path::name(dir).into(), size: 0, modified: Utc::now(), children: Some(vec![]) };
        self.with_dir(path::parent(dir), |nodes| nodes.push(node))
    }

    async fn delete(&self, entry: &RemoteEntry) -> Result<()> {
        self.with_dir(path::parent(&entry.path), |nodes| nodes.retain(|n| n.name != entry.name))
    }

    async fn rename(&self, entry: &RemoteEntry, to: &str) -> Result<()> {
        self.with_dir(path::parent(&entry.path), |nodes| {
            if let Some(n) = nodes.iter_mut().find(|n| n.name == entry.name) {
                n.name = path::name(to).into();
            }
        })
    }
}

fn build(profile: &Profile) -> Node {
    use std::cell::Cell;
    // Stable dates relative to today, so the listing always looks recent.
    let seed = Cell::new(profile.name.bytes().fold(17u32, |h, c| h.wrapping_mul(31).wrapping_add(c as u32)));
    let random = |max: u32| {
        seed.set(seed.get().wrapping_mul(1_103_515_245).wrapping_add(12_345));
        (seed.get() >> 16) % max
    };
    let ago = |days: f64| {
        // During office hours, and never in the future.
        let now = Local::now();
        let day = now.date_naive() - Duration::days(days as i64);
        let time = day.and_hms_opt(9 + random(9), random(60), 0).unwrap();
        let t = Local.from_local_datetime(&time).earliest().unwrap_or(now);
        (if t > now { now - Duration::minutes(5 + random(85) as i64) } else { t }).with_timezone(&Utc)
    };
    let file = |name: &str, size: u64, days: f64| Node { name: name.into(), size, modified: ago(days), children: None };
    let dir = |name: &str, days: f64, children: Vec<Node>| Node { name: name.into(), size: 0, modified: ago(days), children: Some(children) };
    const KB: u64 = 1024;
    const MB: u64 = 1024 * KB;
    const GB: u64 = 1024 * MB;
    let content = match profile.protocol {
        Protocol::Sftp | Protocol::Ftp | Protocol::FtpTls => vec![
            dir("assets", 2.0, vec![file("logo.svg", 6 * KB, 30.0), file("hero@2x.webp", 412 * KB, 3.0), file("app.css", 48 * KB, 2.0), file("app.js", 186 * KB, 2.0)]),
            dir("blog", 5.0, vec![file("2026-10-launch.md", 9 * KB, 5.0), file("2026-09-roadmap.md", 7 * KB, 34.0)]),
            dir("downloads", 1.0, vec![file("brochure.pdf", 3 * MB + 220 * KB, 12.0)]),
            dir("logs", 0.1, vec![file("access.log", 48 * MB, 0.1), file("error.log", 312 * KB, 0.3)]),
            file(".htaccess", 2 * KB, 90.0),
            file("index.html", 24 * KB, 1.0),
            file("robots.txt", 312, 120.0),
            file("sitemap.xml", 11 * KB, 1.0),
        ],
        Protocol::AmazonS3 | Protocol::GoogleCloudStorage | Protocol::AzureBlob => vec![
            dir(
                "2026",
                0.5,
                vec![dir("10", 0.5, vec![file("db-2026-10-31.sql.gz", 2 * GB + 340 * MB, 3.0)]), dir("11", 0.5, vec![file("db-2026-11-02.sql.gz", 2 * GB + 410 * MB, 0.5)])],
            ),
            dir("media", 4.0, vec![file("catalog.zip", 860 * MB, 4.0)]),
            file("manifest.json", 3 * KB, 0.5),
            file("restore-guide.pdf", MB + 90 * KB, 60.0),
        ],
        _ => vec![
            dir("Clients", 3.0, vec![dir("Acme Corp", 3.0, vec![file("Proposal v3.docx", 412 * KB, 3.0), file("Invoice 2026-114.pdf", 96 * KB, 6.0)]), dir("Northwind", 12.0, vec![])]),
            dir("Design", 1.0, vec![file("Brand guidelines.pdf", 18 * MB, 40.0), file("Homepage.fig", 64 * MB, 1.0), file("Icons.sketch", 22 * MB, 8.0)]),
            dir("Photos", 6.0, vec![file("Team offsite 01.heic", 3 * MB + 400 * KB, 6.0), file("Team offsite 02.heic", 3 * MB + 100 * KB, 6.0)]),
            dir("Shared with me", 9.0, vec![]),
            file("Budget 2027.xlsx", 248 * KB, 2.0),
            file("Meeting notes.md", 14 * KB, 0.2),
            file("Product demo.mp4", 412 * MB, 10.0),
            file("Q4 Roadmap.pptx", 6 * MB + 300 * KB, 4.0),
            file("Contract - signed.pdf", MB + 820 * KB, 21.0),
        ],
    };
    dir("/", 0.0, content)
}
