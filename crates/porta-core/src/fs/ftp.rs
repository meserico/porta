//! FTP and explicit FTPS. An FTP control connection can only do one thing at a time, so every
//! operation borrows a connection from a pool that grows as needed.
use super::{RemoteEntry, RemoteFs, Root, Sink, Source, path};
use crate::profile::Profile;
use crate::{Error, Result};
use async_trait::async_trait;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, SignatureScheme};
use rustls_platform_verifier::BuilderVerifierExt;
use std::ops::{Deref, DerefMut};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use suppaftp::list::ListParser;
use suppaftp::tokio::{AsyncRustlsConnector, AsyncRustlsFtpStream};
use suppaftp::types::FileType;
use suppaftp::{FtpError, Mode, Status};
use tokio::sync::Notify;

type Conn = AsyncRustlsFtpStream;

pub struct FtpFs {
    profile: Profile,
    root: Root,
    tls: bool,
    pool: Mutex<Pool>,
    returned: Notify,
}

#[derive(Default)]
struct Pool {
    idle: Vec<(Conn, Instant)>,
    busy: usize,
    /// Shared by all connections: many servers require data channels to resume the TLS session.
    config: Option<Arc<ClientConfig>>,
}

/// A borrowed connection. It goes back to the pool only through [`Lease::done`]: after an error or a
/// cancellation its state is unknown, so it is closed instead.
struct Lease<'a> {
    fs: &'a FtpFs,
    conn: Option<Conn>,
}

impl Lease<'_> {
    fn done(mut self) {
        let conn = self.conn.take().expect("connection present");
        self.fs.pool.lock().unwrap().idle.push((conn, Instant::now()));
    }

    /// Returns the connection after a command the server answered, even if it answered with an error.
    fn settle<T>(self, r: Result<T, FtpError>) -> Result<T> {
        if matches!(r, Ok(_) | Err(FtpError::UnexpectedResponse(_))) {
            self.done();
        }
        Ok(r?)
    }
}

impl Deref for Lease<'_> {
    type Target = Conn;
    fn deref(&self) -> &Conn {
        self.conn.as_ref().expect("connection present")
    }
}
impl DerefMut for Lease<'_> {
    fn deref_mut(&mut self) -> &mut Conn {
        self.conn.as_mut().expect("connection present")
    }
}
impl Drop for Lease<'_> {
    fn drop(&mut self) {
        self.fs.pool.lock().unwrap().busy -= 1;
        self.fs.returned.notify_one();
    }
}

impl FtpFs {
    pub fn new(profile: Profile, tls: bool) -> Self {
        Self { root: Root::new(&profile.root_path), profile, tls, pool: Mutex::default(), returned: Notify::new() }
    }

    async fn open(&self) -> Result<Conn> {
        let p = &self.profile;
        let port = if p.port > 0 { p.port } else { 21 };
        let connect = async {
            let mut conn = Conn::connect((p.host.as_str(), port)).await?;
            if self.tls {
                let config = self.tls_config()?;
                conn = conn.into_secure(AsyncRustlsConnector::from(tokio_rustls::TlsConnector::from(config)), &p.host).await?;
            }
            let user = if p.username.is_empty() { "anonymous" } else { &p.username };
            conn.login(user, p.password.as_str()).await?;
            // Extended passive mode is the only one that works over IPv6.
            let v6 = conn.get_ref().await.peer_addr().is_ok_and(|a| a.is_ipv6());
            conn.set_mode(if v6 { Mode::ExtendedPassive } else { Mode::Passive });
            // Servers behind NAT often announce their private address.
            conn.set_passive_nat_workaround(true);
            conn.transfer_type(FileType::Binary).await?;
            Ok::<_, Error>(conn)
        };
        tokio::time::timeout(Duration::from_secs(30), connect).await.map_err(|_| Error::msg("Connection timed out"))?
    }

    fn tls_config(&self) -> Result<Arc<ClientConfig>> {
        let mut pool = self.pool.lock().unwrap();
        if let Some(c) = &pool.config {
            return Ok(c.clone());
        }
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let builder = ClientConfig::builder_with_provider(provider.clone()).with_safe_default_protocol_versions()?;
        let config = if self.profile.accept_any_certificate {
            builder.dangerous().with_custom_certificate_verifier(Arc::new(AnyCertificate(provider))).with_no_client_auth()
        } else {
            builder.with_platform_verifier()?.with_no_client_auth()
        };
        Ok(pool.config.insert(Arc::new(config)).clone())
    }

