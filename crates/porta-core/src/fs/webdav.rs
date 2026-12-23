//! WebDAV, also used for Nextcloud and ownCloud.
use super::{RemoteEntry, RemoteFs, Root, Sink, Source, path};
use crate::profile::Profile;
use crate::{Error, Result};
use async_trait::async_trait;
use digest_auth::{AuthContext, HttpMethod, WwwAuthenticateHeader};
use futures_util::TryStreamExt;
use quick_xml::events::Event;
use reqwest::{Body, Client, Method, RequestBuilder, Response, StatusCode, header};
use std::sync::Mutex;
use url::Url;

pub struct WebDavFs {
    profile: Profile,
    root: Root,
    base: Url,
    http: Client,
    auth: Mutex<Auth>,
}

enum Auth {
    /// Credentials are only sent once the server asks for them.
    None,
    Basic,
    Digest(Box<WwwAuthenticateHeader>),
}

impl WebDavFs {
    pub fn new(profile: Profile, nextcloud: bool) -> Result<Self> {
        let mut url = profile.endpoint.trim().trim_end_matches('/').to_string();
        if !url.contains("://") {
            url = format!("https://{url}");
        }
        // Nextcloud and ownCloud serve WebDAV at /remote.php/dav/files/{user}/.
        if nextcloud && !url.to_lowercase().contains("/remote.php/") {
            url += &format!("/remote.php/dav/files/{}", path::escape(&profile.username));
        }
        let http = Client::builder().tls_danger_accept_invalid_certs(profile.accept_any_certificate).connect_timeout(std::time::Duration::from_secs(30)).build()?;
        Ok(Self { root: Root::new(&profile.root_path), base: Url::parse(&(url + "/"))?, profile, http, auth: Mutex::new(Auth::None) })
    }

    fn url(&self, logical: &str, dir: bool) -> Result<Url> {
        let mut rel = path::escape(self.root.remote(logical).trim_start_matches('/'));
        if dir && !rel.is_empty() {
            rel.push('/');
        }
        // "./" keeps a first segment with a colon from being read as a scheme.
        Ok(self.base.join(&format!("./{rel}"))?)
    }

    fn request(&self, method: &str, url: &Url) -> Result<RequestBuilder> {
        let req = self.http.request(Method::from_bytes(method.as_bytes()).map_err(Error::msg)?, url.clone());
        let (user, password) = (&self.profile.username, &self.profile.password);
        Ok(match &mut *self.auth.lock().unwrap() {
            Auth::None => req,
            Auth::Basic => req.basic_auth(user, Some(password)),
            Auth::Digest(challenge) => {
                let uri = &url[url::Position::BeforePath..];
                let context = AuthContext::new_with_method(user, password, uri, None::<&[u8]>, HttpMethod::from(method.to_string()));
                req.header(header::AUTHORIZATION, challenge.respond(&context).map_err(Error::msg)?.to_header_string())
            }
        })
    }

    /// Picks the authentication the server asks for; false when it already refused these credentials.
    fn accept_challenge(&self, resp: &Response) -> bool {
        let mut auth = self.auth.lock().unwrap();
        let offers: Vec<&str> = resp.headers().get_all(header::WWW_AUTHENTICATE).iter().filter_map(|v| v.to_str().ok()).collect();
        let digest = offers.iter().find(|o| o.to_lowercase().starts_with("digest")).and_then(|o| digest_auth::parse(o).ok());
        match (&*auth, digest) {
            // A new nonce after the old one expired is a reason to retry; a plain refusal is not.
            (Auth::Digest(_), Some(d)) if !d.stale => false,
            (_, Some(d)) => {
                *auth = Auth::Digest(Box::new(d));
                true
            }
            (Auth::None, None) => {
                *auth = Auth::Basic;
                true
            }
            _ => false,
        }
    }

    async fn send(&self, method: &str, url: &Url, prepare: impl Fn(RequestBuilder) -> RequestBuilder) -> Result<Response> {
        loop {
            let resp = prepare(self.request(method, url)?).send().await?;
            if resp.status() != StatusCode::UNAUTHORIZED || !self.accept_challenge(&resp) {
                return check(resp);
            }
        }
    }

    async fn propfind(&self, url: &Url, depth: &str) -> Result<Vec<Resource>> {
        const BODY: &str = r#"<?xml version="1.0" encoding="utf-8"?><d:propfind xmlns:d="DAV:"><d:prop><d:resourcetype/><d:getcontentlength/><d:getlastmodified/></d:prop></d:propfind>"#;
        let resp = self.send("PROPFIND", url, |r| r.header("Depth", depth).header(header::CONTENT_TYPE, "application/xml; charset=utf-8").body(BODY)).await?;
        if resp.status() != StatusCode::MULTI_STATUS {
            return Err(Error::msg("WebDAV: this address is not a WebDAV folder"));
        }
        parse_multistatus(&resp.text().await?)
    }
}

fn check(resp: Response) -> Result<Response> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }
    let text = format!("WebDAV: {} {}", status.as_u16(), status.canonical_reason().unwrap_or_default());
    Err(match status {
        StatusCode::NOT_FOUND => Error::NotFound(text),
        StatusCode::PRECONDITION_FAILED => Error::Exists(text),
        _ => Error::Other(text),
    })
}

#[derive(Default, Debug)]
struct Resource {
    href: String,
    is_dir: bool,
    size: u64,
    modified: Option<chrono::DateTime<chrono::Utc>>,
}

