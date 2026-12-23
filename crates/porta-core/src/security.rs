//! Client-side file encryption and protection of the saved credentials.
use crate::fs::{RemoteEntry, RemoteFs, Sink, Source};
use crate::{Error, Result, paths};
use aes_gcm::aead::{Aead, AeadInPlace, Payload};
use aes_gcm::{Aes256Gcm, Key, KeyInit, Nonce, Tag};
use async_trait::async_trait;
use base64::prelude::*;
use bytes::Bytes;
use futures_util::Stream;
use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};

fn random<const N: usize>() -> [u8; N] {
    let mut b = [0; N];
    getrandom::fill(&mut b).expect("the system random generator is unavailable");
    b
}

/// Protects saved credentials at rest with AES-256-GCM, using a random per-installation key that
/// only the current user can read. Format: base64(nonce(12) | ciphertext | tag(16)).
pub struct SecretProtector(Aes256Gcm);

impl SecretProtector {
    pub fn open(key_file: &Path) -> Result<Self> {
        let key: [u8; 32] = match std::fs::read(key_file) {
            // Never replace an existing key: doing so would make every stored secret unrecoverable.
            Ok(k) => k.try_into().map_err(|_| Error::msg(format!("The credential key file '{}' is corrupted.", key_file.display())))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let k = random::<32>();
                paths::write_private(key_file, &k)?;
                k
            }
            Err(e) => return Err(e.into()),
        };
        Ok(Self(Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&key))))
    }

    pub fn protect(&self, plain: &str) -> String {
        let nonce = random::<12>();
        let mut out = nonce.to_vec();
        out.extend(self.0.encrypt(Nonce::from_slice(&nonce), plain.as_bytes()).expect("AES-GCM encryption"));
        BASE64_STANDARD.encode(out)
    }

    pub fn unprotect(&self, text: &str) -> Result<String> {
        let data = BASE64_STANDARD.decode(text).map_err(Error::msg)?;
        if data.len() < 28 {
            return Err(Error::msg("Truncated secret"));
        }
        let plain = self.0.decrypt(Nonce::from_slice(&data[..12]), Payload::from(&data[12..])).map_err(|_| Error::msg("Cannot decrypt the secret"))?;
        String::from_utf8(plain).map_err(Error::msg)
    }
}

const MAGIC: &[u8; 5] = b"PORTA";
const VERSION: u8 = 1;
const TAG: usize = 16;
pub const SEGMENT: usize = 64 * 1024;
pub const HEADER: usize = 5 + 1 + 4 + 16 + 8 + 4;
pub const SUFFIX: &str = ".porta";
/// Bounds for the iteration count read from untrusted headers (prevents CPU exhaustion).
const ITERATIONS: std::ops::RangeInclusive<u32> = 1_000..=10_000_000;

/// Authenticated streaming encryption: AES-256-GCM over 64 KiB segments (the "STREAM" construction
/// of Tink/age). Each segment has its own nonce (random 8-byte prefix + 32-bit counter) and binds the
/// header plus a "last segment" flag, so segments cannot be reordered, dropped or truncated unnoticed.
/// The key is derived per file with PBKDF2-HMAC-SHA256 and a random salt.
///
/// Layout: "PORTA" | ver(1) | iterations(4) | salt(16) | noncePrefix(8) | segmentSize(4) | segments…
#[derive(Clone)]
pub struct StreamCipher {
    passphrase: Arc<str>,
    iterations: u32,
}

struct Segments {
    aes: Aes256Gcm,
    header: [u8; HEADER],
    counter: u32,
}

impl Segments {
    async fn new(passphrase: Arc<str>, header: [u8; HEADER]) -> Result<Self> {
        let iterations = u32::from_be_bytes(header[6..10].try_into().unwrap());
        if !ITERATIONS.contains(&iterations) {
            return Err(Error::msg("Invalid key-derivation parameters."));
        }
        let key = tokio::task::spawn_blocking(move || pbkdf2::pbkdf2_hmac_array::<sha2::Sha256, 32>(passphrase.as_bytes(), &header[10..26], iterations))
            .await
            .map_err(Error::msg)?;
        Ok(Self { aes: Aes256Gcm::new(&key.into()), header, counter: 0 })
    }

    fn params(&mut self, last: bool) -> ([u8; 12], [u8; HEADER + 1]) {
        let mut nonce = [0; 12];
        nonce[..8].copy_from_slice(&self.header[26..34]);
        nonce[8..].copy_from_slice(&self.counter.to_be_bytes());
        self.counter += 1;
        let mut aad = [0; HEADER + 1];
        aad[..HEADER].copy_from_slice(&self.header);
        aad[HEADER] = last as u8;
        (nonce, aad)
    }

