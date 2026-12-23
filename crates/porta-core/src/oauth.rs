//! OAuth 2.0 authorization-code flow with PKCE and a loopback redirect (RFC 8252), and the
//! authenticated HTTP client of the cloud drives.
use crate::profile::Profile;
use crate::{Error, Result};
use base64::prelude::*;
use reqwest::{Client, Method, Request, RequestBuilder, Response, StatusCode};
use serde_json::Value;
use sha2::Digest;
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::Mutex;
use uuid::Uuid;

pub struct Endpoints {
    pub authorize: &'static str,
    pub token: &'static str,
    pub scopes: &'static str,
    pub extra: &'static [(&'static str, &'static str)],
    pub redirect_host: &'static str,
}

#[derive(Clone)]
struct Tokens {
    access: String,
    refresh: Option<String>,
    expires: Instant,
}

type TokenSaver = Box<dyn Fn(Uuid, String) + Send + Sync>;
static SAVE_TOKEN: OnceLock<TokenSaver> = OnceLock::new();
static OPEN_BROWSER: OnceLock<fn(&str)> = OnceLock::new();

/// Tells the flow how to open the browser and how to store new refresh tokens.
pub fn setup(open_browser: fn(&str), save_token: impl Fn(Uuid, String) + Send + Sync + 'static) {
    let _ = OPEN_BROWSER.set(open_browser);
    let _ = SAVE_TOKEN.set(Box::new(save_token));
}

/// HTTP client of one account. Tokens are refreshed when needed; the browser opens only when there is
/// no refresh token or the provider rejected it, never because the network is down.
pub struct OAuthClient {
    profile: Uuid,
    client_id: String,
    client_secret: String,
    endpoints: Endpoints,
    pub http: Client,
    state: Mutex<(Option<Tokens>, String)>,
}

enum TokenError {
    /// The provider answered and refused the grant.
    Rejected(String),
    Failed(Error),
}

impl From<TokenError> for Error {
    fn from(e: TokenError) -> Self {
        match e {
            TokenError::Rejected(m) => Error::Other(m),
            TokenError::Failed(e) => e,
        }
    }
}

impl OAuthClient {
    pub fn new(p: &Profile, endpoints: Endpoints) -> Self {
        Self {
            profile: p.id,
            client_id: p.client_id.trim().into(),
            client_secret: p.client_secret.trim().into(),
            endpoints,
            http: Client::builder().connect_timeout(Duration::from_secs(30)).build().unwrap_or_default(),
            state: Mutex::new((None, p.refresh_token.clone())),
        }
    }

    pub async fn sign_in(&self) -> Result<()> {
        if self.client_id.is_empty() {
            return Err(Error::msg("An OAuth client ID (app key) is required for this provider."));
        }
        self.token(None).await.map(drop)
    }

    /// A valid access token, other than `rejected`. Parallel transfers wait for a single refresh.
    async fn token(&self, rejected: Option<&str>) -> Result<String> {
        let mut state = self.state.lock().await;
        if let Some(t) = &state.0
            && t.expires > Instant::now()
            && rejected != Some(t.access.as_str())
        {
            return Ok(t.access.clone());
        }
        let refreshed = if state.1.is_empty() {
            None
        } else {
            match self.request_token(&[("grant_type", "refresh_token"), ("refresh_token", &state.1)]).await {
                Ok(t) => Some(t),
                Err(TokenError::Rejected(_)) => None,
                Err(TokenError::Failed(e)) => return Err(e),
            }
        };
        let tokens = match refreshed {
            Some(t) => t,
            None => self.authorize().await?,
        };
        if let Some(r) = tokens.refresh.clone().filter(|r| *r != state.1) {
            state.1 = r.clone();
            if let Some(save) = SAVE_TOKEN.get() {
                save(self.profile, r);
            }
        }
        let access = tokens.access.clone();
        state.0 = Some(tokens);
        Ok(access)
    }

    async fn request_token(&self, fields: &[(&str, &str)]) -> Result<Tokens, TokenError> {
        let mut form = fields.to_vec();
        form.push(("client_id", &self.client_id));
        if !self.client_secret.is_empty() {
            form.push(("client_secret", &self.client_secret));
        }
        let send = async {
            let resp = self.http.post(self.endpoints.token).form(&form).timeout(Duration::from_secs(60)).send().await?;
            Ok::<_, reqwest::Error>((resp.status(), resp.text().await?))
        };
        let (status, body) = send.await.map_err(|e| TokenError::Failed(e.into()))?;
        let message = || format!("Token endpoint: {} {body}", status.as_u16());
        if matches!(status, StatusCode::BAD_REQUEST | StatusCode::UNAUTHORIZED) {
            return Err(TokenError::Rejected(message()));
        }
        let json: Value = serde_json::from_str(&body).unwrap_or_default();
        let access = json["access_token"].as_str().filter(|_| status.is_success()).ok_or_else(|| TokenError::Failed(Error::Other(message())))?;
        let lifetime = json["expires_in"].as_u64().unwrap_or(3600).saturating_sub(60);
        Ok(Tokens { access: access.into(), refresh: json["refresh_token"].as_str().map(Into::into), expires: Instant::now() + Duration::from_secs(lifetime) })
    }