    async fn lease(&self) -> Result<Lease<'_>> {
        loop {
            let idle = {
                let mut pool = self.pool.lock().unwrap();
                pool.busy += 1;
                pool.idle.pop()
            };
            // From here on the drop of the lease keeps the count right.
            let mut lease = Lease { fs: self, conn: None };
            if let Some((mut conn, since)) = idle {
                let alive = since.elapsed() < Duration::from_secs(10)
                    || matches!(tokio::time::timeout(Duration::from_secs(5), conn.noop()).await, Ok(Ok(())));
                if alive {
                    lease.conn = Some(conn);
                    return Ok(lease);
                }
                continue;
            }
            match self.open().await {
                Ok(conn) => {
                    lease.conn = Some(conn);
                    return Ok(lease);
                }
                // The server may limit connections per user: wait for one of ours to be free.
                Err(e) => {
                    if self.pool.lock().unwrap().busy <= 1 {
                        return Err(e);
                    }
                    let returned = self.returned.notified();
                    // Not through Drop: this lease must not wake itself up.
                    std::mem::forget(lease);
                    self.pool.lock().unwrap().busy -= 1;
                    returned.await;
                }
            }
        }
    }

    async fn read_dir(&self, conn: &mut Conn, dir: &str) -> Result<Vec<RemoteEntry>, FtpError> {
        let remote = self.root.remote(dir);
        // MLSD has a precise format; older servers only know LIST.
        let (lines, precise) = match conn.mlsd(Some(&remote)).await {
            Ok(l) => (l, true),
            Err(FtpError::UnexpectedResponse(r)) if matches!(r.status, Status::BadCommand | Status::NotImplemented | Status::BadArguments | Status::NotImplementedParameter) => {
                (conn.list(Some(&remote)).await?, false)
            }
            Err(e) => return Err(e),
        };
        let parse = |line: &String| {
            let line = line.trim_end();
            let file = if precise {
                // "cdir" and "pdir" are the folder itself and its parent.
                let facts = line.split(' ').next().unwrap_or_default().to_ascii_lowercase();
                if facts.contains("type=cdir") || facts.contains("type=pdir") {
                    return None;
                }
                ListParser::parse_mlsd(line).ok()?
            } else {
                ListParser::parse_posix(line).or_else(|_| ListParser::parse_dos(line)).ok()?
            };
            let modified = Some(file.modified()).filter(|t| *t != std::time::UNIX_EPOCH).map(Into::into);
            Some(RemoteEntry::new(dir, path::name(file.name()), file.is_directory(), file.size() as u64, modified))
        };
        Ok(lines.iter().filter_map(parse).collect())
    }

    async fn delete_dir(&self, conn: &mut Conn, dir: &str) -> Result<(), FtpError> {
        for e in self.read_dir(conn, dir).await? {
            match e.name.as_str() {
                "." | ".." | "" => {}
                _ if e.is_dir => Box::pin(self.delete_dir(conn, &e.path)).await?,
                _ => conn.rm(self.root.remote(&e.path)).await?,
            }
        }
        conn.rmdir(self.root.remote(dir)).await
    }
}

#[async_trait]
impl RemoteFs for FtpFs {
    async fn connect(&self) -> Result<()> {
        self.lease().await?.done();
        Ok(())
    }

    async fn disconnect(&self) {
        let idle = std::mem::take(&mut self.pool.lock().unwrap().idle);
        for (mut conn, _) in idle {
            let _ = tokio::time::timeout(Duration::from_secs(2), conn.quit()).await;
        }
    }

    async fn list(&self, dir: &str) -> Result<Vec<RemoteEntry>> {
        let mut conn = self.lease().await?;
        let r = self.read_dir(&mut conn, dir).await;
        conn.settle(r)
    }

    async fn download(&self, entry: &RemoteEntry, to: Sink<'_>) -> Result<()> {
        let mut conn = self.lease().await?;
        let r = async {
            let mut data = conn.retr_as_stream(self.root.remote(&entry.path)).await?;
            tokio::io::copy(&mut data, to).await.map_err(FtpError::ConnectionError)?;
            // The final reply is the only proof that the file arrived whole.
            data.finish().await
        }
        .await;
        conn.settle(r)
    }

    async fn upload(&self, to: &str, mut from: Source, _: u64) -> Result<()> {
        let mut conn = self.lease().await?;
        let r = async {
            let mut data = conn.put_with_stream(self.root.remote(to)).await?;
            tokio::io::copy(&mut from, &mut data).await.map_err(FtpError::ConnectionError)?;
            data.finish().await
        }
        .await;
        conn.settle(r)
    }

    async fn create_dir(&self, dir: &str) -> Result<()> {
        let mut conn = self.lease().await?;
        let r = conn.mkdir(self.root.remote(dir)).await;
        conn.settle(r)
    }

    async fn delete(&self, entry: &RemoteEntry) -> Result<()> {
        let mut conn = self.lease().await?;
        let r = if entry.is_dir { self.delete_dir(&mut conn, &entry.path).await } else { conn.rm(self.root.remote(&entry.path)).await };
        conn.settle(r)
    }

    async fn rename(&self, entry: &RemoteEntry, to: &str) -> Result<()> {
        // Many servers silently replace the target of a rename.
        if self.list(path::parent(to)).await?.iter().any(|e| e.name == path::name(to)) {
            return Err(Error::Exists(path::name(to).into()));
        }
        let mut conn = self.lease().await?;
        let r = conn.rename(self.root.remote(&entry.path), self.root.remote(to)).await;
        conn.settle(r)
    }
}

/// Accepts every certificate: only used when the user asked for it in the connection.
#[derive(Debug)]
struct AnyCertificate(Arc<rustls::crypto::CryptoProvider>);

impl ServerCertVerifier for AnyCertificate {
    fn verify_server_cert(&self, _: &CertificateDer<'_>, _: &[CertificateDer<'_>], _: &ServerName<'_>, _: &[u8], _: UnixTime) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(m, c, d, &self.0.signature_verification_algorithms)
    }
    fn verify_tls13_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(m, c, d, &self.0.signature_verification_algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}