    fn seal(&mut self, buf: &mut Vec<u8>, last: bool) -> Result<()> {
        let (nonce, aad) = self.params(last);
        let tag = self.aes.encrypt_in_place_detached(Nonce::from_slice(&nonce), &aad, buf).map_err(Error::msg)?;
        buf.extend_from_slice(&tag);
        Ok(())
    }

    fn open(&mut self, buf: &mut Vec<u8>, last: bool) -> Result<()> {
        if buf.len() < TAG {
            return Err(Error::msg("Truncated ciphertext."));
        }
        let (nonce, aad) = self.params(last);
        let tag = buf.split_off(buf.len() - TAG);
        self.aes
            .decrypt_in_place_detached(Nonce::from_slice(&nonce), &aad, buf, Tag::from_slice(&tag))
            .map_err(|_| Error::msg("Decryption failed: wrong passphrase, or the file is damaged."))
    }
}

/// Reads until `size` bytes or the end of the stream.
async fn read_full(r: &mut (dyn AsyncRead + Send + Unpin), size: usize) -> std::io::Result<Vec<u8>> {
    let mut buf = Vec::with_capacity(size + TAG);
    r.take(size as u64).read_to_end(&mut buf).await?;
    Ok(buf)
}

impl StreamCipher {
    pub fn new(passphrase: &str) -> Self {
        Self::with_iterations(passphrase, 600_000)
    }

    pub fn with_iterations(passphrase: &str, iterations: u32) -> Self {
        Self { passphrase: passphrase.into(), iterations }
    }

    pub fn ciphertext_len(plain: u64) -> u64 {
        let segments = plain.div_ceil(SEGMENT as u64).max(1);
        HEADER as u64 + plain + segments * TAG as u64
    }

    pub fn plaintext_len(cipher: u64) -> u64 {
        match cipher.checked_sub(HEADER as u64) {
            Some(body) if body >= TAG as u64 => body - body.div_ceil((SEGMENT + TAG) as u64) * TAG as u64,
            _ => 0,
        }
    }

    pub fn encrypt(&self, mut plain: Source) -> impl Stream<Item = std::io::Result<Bytes>> + Send + 'static {
        let mut header = [0; HEADER];
        header[..5].copy_from_slice(MAGIC);
        header[5] = VERSION;
        header[6..10].copy_from_slice(&self.iterations.to_be_bytes());
        header[10..34].copy_from_slice(&random::<24>());
        header[34..].copy_from_slice(&(SEGMENT as u32).to_be_bytes());
        let passphrase = self.passphrase.clone();
        async_stream::try_stream! {
            let mut segments = Segments::new(passphrase, header).await.map_err(std::io::Error::other)?;
            yield Bytes::copy_from_slice(&header);
            let mut current = read_full(&mut plain, SEGMENT).await?;
            loop {
                // Look ahead one segment to know whether the current one is the last.
                let next = if current.len() == SEGMENT { read_full(&mut plain, SEGMENT).await? } else { vec![] };
                let last = next.is_empty();
                segments.seal(&mut current, last).map_err(std::io::Error::other)?;
                yield Bytes::from(current);
                if last { break; }
                current = next;
            }
        }
    }

    pub async fn decrypt(&self, cipher: &mut (dyn AsyncRead + Send + Unpin), plain: Sink<'_>) -> Result<()> {
        let header = read_full(cipher, HEADER).await?;
        let header: [u8; HEADER] = header.try_into().ok().filter(|h: &[u8; HEADER]| h.starts_with(MAGIC)).ok_or_else(|| Error::msg("Not a Porta encrypted file."))?;
        if header[5] != VERSION {
            return Err(Error::msg(format!("Unsupported format version {}.", header[5])));
        }
        let segment = u32::from_be_bytes(header[34..].try_into().unwrap()) as usize;
        if !(1..=16 * 1024 * 1024).contains(&segment) {
            return Err(Error::msg("Invalid segment size."));
        }
        let mut segments = Segments::new(self.passphrase.clone(), header).await?;
        let full = segment + TAG;
        let mut current = read_full(cipher, full).await?;
        loop {
            let next = if current.len() == full { read_full(cipher, full).await? } else { vec![] };
            let last = next.is_empty();
            segments.open(&mut current, last)?;
            plain.write_all(&current).await?;
            if last {
                return Ok(());
            }
            current = next;
        }
    }
}

/// Decorator that adds client-side encryption to any file system. Files are stored with the
/// ".porta" suffix; listings show the original name and size. Other files pass through unchanged.
pub struct EncryptedFs {
    pub inner: Arc<dyn RemoteFs>,
    pub cipher: StreamCipher,
}

#[async_trait]
impl RemoteFs for EncryptedFs {
    async fn connect(&self) -> Result<()> {
        self.inner.connect().await
    }

    async fn disconnect(&self) {
        self.inner.disconnect().await
    }

