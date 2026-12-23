//! Transfer queue with an adjustable number of simultaneous jobs. Jobs report through a callback;
//! the interface keeps the visible list.
use crate::fs::{RemoteEntry, RemoteFs, Source};
use crate::{Error, Result};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Upload,
    Download,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Queued,
    Running,
    Completed,
    Failed,
    Cancelled,
}

impl State {
    pub fn is_active(self) -> bool {
        matches!(self, State::Queued | State::Running)
    }
}

pub enum Job {
    Upload { local: PathBuf, remote: String },
    Download { entry: RemoteEntry, local: PathBuf },
}

#[derive(Clone, Debug)]
pub enum Update {
    Added { id: u64, direction: Direction, name: String, total: u64 },
    Progress { id: u64, bytes: u64 },
    State { id: u64, state: State, error: Option<String> },
}

pub struct TransferQueue {
    slots: Semaphore,
    /// Wanted number of slots, and how many finished jobs must still give theirs up.
    limit: Mutex<(usize, usize)>,
    next_id: AtomicU64,
    notify: Box<dyn Fn(Update) + Send + Sync>,
}

impl TransferQueue {
    pub fn new(max: usize, notify: impl Fn(Update) + Send + Sync + 'static) -> Arc<Self> {
        let max = max.clamp(1, 32);
        Arc::new(Self { slots: Semaphore::new(max), limit: Mutex::new((max, 0)), next_id: AtomicU64::new(1), notify: Box::new(notify) })
    }

    /// Changes the number of simultaneous transfers. Running ones are never interrupted.
    pub fn set_max(&self, value: usize) {
        let value = value.clamp(1, 32);
        let mut limit = self.limit.lock().unwrap();
        let (old, debt) = *limit;
        let debt = if value >= old {
            let grow = value - old;
            let paid = grow.min(debt);
            self.slots.add_permits(grow - paid);
            debt - paid
        } else {
            debt + (old - value) - self.slots.forget_permits(old - value)
        };
        *limit = (value, debt);
    }

    fn release(&self, permit: tokio::sync::SemaphorePermit<'_>) {
        let mut limit = self.limit.lock().unwrap();
        if limit.1 > 0 {
            limit.1 -= 1;
            permit.forget();
        }
    }

    /// Number for a new job, which its updates carry.
    pub fn next_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    /// Queues a job and waits for its end. Dropping the future does not leave a slot taken.
    pub async fn run(&self, id: u64, fs: Arc<dyn RemoteFs>, job: Job, cancel: CancellationToken) -> State {
        let (direction, name, total) = match &job {
            Job::Upload { local, .. } => (Direction::Upload, file_name(local), std::fs::metadata(local).map_or(0, |m| m.len())),
            Job::Download { entry, .. } => (Direction::Download, entry.name.clone(), entry.size),
        };
        (self.notify)(Update::Added { id, direction, name, total });
        let state = |state, error| (self.notify)(Update::State { id, state, error });

        let permit = tokio::select! {
            biased;
            _ = cancel.cancelled() => { state(State::Cancelled, None); return State::Cancelled; }
            p = self.slots.acquire() => p.expect("the queue is never closed"),
        };
        state(State::Running, None);
        let progress = Progress { report: |bytes| (self.notify)(Update::Progress { id, bytes }), total: 0, last: None };
        // Cancelling drops the operation, which closes its connection or stream.
        let result = tokio::select! {
            biased;
            _ = cancel.cancelled() => None,
            r = execute(fs, job, progress) => Some(r),
        };
        self.release(permit);
        let (end, error) = match result {
            None => (State::Cancelled, None),
            Some(Ok(())) => (State::Completed, None),
            Some(Err(e)) => (State::Failed, Some(e.to_string())),
        };
        state(end, error);
        end
    }
}

pub fn file_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Removes the partial download when it is dropped: on failure, cancellation or exit.
struct Partial(PathBuf);
impl Drop for Partial {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

async fn execute(fs: Arc<dyn RemoteFs>, job: Job, progress: Progress<impl Fn(u64) + Send + Sync + Unpin>) -> Result<()> {
    match job {
        Job::Upload { local, remote } => {
            let file = tokio::fs::File::open(&local).await?;
            let len = file.metadata().await?.len();
            // The source must own its data, so progress travels through a channel.
            let (tx, mut rx) = tokio::sync::watch::channel(0u64);
            let counted: Source = Box::new(Counted { inner: file, count: 0, tx });
            let mut progress = progress;
            let watch = async {
                while rx.changed().await.is_ok() {
                    let n = *rx.borrow_and_update();
                    progress.set(n);
                }
                std::future::pending::<()>().await
            };
            tokio::select! {
                r = fs.upload(&remote, counted, len) => r,
                _ = watch => unreachable!(),
            }
        }
        Job::Download { entry, local } => {
            let dir = local.parent().ok_or_else(|| Error::msg("Invalid destination"))?;
            let partial = Partial(dir.join(format!(".{}.{}.part", file_name(&local), uuid::Uuid::new_v4().simple())));
            let file = tokio::fs::File::create(&partial.0).await?;
            let mut out = CountedWriter { inner: tokio::io::BufWriter::with_capacity(1 << 17, file), progress };
            fs.download(&entry, &mut out).await?;
            out.flush().await?;
            drop(out);
            place(&partial.0, &local)
        }
    }
}

/// Never overwrites a local file: "report.pdf" becomes "report (1).pdf".
fn place(partial: &Path, wanted: &Path) -> Result<()> {
    let stem = wanted.file_stem().unwrap_or_default().to_string_lossy();
    let ext = wanted.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    for i in 0.. {
        let target = if i == 0 { wanted.to_path_buf() } else { wanted.with_file_name(format!("{stem} ({i}){ext}")) };
        // Creating the target first reserves the name, also against parallel downloads.
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&target) {
            Ok(_) => return std::fs::rename(partial, &target).map_err(|e| { let _ = std::fs::remove_file(&target); e.into() }),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            // Windows reports an existing folder as "access denied".
            Err(_) if target.exists() => continue,
            Err(e) => return Err(e.into()),
        }
    }
    unreachable!()
}

/// Forwards at most one report every 80 ms.
struct Progress<F> {
    report: F,
    total: u64,
    last: Option<Instant>,
}

impl<F: Fn(u64)> Progress<F> {
    fn set(&mut self, total: u64) {
        self.total = total;
        if self.last.is_none_or(|t| t.elapsed() >= Duration::from_millis(80)) {
            self.last = Some(Instant::now());
            (self.report)(total);
        }
    }
}

struct Counted<R> {
    inner: R,
    count: u64,
    tx: tokio::sync::watch::Sender<u64>,
}

impl<R: AsyncRead + Unpin> AsyncRead for Counted<R> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let poll = Pin::new(&mut self.inner).poll_read(cx, buf);
        let n = (buf.filled().len() - before) as u64;
        if n > 0 {
            self.count += n;
            let _ = self.tx.send(self.count);
        }
        poll
    }
}

struct CountedWriter<W, F> {
    inner: W,
    progress: Progress<F>,
}

impl<W: AsyncWrite + Unpin, F: Fn(u64) + Unpin> AsyncWrite for CountedWriter<W, F> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<std::io::Result<usize>> {
        let poll = Pin::new(&mut self.inner).poll_write(cx, buf);
        if let Poll::Ready(Ok(n)) = poll {
            let total = self.progress.total + n as u64;
            self.progress.set(total);
        }
        poll
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}