fn parse_multistatus(xml: &str) -> Result<Vec<Resource>> {
    let mut reader = quick_xml::Reader::from_str(xml);
    let (mut list, mut current, mut text) = (vec![], Resource::default(), String::new());
    loop {
        match reader.read_event()? {
            Event::Start(e) => {
                text.clear();
                match e.local_name().as_ref() {
                    b"response" => current = Resource::default(),
                    b"collection" => current.is_dir = true,
                    _ => {}
                }
            }
            Event::Empty(e) if e.local_name().as_ref() == b"collection" => current.is_dir = true,
            Event::Text(t) => text.push_str(&t.decode().map_err(Error::msg)?),
            Event::CData(t) => text.push_str(&t.decode().map_err(Error::msg)?),
            Event::GeneralRef(r) => {
                let name = r.decode().map_err(Error::msg)?;
                match r.resolve_char_ref()? {
                    Some(c) => text.push(c),
                    None => text.push_str(quick_xml::escape::resolve_predefined_entity(&name).unwrap_or_default()),
                }
            }
            Event::End(e) => match e.local_name().as_ref() {
                // Only the first one: properties can contain other links.
                b"href" if current.href.is_empty() => current.href = text.trim().to_string(),
                b"getcontentlength" => current.size = text.trim().parse().unwrap_or(0),
                b"getlastmodified" => current.modified = chrono::DateTime::parse_from_rfc2822(text.trim()).ok().map(Into::into),
                b"response" => list.push(std::mem::take(&mut current)),
                _ => {}
            },
            Event::Eof => return Ok(list),
            _ => {}
        }
    }
}

fn decoded_path(url: &Url) -> String {
    percent_encoding::percent_decode_str(url.path()).decode_utf8_lossy().trim_end_matches('/').to_string()
}

#[async_trait]
impl RemoteFs for WebDavFs {
    async fn connect(&self) -> Result<()> {
        self.propfind(&self.url("/", true)?, "0").await.map(drop)
    }

    async fn disconnect(&self) {}

    async fn list(&self, dir: &str) -> Result<Vec<RemoteEntry>> {
        let url = self.url(dir, true)?;
        let own = decoded_path(&url);
        let mut list = vec![];
        for r in self.propfind(&url, "1").await? {
            let href = decoded_path(&url.join(&r.href)?);
            if href != own {
                list.push(RemoteEntry::new(dir, path::name(&href), r.is_dir, r.size, r.modified));
            }
        }
        Ok(list)
    }

    async fn download(&self, entry: &RemoteEntry, to: Sink<'_>) -> Result<()> {
        let resp = self.send("GET", &self.url(&entry.path, false)?, |r| r).await?;
        write_body(resp, to).await
    }

    async fn upload(&self, to: &str, from: Source, len: u64) -> Result<()> {
        // The body cannot be sent twice, so an expired digest nonce is renewed beforehand.
        if matches!(*self.auth.lock().unwrap(), Auth::Digest(_)) {
            self.connect().await?;
        }
        check(self.request("PUT", &self.url(to, false)?)?.header(header::CONTENT_LENGTH, len).body(body(from)).send().await?).map(drop)
    }

    async fn create_dir(&self, dir: &str) -> Result<()> {
        self.send("MKCOL", &self.url(dir, true)?, |r| r).await.map(drop)
    }

    async fn delete(&self, entry: &RemoteEntry) -> Result<()> {
        self.send("DELETE", &self.url(&entry.path, entry.is_dir)?, |r| r).await.map(drop)
    }

    async fn rename(&self, entry: &RemoteEntry, to: &str) -> Result<()> {
        let target = self.url(to, entry.is_dir)?;
        self.send("MOVE", &self.url(&entry.path, entry.is_dir)?, |r| r.header("Destination", target.as_str()).header("Overwrite", "F")).await.map(drop)
    }
}

/// Request body that streams a source.
pub(super) fn body(from: Source) -> Body {
    Body::wrap_stream(tokio_util::io::ReaderStream::with_capacity(from, 1 << 16))
}

pub(super) async fn write_body(resp: Response, to: Sink<'_>) -> Result<()> {
    let mut data = resp.bytes_stream();
    while let Some(chunk) = data.try_next().await? {
        tokio::io::AsyncWriteExt::write_all(to, &chunk).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_multistatus() {
        let xml = r#"<?xml version="1.0"?><D:multistatus xmlns:D="DAV:">
          <D:response><D:href>/dav/a%20b/</D:href><D:propstat><D:prop><D:resourcetype><D:collection/></D:resourcetype></D:prop></D:propstat></D:response>
          <D:response><D:href>/dav/x&amp;y.txt</D:href><D:propstat><D:prop><D:resourcetype/><D:getcontentlength>42</D:getcontentlength>
          <D:getlastmodified>Sat, 03 Oct 2026 17:04:00 GMT</D:getlastmodified></D:prop></D:propstat></D:response></D:multistatus>"#;
        let r = parse_multistatus(xml).unwrap();
        assert_eq!((r[0].href.as_str(), r[0].is_dir), ("/dav/a%20b/", true));
        assert_eq!((r[1].href.as_str(), r[1].is_dir, r[1].size), ("/dav/x&y.txt", false, 42));
        assert!(r[1].modified.is_some());
    }
}