    async fn list(&self, path: &str) -> Result<Vec<RemoteEntry>> {
        let items = self.inner.list(path).await?;
        let plain: HashSet<String> = items.iter().filter(|e| !e.name.ends_with(SUFFIX)).map(|e| e.name.clone()).collect();
        Ok(items
            .into_iter()
            .map(|mut e| {
                if let Some(name) = e.name.strip_suffix(SUFFIX).filter(|_| !e.is_dir) {
                    // When a plain file has the same name, the suffix stays visible to tell them apart.
                    if !plain.contains(name) {
                        e.name = name.to_string();
                    }
                    e.size = StreamCipher::plaintext_len(e.size);
                    e.encrypted = true;
                }
                e
            })
            .collect())
    }

    async fn download(&self, entry: &RemoteEntry, to: Sink<'_>) -> Result<()> {
        if !entry.encrypted {
            return self.inner.download(entry, to).await;
        }
        let (mut reader, mut writer) = tokio::io::duplex(4 * SEGMENT);
        let fetch = async {
            let result = self.inner.download(entry, &mut writer).await;
            let _ = writer.shutdown().await;
            result
        };
        let decrypt = async {
            let result = self.cipher.decrypt(&mut reader, to).await;
            // Unblocks the download when decryption stops early.
            drop(reader);
            result
        };
        let (fetched, decrypted) = tokio::join!(fetch, decrypt);
        // A failed download also truncates the ciphertext; a failed decryption also breaks the pipe.
        match (fetched, decrypted) {
            (Err(e), Err(d)) => Err(if d.to_string() == "Truncated ciphertext." || d.to_string() == "Not a Porta encrypted file." { e } else { d }),
            (f, d) => f.and(d),
        }
    }

    async fn upload(&self, path: &str, from: Source, len: u64) -> Result<()> {
        let sealed = tokio_util::io::StreamReader::new(Box::pin(self.cipher.encrypt(from)));
        // Always append the suffix (even to "x.porta") so that listing strips exactly one level.
        self.inner.upload(&format!("{path}{SUFFIX}"), Box::new(sealed), StreamCipher::ciphertext_len(len)).await
    }

    async fn create_dir(&self, path: &str) -> Result<()> {
        self.inner.create_dir(path).await
    }

    async fn delete(&self, entry: &RemoteEntry) -> Result<()> {
        self.inner.delete(entry).await
    }

    async fn rename(&self, entry: &RemoteEntry, to: &str) -> Result<()> {
        if entry.encrypted {
            return self.inner.rename(entry, &format!("{to}{SUFFIX}")).await;
        }
        if !entry.is_dir && to.ends_with(SUFFIX) {
            return Err(Error::msg(format!("File names ending in '{SUFFIX}' are reserved for encrypted files.")));
        }
        self.inner.rename(entry, to).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::TryStreamExt;

    async fn seal(data: &[u8]) -> Vec<u8> {
        let source: Source = Box::new(std::io::Cursor::new(data.to_vec()));
        let parts: Vec<Bytes> = StreamCipher::with_iterations("pw", 1000).encrypt(source).try_collect().await.unwrap();
        parts.concat()
    }

    async fn unseal(passphrase: &str, data: &[u8]) -> Result<Vec<u8>> {
        let mut out = vec![];
        StreamCipher::with_iterations(passphrase, 1000).decrypt(&mut &data[..], &mut out).await?;
        Ok(out)
    }

    #[tokio::test]
    async fn round_trip() {
        for size in [0, 1, SEGMENT - 1, SEGMENT, SEGMENT * 3, SEGMENT * 3 + 17] {
            let data: Vec<u8> = (0..size).map(|i| (i * 31 % 251) as u8).collect();
            let sealed = seal(&data).await;
            assert_eq!(StreamCipher::ciphertext_len(size as u64), sealed.len() as u64);
            assert_eq!(StreamCipher::plaintext_len(sealed.len() as u64), size as u64);
            assert_eq!(unseal("pw", &sealed).await.unwrap(), data);
        }
    }

    #[tokio::test]
    async fn damage_is_detected() {
        let sealed = seal(&vec![5; SEGMENT * 2 + 5]).await;
        assert!(unseal("wrong", &sealed).await.is_err());
        // Without the final segment the previous one was not sealed as "last".
        assert!(unseal("pw", &sealed[..HEADER + 2 * (SEGMENT + TAG)]).await.is_err());
        let mut tampered = sealed.clone();
        tampered[HEADER + 9] ^= 1;
        assert!(unseal("pw", &tampered).await.is_err());
        let mut hostile = sealed;
        hostile[6..10].copy_from_slice(&i32::MAX.to_be_bytes());
        assert!(unseal("pw", &hostile).await.is_err());
    }

    #[test]
    fn corrupt_key_is_never_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let key = dir.path().join(".secret.key");
        std::fs::write(&key, [1, 2, 3]).unwrap();
        assert!(SecretProtector::open(&key).is_err());
        assert_eq!(std::fs::read(&key).unwrap(), [1, 2, 3]);
    }
}