    async fn authorize(&self) -> Result<Tokens> {
        let random = |n: usize| {
            let mut b = vec![0; n];
            getrandom::fill(&mut b).expect("the system random generator is unavailable");
            BASE64_URL_SAFE_NO_PAD.encode(b)
        };
        let (verifier, state) = (random(32), random(16));
        let challenge = BASE64_URL_SAFE_NO_PAD.encode(sha2::Sha256::digest(&verifier));
        // "localhost" may resolve to IPv6 first, so that address is served too when possible.
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
        let port = listener.local_addr()?.port();
        let listener6 = if self.endpoints.redirect_host == "localhost" { tokio::net::TcpListener::bind(("::1", port)).await.ok() } else { None };
        let redirect = format!("http://{}:{port}/", self.endpoints.redirect_host);

        let mut url = url::Url::parse(self.endpoints.authorize)?;
        url.query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", &self.client_id)
            .append_pair("redirect_uri", &redirect)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("state", &state)
            .extend_pairs(self.endpoints.extra);
        if !self.endpoints.scopes.is_empty() {
            url.query_pairs_mut().append_pair("scope", self.endpoints.scopes);
        }
        OPEN_BROWSER.get().ok_or_else(|| Error::msg("No browser available"))?(url.as_str());

        let wait = async {
            loop {
                let accepted = tokio::select! {
                    c = listener.accept() => c,
                    c = async { match &listener6 { Some(l) => l.accept().await, None => std::future::pending().await } } => c,
                };
                let Ok((stream, _)) = accepted else { continue };
                // Browsers also open idle connections and ask for icons: only our answer counts.
                if let Ok(Some(answer)) = tokio::time::timeout(Duration::from_secs(10), receive(stream, &state)).await {
                    return answer;
                }
            }
        };
        let code = tokio::time::timeout(Duration::from_secs(300), wait).await.map_err(|_| Error::msg("OAuth authorization timed out."))??;
        let fields = [("grant_type", "authorization_code"), ("code", &code), ("redirect_uri", &redirect), ("code_verifier", &verifier)];
        Ok(self.request_token(&fields).await?)
    }

    /// Sends a request that can be repeated when the token turns out to be revoked.
    pub async fn send(&self, build: impl Fn(&Client) -> RequestBuilder) -> Result<Response> {
        let token = self.token(None).await?;
        let resp = self.execute(build(&self.http).bearer_auth(&token).build()?).await?;
        if resp.status() != StatusCode::UNAUTHORIZED {
            return check(resp).await;
        }
        let token = self.token(Some(&token)).await?;
        check(self.execute(build(&self.http).bearer_auth(token).build()?).await?).await
    }

    /// Sends a request with a streamed body, which cannot be repeated.
    pub async fn send_once(&self, build: impl FnOnce(&Client) -> RequestBuilder) -> Result<Response> {
        let token = self.token(None).await?;
        check(self.execute(build(&self.http).bearer_auth(token).build()?).await?).await
    }

    async fn execute(&self, req: Request) -> Result<Response> {
        Ok(self.http.execute(req).await?)
    }

    pub async fn json(&self, method: Method, url: &str, body: Option<Value>) -> Result<Value> {
        let resp = self
            .send(|h| {
                let r = h.request(method.clone(), url);
                match &body {
                    Some(b) => r.json(b),
                    None => r,
                }
            })
            .await?;
        let text = resp.text().await?;
        Ok(if text.trim().is_empty() { Value::Null } else { serde_json::from_str(&text)? })
    }
}

pub async fn check(resp: Response) -> Result<Response> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }
    let text = format!("{} {}: {}", status.as_u16(), status.canonical_reason().unwrap_or_default(), resp.text().await.unwrap_or_default());
    Err(if status == StatusCode::NOT_FOUND { Error::NotFound(text) } else { Error::Other(text) })
}

/// Reads the redirect; None when the request is not the answer to our authorization.
async fn receive(stream: tokio::net::TcpStream, state: &str) -> Option<Result<String>> {
    let mut stream = BufReader::new(stream);
    let mut line = String::new();
    stream.read_line(&mut line).await.ok()?;
    let mut header = String::new();
    while stream.read_line(&mut header).await.ok()? > 2 {
        header.clear();
    }
    let url = url::Url::parse("http://localhost").ok()?.join(line.split(' ').nth(1)?).ok()?;
    let get = |k: &str| url.query_pairs().find(|(n, _)| n == k).map(|(_, v)| v.into_owned());
    let ours = get("state").as_deref() == Some(state);
    let (status, html) = if ours {
        ("200 OK", "<html><body style='font-family:system-ui;background:#0f1220;color:#e6e8f2;display:flex;align-items:center;justify-content:center;height:100vh'><div style='text-align:center'><h1>Porta</h1><p>You can close this window and return to the app.</p></div></body></html>")
    } else {
        ("404 Not Found", "")
    };
    let answer = format!("HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{html}", html.len());
    let _ = stream.write_all(answer.as_bytes()).await;
    let _ = stream.shutdown().await;
    if !ours {
        return None;
    }
    Some(get("code").ok_or_else(|| Error::msg(format!("OAuth error: {}", get("error_description").or_else(|| get("error")).unwrap_or_default()))))
}
