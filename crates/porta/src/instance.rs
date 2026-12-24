//! Keeps a single Porta running: a second start shows the window of the first one and ends.
use porta_core::paths;
use std::fs::File;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Held by the running Porta; the system releases the lock when it ends, however it ends.
pub struct Instance(#[allow(dead_code)] Option<File>);

static ENDING: AtomicBool = AtomicBool::new(false);

/// While set, another start waits for the end of this Porta instead of showing its window.
pub fn ending(yes: bool) {
    ENDING.store(yes, Ordering::Relaxed);
}

/// None when another Porta is running; its window has then been shown.
pub fn acquire() -> Option<Instance> {
    acquire_in(paths::data_dir(), Duration::from_secs(10))
}

fn acquire_in(dir: &Path, patience: Duration) -> Option<Instance> {
    let Ok(file) = File::options().create(true).truncate(false).write(true).open(dir.join("instance.lock")) else { return Some(Instance(None)) };
    let start = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Some(Instance(Some(file))),
            Err(std::fs::TryLockError::WouldBlock) => {}
            Err(_) => return Some(Instance(None)), // no locks on this file system
        }
        if show_other(dir).is_some() {
            return None;
        }
        // The other one is still starting, or ending after it installed an update and started this one.
        if start.elapsed() > patience {
            return None;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn show_other(dir: &Path) -> Option<()> {
    let port: u16 = std::fs::read_to_string(dir.join("instance.port")).ok()?.parse().ok()?;
    let mut other = TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, port).into(), Duration::from_secs(1)).ok()?;
    other.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    let mut answer = [0; 5];
    other.read_exact(&mut answer).ok()?;
    (answer == *b"porta").then_some(())
}

impl Instance {
    /// Calls `show` whenever Porta is started again. Nothing is read from the connection.
    pub fn listen(&self, show: impl Fn() + Send + 'static) {
        self.listen_in(paths::data_dir(), show);
    }

    fn listen_in(&self, dir: &Path, show: impl Fn() + Send + 'static) {
        let Ok(listener) = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)) else { return };
        let Ok(address) = listener.local_addr() else { return };
        if paths::write_private(&dir.join("instance.port"), address.port().to_string().as_bytes()).is_err() {
            return;
        }
        std::thread::spawn(move || {
            for mut other in listener.incoming().flatten() {
                if ENDING.load(Ordering::Relaxed) {
                    continue;
                }
                show();
                let _ = other.write_all(b"porta");
            }
        });
    }
}

#[test]
fn only_one_runs() {
    let dir = std::env::temp_dir().join(format!("porta-test-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir(&dir).unwrap();
    let short = Duration::from_millis(300);
    let first = acquire_in(&dir, short).unwrap();
    assert!(acquire_in(&dir, short).is_none()); // not listening yet
    let (shown, was_shown) = std::sync::mpsc::channel();
    first.listen_in(&dir, move || shown.send(()).unwrap());
    assert!(acquire_in(&dir, short).is_none());
    was_shown.try_recv().unwrap();
    // The one that replaces it, as after an update, waits for its end.
    ending(true);
    let next = std::thread::spawn({
        let dir = dir.clone();
        move || acquire_in(&dir, Duration::from_secs(5)).is_some()
    });
    std::thread::sleep(short);
    ending(false);
    drop(first);
    assert!(next.join().unwrap());
    std::fs::remove_dir_all(&dir).unwrap();
}
