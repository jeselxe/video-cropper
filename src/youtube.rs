//! YouTube Data API client: OAuth (Personal-mode desktop flow, PKCE, loopback
//! redirect), refresh-token storage in the macOS Keychain, silent token
//! refresh and `channels.list?mine=true`.
//!
//! No GPUI types live here: every rule below is plain data and plain functions,
//! and every network call goes through the [`HttpTransport`] seam so tests run
//! offline. Tickets 03-06 build on [`AuthSession::send_authorized`] and
//! [`AuthSession::get_json`].

use std::fmt;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Deserialize;

/// The one scope accepted by `videos.insert`, `videos.update`,
/// `thumbnails.set` and `playlistItems.insert`
/// (spec "Decisions" 4 — `youtube.upload` misses the last two).
pub(crate) const SCOPE: &str = "https://www.googleapis.com/auth/youtube.force-ssl";

const AUTH_ENDPOINT: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const TOKEN_ENDPOINT: &str = "https://oauth2.googleapis.com/token";
const API_BASE: &str = "https://www.googleapis.com/youtube/v3";
const CALLBACK_PATH: &str = "/oauth2callback";

/// Keychain identity of the refresh token (ticket 02). The service is the
/// bundle identifier so the item is easy to find in Keychain Access.
pub(crate) const KEYCHAIN_SERVICE: &str = "com.jesusgallego.video-cropper";
pub(crate) const KEYCHAIN_ACCOUNT: &str = "youtube";

/// Name of the user's OAuth client file (see [`config_path`]).
const CONFIG_FILE: &str = "youtube-client.json";

/// How long the browser may take to come back with an authorization code.
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// Refresh an access token this long before it actually expires, so a call
/// that starts just before expiry never travels with a dead token.
const EXPIRY_MARGIN: u64 = 60;

// ---------------------------------------------------------------------------
// HTTP seam
// ---------------------------------------------------------------------------

/// One HTTP request, transport-independent so tests never open a socket.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HttpRequest {
    pub(crate) method: String,
    pub(crate) url: String,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: Vec<u8>,
}

impl HttpRequest {
    pub(crate) fn get(url: impl Into<String>) -> Self {
        Self {
            method: "GET".into(),
            url: url.into(),
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    /// `application/x-www-form-urlencoded` POST, which is what Google's token
    /// endpoint speaks.
    pub(crate) fn post_form(url: impl Into<String>, form: &[(String, String)]) -> Self {
        Self {
            method: "POST".into(),
            url: url.into(),
            headers: vec![
                (
                    "Content-Type".into(),
                    "application/x-www-form-urlencoded".into(),
                ),
                ("Accept".into(), "application/json".into()),
            ],
            body: form_body(form).into_bytes(),
        }
    }

    /// Replace (or add) a header, matching the name case-insensitively.
    pub(crate) fn with_header(mut self, name: &str, value: &str) -> Self {
        self.headers
            .retain(|(existing, _)| !existing.eq_ignore_ascii_case(name));
        self.headers.push((name.to_string(), value.to_string()));
        self
    }

    /// Read one header back (tests assert what the caller set; ticket 03 sets
    /// `Content-Range` through it).
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(existing, _)| existing.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    /// The parsed query string of `url`.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn query(&self) -> Vec<(String, String)> {
        self.url
            .split_once('?')
            .map(|(_, query)| parse_query(query))
            .unwrap_or_default()
    }
}

/// One HTTP response. Headers are kept as a list because Google repeats none
/// today but `Range` (ticket 03) must survive verbatim.
#[derive(Clone, Debug, Default)]
pub(crate) struct HttpResponse {
    pub(crate) status: u16,
    /// Kept as a list so ticket 03 can read `Range` back verbatim.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: Vec<u8>,
}

impl HttpResponse {
    /// Ticket 03 reads `Range` / `Content-Range` here.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(existing, _)| existing.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    pub(crate) fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    pub(crate) fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

/// The one place bytes leave the process. Tests replace this.
pub(crate) trait HttpTransport: Send + Sync {
    fn send(&self, request: &HttpRequest) -> Result<HttpResponse, YoutubeError>;
}

/// Blocking HTTP over rustls. No overall timeout: ticket 03 streams a
/// multi-gigabyte body through the same client and must not be cut off.
pub(crate) struct UreqHttp {
    agent: ureq::Agent,
}

impl UreqHttp {
    pub(crate) fn new() -> Self {
        Self {
            agent: ureq::AgentBuilder::new()
                .timeout_connect(Duration::from_secs(15))
                .build(),
        }
    }
}

impl HttpTransport for UreqHttp {
    fn send(&self, request: &HttpRequest) -> Result<HttpResponse, YoutubeError> {
        let mut outgoing = self.agent.request(&request.method, &request.url);
        for (name, value) in &request.headers {
            outgoing = outgoing.set(name, value);
        }
        let result = if request.body.is_empty() {
            outgoing.call()
        } else {
            outgoing.send_bytes(&request.body)
        };
        let response = match result {
            Ok(response) => response,
            // 4xx/5xx arrive as an error that still carries the body, which is
            // where Google puts the explanation we show the editor.
            Err(ureq::Error::Status(_, response)) => response,
            Err(ureq::Error::Transport(error)) => {
                return Err(YoutubeError::Network(format!(
                    "Could not reach YouTube: {error}"
                )))
            }
        };
        let status = response.status();
        let mut headers = Vec::new();
        for name in response.headers_names() {
            for value in response.all(&name) {
                headers.push((name.clone(), value.to_string()));
            }
        }
        let mut body = Vec::new();
        response
            .into_reader()
            .read_to_end(&mut body)
            .map_err(|error| {
                YoutubeError::Network(format!("Could not read YouTube's reply: {error}"))
            })?;
        Ok(HttpResponse {
            status,
            headers,
            body,
        })
    }
}

// ---------------------------------------------------------------------------
// Encoding primitives (PKCE and query strings)
// ---------------------------------------------------------------------------

/// `application/x-www-form-urlencoded` encoding (space becomes `%20`, not `+`).
pub(crate) fn urlencode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(*byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Inverse of [`urlencode`]; `+` also means space (browsers send it), and a
/// malformed escape is kept literally instead of being dropped.
pub(crate) fn urldecode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            b'%' if index + 2 < bytes.len() => {
                match (hex_value(bytes[index + 1]), hex_value(bytes[index + 2])) {
                    (Some(high), Some(low)) => {
                        out.push(high * 16 + low);
                        index += 3;
                    }
                    _ => {
                        out.push(bytes[index]);
                        index += 1;
                    }
                }
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// `a=1&b=2` into pairs, decoding both halves. Empty segments are skipped.
pub(crate) fn parse_query(query: &str) -> Vec<(String, String)> {
    query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| match pair.split_once('=') {
            Some((key, value)) => (urldecode(key), urldecode(value)),
            None => (urldecode(pair), String::new()),
        })
        .collect()
}

fn form_body(form: &[(String, String)]) -> String {
    form.iter()
        .map(|(key, value)| format!("{}={}", urlencode(key), urlencode(value)))
        .collect::<Vec<_>>()
        .join("&")
}

fn query_value<'a>(params: &'a [(String, String)], key: &str) -> Option<&'a str> {
    params
        .iter()
        .find(|(existing, _)| existing == key)
        .map(|(_, value)| value.as_str())
}

const BASE64URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Unpadded base64url, the alphabet PKCE and our random tokens use.
pub(crate) fn base64url(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(BASE64URL[(triple >> 18) as usize & 0x3f] as char);
        out.push(BASE64URL[(triple >> 12) as usize & 0x3f] as char);
        if chunk.len() > 1 {
            out.push(BASE64URL[(triple >> 6) as usize & 0x3f] as char);
        }
        if chunk.len() > 2 {
            out.push(BASE64URL[triple as usize & 0x3f] as char);
        }
    }
    out
}

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

/// SHA-256, needed only to derive the PKCE challenge. Hand-rolled to avoid a
/// crypto dependency for one digest; verified against the FIPS 180-4 vectors.
pub(crate) fn sha256(data: &[u8]) -> [u8; 32] {
    let mut state: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut message = data.to_vec();
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in message.chunks_exact(64) {
        let mut words = [0u32; 64];
        for (index, word) in words.iter_mut().take(16).enumerate() {
            *word = u32::from_be_bytes([
                chunk[index * 4],
                chunk[index * 4 + 1],
                chunk[index * 4 + 2],
                chunk[index * 4 + 3],
            ]);
        }
        for index in 16..64 {
            let s0 = words[index - 15].rotate_right(7)
                ^ words[index - 15].rotate_right(18)
                ^ (words[index - 15] >> 3);
            let s1 = words[index - 2].rotate_right(17)
                ^ words[index - 2].rotate_right(19)
                ^ (words[index - 2] >> 10);
            words[index] = words[index - 16]
                .wrapping_add(s0)
                .wrapping_add(words[index - 7])
                .wrapping_add(s1);
        }
        let mut work = state;
        for index in 0..64 {
            let s1 = work[4].rotate_right(6) ^ work[4].rotate_right(11) ^ work[4].rotate_right(25);
            let choice = (work[4] & work[5]) ^ (!work[4] & work[6]);
            let temp1 = work[7]
                .wrapping_add(s1)
                .wrapping_add(choice)
                .wrapping_add(SHA256_K[index])
                .wrapping_add(words[index]);
            let s0 = work[0].rotate_right(2) ^ work[0].rotate_right(13) ^ work[0].rotate_right(22);
            let majority = (work[0] & work[1]) ^ (work[0] & work[2]) ^ (work[1] & work[2]);
            let temp2 = s0.wrapping_add(majority);
            work[7] = work[6];
            work[6] = work[5];
            work[5] = work[4];
            work[4] = work[3].wrapping_add(temp1);
            work[3] = work[2];
            work[2] = work[1];
            work[1] = work[0];
            work[0] = temp1.wrapping_add(temp2);
        }
        for (slot, value) in state.iter_mut().zip(work.iter()) {
            *slot = slot.wrapping_add(*value);
        }
    }

    let mut digest = [0u8; 32];
    for (index, word) in state.iter().enumerate() {
        digest[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    digest
}

/// `n` bytes from `/dev/urandom`, with a monotonic fallback if it is unreadable
/// (the values only have to be unguessable enough to not be replayed).
pub(crate) fn random_bytes(n: usize) -> Vec<u8> {
    let mut bytes = vec![0u8; n];
    let from_urandom = std::fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .is_ok();
    if !from_urandom {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos() as u64)
            .unwrap_or(0);
        let mixed = nanos ^ (std::process::id() as u64) << 32;
        for (index, byte) in bytes.iter_mut().enumerate() {
            *byte = (mixed.rotate_left(index as u32 * 7) >> ((index % 8) * 8)) as u8;
        }
    }
    bytes
}

fn random_token() -> String {
    base64url(&random_bytes(16))
}

// ---------------------------------------------------------------------------
// PKCE and the consent URL
// ---------------------------------------------------------------------------

/// PKCE verifier plus its S256 challenge (RFC 7636 §4.2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Pkce {
    verifier: String,
    challenge: String,
}

impl Pkce {
    /// A fresh verifier: 32 random bytes, 43 base64url characters, inside the
    /// 43-128 range the RFC requires.
    pub(crate) fn generate() -> Self {
        Self::from_verifier(&base64url(&random_bytes(32)))
    }

    /// Derive the challenge from a known verifier. Exposed so tests can use
    /// the RFC 7636 Appendix B vector instead of trusting the generator.
    pub(crate) fn from_verifier(verifier: &str) -> Self {
        Self {
            verifier: verifier.to_string(),
            challenge: base64url(&sha256(verifier.as_bytes())),
        }
    }

    pub(crate) fn verifier(&self) -> &str {
        &self.verifier
    }

    pub(crate) fn challenge(&self) -> &str {
        &self.challenge
    }
}

/// The URL the browser is opened at. `access_type=offline` and
/// `prompt=consent` are always sent: this app caches a refresh token, and
/// without both Google only returns one on the very first consent.
pub(crate) fn consent_url(client_id: &str, redirect_uri: &str, pkce: &Pkce, state: &str) -> String {
    let params = [
        ("client_id".to_string(), client_id.to_string()),
        ("redirect_uri".to_string(), redirect_uri.to_string()),
        ("response_type".to_string(), "code".to_string()),
        ("scope".to_string(), SCOPE.to_string()),
        ("access_type".to_string(), "offline".to_string()),
        ("prompt".to_string(), "consent".to_string()),
        ("include_granted_scopes".to_string(), "true".to_string()),
        ("code_challenge".to_string(), pkce.challenge().to_string()),
        ("code_challenge_method".to_string(), "S256".to_string()),
        ("state".to_string(), state.to_string()),
    ];
    format!("{AUTH_ENDPOINT}?{}", form_body(&params))
}

// ---------------------------------------------------------------------------
// OAuth client config (user-owned file, never written by the app)
// ---------------------------------------------------------------------------

/// The OAuth client of the editor's own Google Cloud project (Personal mode).
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Credentials {
    pub(crate) client_id: String,
    pub(crate) client_secret: String,
}

/// Client ids are public; the secret never reaches a log line or an error.
impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Credentials")
            .field("client_id", &self.client_id)
            .field("client_secret", &"<redacted>")
            .finish()
    }
}

/// Where the editor puts their OAuth client:
/// `~/Library/Application Support/Video Cropper/youtube-client.json`.
///
/// The app never creates this file. Accepted shapes are Google's downloaded
/// `client_secret_*.json` (`{"installed": {"client_id": …, "client_secret": …}}`)
/// and the flat form (`{"client_id": …, "client_secret": …}`).
pub(crate) fn config_path() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    home.join("Library")
        .join("Application Support")
        .join("Video Cropper")
        .join(CONFIG_FILE)
}

/// Human-readable location used in error copy: the editor has to be able to
/// find the file without reading source.
pub(crate) fn config_hint() -> String {
    config_path().display().to_string()
}

/// Parse the client file, accepting both shapes above.
pub(crate) fn parse_credentials(text: &str) -> Result<Credentials, YoutubeError> {
    /// One shape covers both: the flat file and the `installed` wrapper.
    #[derive(Deserialize)]
    struct Raw {
        client_id: Option<String>,
        client_secret: Option<String>,
        installed: Option<Box<Raw>>,
    }

    let raw: Raw = serde_json::from_str(text).map_err(|error| {
        YoutubeError::Config(format!(
            "The YouTube client file at {} is not valid JSON ({error}).",
            config_hint()
        ))
    })?;
    let inner = raw.installed.as_deref().unwrap_or(&raw);
    let client_id = inner.client_id.as_deref().unwrap_or("").trim().to_string();
    let client_secret = inner
        .client_secret
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_string();
    if client_id.is_empty() || client_secret.is_empty() {
        return Err(YoutubeError::Config(format!(
            "The YouTube client file at {} needs both \"client_id\" and \"client_secret\". \
             Download them from the Google Cloud console (Credentials → OAuth client ID → \
             Desktop app) and save the JSON there.",
            config_hint()
        )));
    }
    Ok(Credentials {
        client_id,
        client_secret,
    })
}

/// Read and parse the client file from disk.
pub(crate) fn load_credentials() -> Result<Credentials, YoutubeError> {
    let path = config_path();
    let text = std::fs::read_to_string(&path).map_err(|_| {
        YoutubeError::Config(format!(
            "No YouTube client found. Save the OAuth client JSON from Google Cloud at {} \
             (the app never creates or uploads this file).",
            config_hint()
        ))
    })?;
    parse_credentials(&text)
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Everything that can go wrong talking to Google, each with the plain-language
/// copy the upload screen shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum YoutubeError {
    /// Missing or unusable client file.
    Config(String),
    /// Offline, DNS, TLS, socket.
    Network(String),
    /// Sign-in rejected, cancelled, or no refresh token stored.
    Auth(String),
    /// An API call came back non-2xx.
    Api {
        status: u16,
        message: String,
        reason: Option<String>,
    },
    /// The Keychain refused to read or write the refresh token.
    Keychain(String),
}

impl YoutubeError {
    /// One plain-language sentence, safe to show in the status row.
    pub(crate) fn message(&self) -> String {
        match self {
            YoutubeError::Config(message)
            | YoutubeError::Network(message)
            | YoutubeError::Auth(message)
            | YoutubeError::Keychain(message) => message.clone(),
            YoutubeError::Api {
                status,
                message,
                reason,
            } => match reason.as_deref() {
                Some("client_user_mismatch") => format!(
                    "This Google account is not the one that created the Cloud project. \
                     A Personal-mode OAuth client only authorises that single account \
                     (client_user_mismatch). Sign in with it, or switch the project to \
                     External in the Cloud console. [{status}]"
                ),
                Some("invalid_client") | Some("unauthorized_client") => format!(
                    "Google rejected the app's client id or secret. Check {} against the \
                     OAuth client in your Cloud project. [{status}: {message}]",
                    config_hint()
                ),
                Some("invalid_grant") => format!(
                    "Google no longer accepts the stored YouTube sign-in \
                     (invalid_grant: {message}). Disconnect and sign in again."
                ),
                Some(reason) => {
                    format!("YouTube refused the call ({status} · {reason}): {message}")
                }
                None => format!("YouTube refused the call ({status}): {message}"),
            },
        }
    }
}

impl fmt::Display for YoutubeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for YoutubeError {}

/// Build an [`YoutubeError::Api`] from a non-2xx response, digging the reason
/// out of both error shapes Google uses (`errors[].reason`, `details[].reason`).
pub(crate) fn api_error(response: &HttpResponse) -> YoutubeError {
    let parsed: Option<serde_json::Value> = serde_json::from_slice(&response.body).ok();
    let message = parsed
        .as_ref()
        .and_then(|json| json.pointer("/error/message"))
        .and_then(|value| value.as_str())
        .or_else(|| {
            parsed.as_ref().and_then(|json| {
                json.pointer("/error_description")
                    .and_then(|value| value.as_str())
            })
        })
        .map(|message| message.to_string())
        .unwrap_or_else(|| {
            let text = response.text();
            let text = text.trim();
            if text.is_empty() {
                "no explanation given".to_string()
            } else {
                text.to_string()
            }
        });
    YoutubeError::Api {
        status: response.status,
        message,
        reason: parsed.as_ref().and_then(error_reason),
    }
}

fn error_reason(json: &serde_json::Value) -> Option<String> {
    let array_reason = |pointer: &str| {
        json.pointer(pointer)?
            .as_array()?
            .iter()
            .find_map(|entry| entry.get("reason")?.as_str().map(str::to_string))
    };
    array_reason("/error/errors")
        .or_else(|| array_reason("/error/details"))
        .or_else(|| {
            json.get("error")
                .and_then(|value| value.as_str())
                .map(str::to_string)
        })
}

// ---------------------------------------------------------------------------
// Refresh-token storage (macOS Keychain)
// ---------------------------------------------------------------------------

/// Where the refresh token lives. Only ever the Keychain in the app.
pub(crate) trait TokenStore: Send {
    fn load(&self) -> Result<Option<String>, YoutubeError>;
    fn save(&self, refresh_token: &str) -> Result<(), YoutubeError>;
    fn clear(&self) -> Result<(), YoutubeError>;
}

pub(crate) struct CommandOutput {
    pub(crate) status: i32,
    pub(crate) success: bool,
    pub(crate) stdout: String,
    pub(crate) stderr: String,
}

impl Clone for CommandOutput {
    fn clone(&self) -> Self {
        Self {
            status: self.status,
            success: self.success,
            stdout: self.stdout.clone(),
            stderr: self.stderr.clone(),
        }
    }
}

/// Shelling out to `/usr/bin/security` keeps the Keychain boundary testable and
/// avoids a native dependency.
pub(crate) trait CommandRunner: Send + Sync {
    fn run(&self, program: &str, args: &[String]) -> Result<CommandOutput, String>;
}

pub(crate) struct SystemCommands;

impl CommandRunner for SystemCommands {
    fn run(&self, program: &str, args: &[String]) -> Result<CommandOutput, String> {
        let output = std::process::Command::new(program)
            .args(args)
            .output()
            .map_err(|error| format!("could not run `{program}`: {error}"))?;
        Ok(CommandOutput {
            status: output.status.code().unwrap_or(-1),
            success: output.status.success(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }
}

/// `security` exits 44 when the item is simply not there, which is not an error.
const KEYCHAIN_ITEM_MISSING: i32 = 44;

/// Refresh token in the login Keychain: service `com.jesusgallego.video-cropper`,
/// account `youtube`. Nothing credential-shaped is ever written to a file.
pub(crate) struct KeychainStore<C: CommandRunner = SystemCommands> {
    runner: C,
    service: String,
    account: String,
}

impl KeychainStore<SystemCommands> {
    pub(crate) fn system() -> Self {
        Self::new(SystemCommands, KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT)
    }
}

impl<C: CommandRunner> KeychainStore<C> {
    pub(crate) fn new(runner: C, service: &str, account: &str) -> Self {
        Self {
            runner,
            service: service.to_string(),
            account: account.to_string(),
        }
    }

    fn run(&self, args: &[String]) -> Result<CommandOutput, YoutubeError> {
        self.runner
            .run("security", args)
            .map_err(YoutubeError::Keychain)
    }
}

fn item_missing(output: &CommandOutput) -> bool {
    output.status == KEYCHAIN_ITEM_MISSING || output.stderr.contains("could not be found")
}

impl<C: CommandRunner> TokenStore for KeychainStore<C> {
    fn load(&self) -> Result<Option<String>, YoutubeError> {
        let args = vec![
            "find-generic-password".to_string(),
            "-s".to_string(),
            self.service.clone(),
            "-a".to_string(),
            self.account.clone(),
            "-w".to_string(),
        ];
        let output = self.run(&args)?;
        if item_missing(&output) {
            return Ok(None);
        }
        if !output.success {
            return Err(YoutubeError::Keychain(format!(
                "macOS Keychain would not hand over the YouTube token: {}",
                output.stderr.trim()
            )));
        }
        let token = output.stdout.trim();
        Ok((!token.is_empty()).then(|| token.to_string()))
    }

    fn save(&self, refresh_token: &str) -> Result<(), YoutubeError> {
        // `-U` replaces an existing item, so re-signing in overwrites cleanly.
        let args = vec![
            "add-generic-password".to_string(),
            "-s".to_string(),
            self.service.clone(),
            "-a".to_string(),
            self.account.clone(),
            "-w".to_string(),
            refresh_token.to_string(),
            "-U".to_string(),
        ];
        let output = self.run(&args)?;
        if !output.success {
            return Err(YoutubeError::Keychain(format!(
                "macOS Keychain would not store the YouTube token: {}",
                output.stderr.trim()
            )));
        }
        Ok(())
    }

    fn clear(&self) -> Result<(), YoutubeError> {
        let args = vec![
            "delete-generic-password".to_string(),
            "-s".to_string(),
            self.service.clone(),
            "-a".to_string(),
            self.account.clone(),
        ];
        let output = self.run(&args)?;
        if item_missing(&output) {
            return Ok(());
        }
        if !output.success {
            return Err(YoutubeError::Keychain(format!(
                "macOS Keychain would not delete the YouTube token: {}",
                output.stderr.trim()
            )));
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Token endpoint
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Tokens {
    pub(crate) access_token: String,
    /// Lifetime in seconds as Google reported it.
    pub(crate) expires_in: u64,
    /// Only present on first consent or when Google rotates it.
    pub(crate) refresh_token: Option<String>,
}

fn token_request(kind: TokenRequest<'_>, credentials: &Credentials) -> HttpRequest {
    let mut form = vec![
        ("client_id".to_string(), credentials.client_id.clone()),
        (
            "client_secret".to_string(),
            credentials.client_secret.clone(),
        ),
    ];
    match kind {
        TokenRequest::AuthorizationCode {
            code,
            verifier,
            redirect_uri,
        } => form.extend([
            ("grant_type".to_string(), "authorization_code".to_string()),
            ("code".to_string(), code.to_string()),
            ("code_verifier".to_string(), verifier.to_string()),
            ("redirect_uri".to_string(), redirect_uri.to_string()),
        ]),
        TokenRequest::Refresh { refresh_token } => form.extend([
            ("grant_type".to_string(), "refresh_token".to_string()),
            ("refresh_token".to_string(), refresh_token.to_string()),
        ]),
    }
    HttpRequest::post_form(TOKEN_ENDPOINT, &form)
}

enum TokenRequest<'a> {
    AuthorizationCode {
        code: &'a str,
        verifier: &'a str,
        redirect_uri: &'a str,
    },
    Refresh {
        refresh_token: &'a str,
    },
}

#[derive(Deserialize)]
struct RawTokens {
    access_token: Option<String>,
    expires_in: Option<u64>,
    refresh_token: Option<String>,
}

pub(crate) fn parse_tokens(response: &HttpResponse) -> Result<Tokens, YoutubeError> {
    if !response.is_success() {
        return Err(api_error(response));
    }
    let raw: RawTokens = serde_json::from_slice(&response.body).map_err(|error| {
        YoutubeError::Network(format!("Google's token reply was not JSON: {error}"))
    })?;
    let access_token = raw.access_token.unwrap_or_default();
    if access_token.is_empty() {
        return Err(YoutubeError::Auth(
            "Google did not return an access token. Try signing in again.".into(),
        ));
    }
    Ok(Tokens {
        access_token,
        expires_in: raw.expires_in.unwrap_or(3600),
        refresh_token: raw.refresh_token.filter(|token| !token.is_empty()),
    })
}

// ---------------------------------------------------------------------------
// The channel behind the token
// ---------------------------------------------------------------------------

/// `channels.list?mine=true` for the signed-in account. `part=snippet` is the
/// cheapest call that carries the display name.
pub(crate) fn channel_url() -> String {
    format!("{API_BASE}/channels?part=snippet&mine=true")
}

/// Display name of the first (and for a personal account only) channel.
pub(crate) fn channel_title(json: &serde_json::Value) -> Result<String, YoutubeError> {
    let title = json
        .pointer("/items/0/snippet/title")
        .and_then(|value| value.as_str())
        .unwrap_or("")
        .trim();
    if title.is_empty() {
        return Err(YoutubeError::Auth(
            "This Google account has no YouTube channel, so there is nothing to upload to.".into(),
        ));
    }
    Ok(title.to_string())
}

// ---------------------------------------------------------------------------
// Session: cached access token, silent refresh, authorized calls
// ---------------------------------------------------------------------------

/// Loads the OAuth client (never on the UI thread's critical path). A seam so
/// tests do not need a config file on disk.
type CredentialsSource = Box<dyn Fn() -> Result<Credentials, YoutubeError> + Send + Sync>;

struct CachedAccess {
    token: String,
    /// Unix seconds after which the token must be refreshed.
    expires_at: u64,
}

/// Holds the access-token cache and the refresh token. Everything network-bound
/// on it runs on a worker thread (`bg::run`), hence `Send` everywhere.
pub(crate) struct AuthSession<H: HttpTransport, S: TokenStore> {
    http: H,
    store: S,
    credentials: CredentialsSource,
    cached: Option<CachedAccess>,
}

pub(crate) type AppAuth = AuthSession<UreqHttp, KeychainStore>;
pub(crate) type SharedAuth = Arc<Mutex<AppAuth>>;

/// The app-wide session. Cheap: it touches neither the Keychain nor the network
/// until a call is made.
pub(crate) fn shared_auth() -> SharedAuth {
    Arc::new(Mutex::new(AuthSession::new(
        UreqHttp::new(),
        KeychainStore::system(),
        Box::new(load_credentials),
    )))
}

/// A poisoned lock means a worker panicked; the session is plain data, so the
/// next caller can keep using it instead of panicking the UI thread too.
pub(crate) fn lock(auth: &SharedAuth) -> MutexGuard<'_, AppAuth> {
    auth.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl<H: HttpTransport, S: TokenStore> AuthSession<H, S> {
    pub(crate) fn new(http: H, store: S, credentials: CredentialsSource) -> Self {
        Self {
            http,
            store,
            credentials,
            cached: None,
        }
    }

    pub(crate) fn credentials(&self) -> Result<Credentials, YoutubeError> {
        (self.credentials)()
    }

    /// Whether a refresh token is already in the Keychain — the difference
    /// between "sign in" and "we can probably talk to YouTube".
    pub(crate) fn has_stored_token(&self) -> Result<bool, YoutubeError> {
        Ok(self.store.load()?.is_some())
    }

    /// Sign out: drop the cache and the Keychain item.
    pub(crate) fn sign_out(&mut self) -> Result<(), YoutubeError> {
        self.cached = None;
        self.store.clear()
    }

    /// Bearer token for the next call, refreshed silently when it is close to
    /// expiry. `now` is injected so tests do not sleep.
    pub(crate) fn access_token_at(&mut self, now: u64) -> Result<String, YoutubeError> {
        if let Some(cached) = &self.cached {
            if cached.expires_at > now + EXPIRY_MARGIN {
                return Ok(cached.token.clone());
            }
        }
        let refresh_token = self.store.load()?.ok_or_else(|| {
            YoutubeError::Auth(
                "Not signed in to YouTube. Sign in from the upload screen first.".into(),
            )
        })?;
        let credentials = self.credentials()?;
        let request = token_request(
            TokenRequest::Refresh {
                refresh_token: &refresh_token,
            },
            &credentials,
        );
        let response = self.http.send(&request)?;
        let tokens = parse_tokens(&response)?;
        // Google may hand back a rotated refresh token; keep the newest.
        if let Some(rotated) = tokens.refresh_token.as_deref() {
            self.store.save(rotated)?;
        }
        self.cache(tokens, now)
    }

    pub(crate) fn access_token(&mut self) -> Result<String, YoutubeError> {
        self.access_token_at(unix_now())
    }

    /// Apply one authorized request, refreshing and retrying once if Google
    /// says the token is dead (the clock and Google's clock can disagree).
    pub(crate) fn send_authorized(
        &mut self,
        request: HttpRequest,
    ) -> Result<HttpResponse, YoutubeError> {
        let token = self.access_token()?;
        let response = self.http.send(
            &request
                .clone()
                .with_header("Authorization", &bearer(&token)),
        )?;
        if response.status != 401 {
            return Ok(response);
        }
        self.cached = None;
        let token = self.access_token()?;
        self.http
            .send(&request.with_header("Authorization", &bearer(&token)))
    }

    /// Authorized GET returning parsed JSON. Tickets 03-06 use this for
    /// `playlists.list`, `videos.update`, `thumbnails.set` and `playlistItems.insert`.
    pub(crate) fn get_json(&mut self, url: &str) -> Result<serde_json::Value, YoutubeError> {
        let response = self.send_authorized(HttpRequest::get(url))?;
        if !response.is_success() {
            return Err(api_error(&response));
        }
        serde_json::from_slice(&response.body).map_err(|error| {
            YoutubeError::Network(format!("YouTube's reply was not JSON: {error}"))
        })
    }

    /// Display name of the channel the token belongs to.
    pub(crate) fn channel_name(&mut self) -> Result<String, YoutubeError> {
        let json = self.get_json(&channel_url())?;
        channel_title(&json)
    }

    /// Second half of sign-in: trade the authorization code for tokens, persist
    /// the refresh token in the Keychain and cache the access token.
    pub(crate) fn finish_sign_in(
        &mut self,
        code: &str,
        verifier: &str,
        redirect_uri: &str,
        now: u64,
    ) -> Result<(), YoutubeError> {
        let credentials = self.credentials()?;
        let request = token_request(
            TokenRequest::AuthorizationCode {
                code,
                verifier,
                redirect_uri,
            },
            &credentials,
        );
        let response = self.http.send(&request)?;
        let tokens = parse_tokens(&response)?;
        match tokens.refresh_token.as_deref() {
            Some(refresh_token) => self.store.save(refresh_token)?,
            // No refresh token on a re-consent is not fatal, but the next launch
            // would silently sign out, so say it out loud.
            None if self.store.load()?.is_none() => {
                return Err(YoutubeError::Auth(
                    "Google did not return a refresh token, so the sign-in could not be saved. \
                     Remove this app's access at myaccount.google.com/permissions and sign in \
                     again."
                        .into(),
                ))
            }
            None => {}
        }
        self.cache(tokens, now)?;
        Ok(())
    }

    fn cache(&mut self, tokens: Tokens, now: u64) -> Result<String, YoutubeError> {
        self.cached = Some(CachedAccess {
            token: tokens.access_token.clone(),
            expires_at: now + tokens.expires_in,
        });
        Ok(tokens.access_token)
    }
}

fn bearer(token: &str) -> String {
    format!("Bearer {token}")
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Loopback redirect (127.0.0.1, ephemeral port)
// ---------------------------------------------------------------------------

/// The redirect URI documented for desktop apps: plain HTTP on the loopback
/// interface, with an ephemeral port chosen at runtime.
pub(crate) fn loopback_redirect_uri(port: u16) -> String {
    format!("http://127.0.0.1:{port}{CALLBACK_PATH}")
}

/// What one accepted connection means for the flow.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CallbackReply {
    pub(crate) status: u16,
    /// Plain text shown in the browser tab (and reused as the app's error copy).
    pub(crate) body: String,
    /// Set when this request completed the flow.
    pub(crate) code: Option<String>,
    /// Unrelated requests (a favicon, a second tab) must not end the flow.
    pub(crate) keep_listening: bool,
}

/// Answer one raw HTTP request. Pure, so tests drive the handler directly
/// instead of binding a port.
pub(crate) fn handle_callback(raw_request: &str, expected_state: &str) -> CallbackReply {
    let mut lines = raw_request.lines();
    let request_line = lines.next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");

    if !method.eq_ignore_ascii_case("GET") {
        return CallbackReply {
            status: 405,
            body: "Only the browser's redirect can be answered here.".into(),
            code: None,
            keep_listening: true,
        };
    }

    let (path, query) = match target.split_once('?') {
        Some((path, query)) => (path, query),
        None => (target, ""),
    };
    if path != CALLBACK_PATH {
        return CallbackReply {
            status: 404,
            body: format!("Nothing at {path}."),
            code: None,
            keep_listening: true,
        };
    }

    let params = parse_query(query);
    if let Some(error) = query_value(&params, "error") {
        let body = if error == "access_denied" {
            "Sign-in was cancelled in the browser. Nothing was connected.".to_string()
        } else {
            format!("Google refused the sign-in ({error}). Nothing was connected.")
        };
        return CallbackReply {
            status: 400,
            body,
            code: None,
            keep_listening: false,
        };
    }

    match query_value(&params, "state") {
        Some(state) if state == expected_state => {}
        Some(_) => {
            return CallbackReply {
                status: 400,
                body: "This sign-in answer belongs to a different request and was rejected.".into(),
                code: None,
                keep_listening: false,
            }
        }
        None => {
            return CallbackReply {
                status: 400,
                body: "The sign-in answer carried no state value and was rejected.".into(),
                code: None,
                keep_listening: false,
            }
        }
    }

    match query_value(&params, "code") {
        Some(code) if !code.is_empty() => CallbackReply {
            status: 200,
            body: "YouTube is connected. You can close this tab and go back to Video Cropper."
                .into(),
            code: Some(code.to_string()),
            keep_listening: false,
        },
        _ => CallbackReply {
            status: 400,
            body: "The sign-in answer carried no authorization code. Try signing in again.".into(),
            code: None,
            keep_listening: false,
        },
    }
}

/// One-shot listener for the redirect. Every request is answered by
/// [`handle_callback`] and the socket is closed when a code arrives.
pub(crate) struct LoopbackServer {
    listener: TcpListener,
}

impl LoopbackServer {
    /// Bind `127.0.0.1:0` — the OS picks a free port, so two instances of the
    /// app (or a stale run) never collide.
    pub(crate) fn bind() -> Result<Self, YoutubeError> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|error| {
            YoutubeError::Network(format!(
                "Could not open the local sign-in listener on 127.0.0.1: {error}"
            ))
        })?;
        Ok(Self { listener })
    }

    pub(crate) fn port(&self) -> u16 {
        self.listener
            .local_addr()
            .map(|address| address.port())
            .unwrap_or(0)
    }

    pub(crate) fn redirect_uri(&self) -> String {
        loopback_redirect_uri(self.port())
    }

    /// Block until the browser comes back (or `timeout` elapses) and return the
    /// authorization code. Runs on a worker thread, never the UI thread.
    pub(crate) fn wait_for_code(
        &self,
        expected_state: &str,
        timeout: Duration,
    ) -> Result<String, YoutubeError> {
        self.listener.set_nonblocking(true).map_err(|error| {
            YoutubeError::Network(format!("Could not poll the sign-in listener: {error}"))
        })?;
        let deadline = Instant::now() + timeout;
        loop {
            if Instant::now() >= deadline {
                return Err(YoutubeError::Auth(
                    "Sign-in timed out waiting for the browser. Try again, and finish the Google \
                     sign-in in the tab it opens."
                        .into(),
                ));
            }
            match self.listener.accept() {
                Ok((stream, _)) => {
                    let reply = answer_once(stream, expected_state)?;
                    if let Some(code) = reply.code {
                        return Ok(code);
                    }
                    if !reply.keep_listening {
                        return Err(YoutubeError::Auth(reply.body));
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(error) => {
                    return Err(YoutubeError::Network(format!(
                        "The local sign-in listener failed: {error}"
                    )))
                }
            }
        }
    }
}

fn answer_once(mut stream: TcpStream, expected_state: &str) -> Result<CallbackReply, YoutubeError> {
    // Accepted sockets can inherit the listener's non-blocking flag on some
    // platforms; a blocking read with a deadline is what we want here.
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut raw = Vec::new();
    let mut buffer = [0u8; 2048];
    while !raw.windows(4).any(|window| window == b"\r\n\r\n") && raw.len() < 16 * 1024 {
        match stream.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => raw.extend_from_slice(&buffer[..read]),
            Err(_) => break,
        }
    }
    let request = String::from_utf8_lossy(&raw).into_owned();
    let reply = handle_callback(&request, expected_state);
    let _ = write!(
        stream,
        "HTTP/1.1 {} {}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{}",
        reply.status,
        status_reason(reply.status),
        reply.body.as_bytes().len(),
        reply.body
    );
    let _ = stream.flush();
    Ok(reply)
}

fn status_reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        405 => "Method Not Allowed",
        _ => "Error",
    }
}

// ---------------------------------------------------------------------------
// Sign-in orchestration
// ---------------------------------------------------------------------------

/// Open `url` in the default browser (`open` on macOS).
pub(crate) fn open_url(url: &str) -> Result<(), String> {
    std::process::Command::new("open")
        .arg(url)
        .status()
        .map_err(|error| format!("could not open the browser: {error}"))
        .and_then(|status| {
            if status.success() {
                Ok(())
            } else {
                Err(format!("`open` exited with {status}"))
            }
        })
}

/// The interactive flow, start to finish, for a worker thread: it blocks on the
/// browser. Returns the channel the editor just authorised.
///
/// `open` is a seam so tests (and a future "copy the URL" fallback) can skip
/// launching a browser.
pub(crate) fn sign_in<H: HttpTransport, S: TokenStore>(
    session: &mut AuthSession<H, S>,
    open: &dyn Fn(&str) -> Result<(), String>,
) -> Result<String, YoutubeError> {
    let credentials = session.credentials()?;
    let pkce = Pkce::generate();
    let state = random_token();
    let server = LoopbackServer::bind()?;
    let redirect_uri = server.redirect_uri();
    let url = consent_url(&credentials.client_id, &redirect_uri, &pkce, &state);
    open(&url).map_err(|error| {
        YoutubeError::Auth(format!(
            "Could not open a browser for the Google sign-in ({error}). The address to open by \
             hand is {url}"
        ))
    })?;
    let code = server.wait_for_code(&state, SIGN_IN_TIMEOUT)?;
    session.finish_sign_in(&code, pkce.verifier(), &redirect_uri, unix_now())?;
    session.channel_name()
}

// ---------------------------------------------------------------------------
// UI state
// ---------------------------------------------------------------------------

/// What the upload screen shows about the YouTube connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AuthState {
    /// No refresh token in the Keychain.
    Disconnected,
    /// The browser is open and we are waiting for the redirect.
    Connecting,
    /// A token works and `channels.list` named the channel.
    Connected { channel: String },
    /// The last attempt failed; `message` is the plain-language reason.
    Failed { message: String },
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::Arc;

    // ---- test doubles -----------------------------------------------------

    struct FakeHttp {
        sent: Mutex<Vec<HttpRequest>>,
        replies: Mutex<VecDeque<HttpResponse>>,
    }

    impl FakeHttp {
        fn new(replies: Vec<HttpResponse>) -> Self {
            Self {
                sent: Mutex::new(Vec::new()),
                replies: Mutex::new(replies.into()),
            }
        }

        fn sent(&self) -> Vec<HttpRequest> {
            self.sent.lock().unwrap().clone()
        }
    }

    impl HttpTransport for FakeHttp {
        fn send(&self, request: &HttpRequest) -> Result<HttpResponse, YoutubeError> {
            self.sent.lock().unwrap().push(request.clone());
            self.replies
                .lock()
                .unwrap()
                .pop_front()
                .ok_or_else(|| YoutubeError::Network("no canned reply left".into()))
        }
    }

    struct FakeStore {
        token: Mutex<Option<String>>,
        writes: Mutex<Vec<String>>,
        cleared: Mutex<bool>,
    }

    impl FakeStore {
        fn empty() -> Self {
            Self {
                token: Mutex::new(None),
                writes: Mutex::new(Vec::new()),
                cleared: Mutex::new(false),
            }
        }

        fn with(token: &str) -> Self {
            let store = Self::empty();
            *store.token.lock().unwrap() = Some(token.to_string());
            store
        }
    }

    impl TokenStore for FakeStore {
        fn load(&self) -> Result<Option<String>, YoutubeError> {
            Ok(self.token.lock().unwrap().clone())
        }

        fn save(&self, refresh_token: &str) -> Result<(), YoutubeError> {
            *self.token.lock().unwrap() = Some(refresh_token.to_string());
            self.writes.lock().unwrap().push(refresh_token.to_string());
            Ok(())
        }

        fn clear(&self) -> Result<(), YoutubeError> {
            *self.token.lock().unwrap() = None;
            *self.cleared.lock().unwrap() = true;
            Ok(())
        }
    }

    #[derive(Clone)]
    struct FakeCommands {
        calls: Arc<Mutex<Vec<Vec<String>>>>,
        reply: Arc<CommandOutput>,
    }

    impl FakeCommands {
        fn new(status: i32, stdout: &str, stderr: &str) -> Self {
            Self {
                calls: Arc::new(Mutex::new(Vec::new())),
                reply: Arc::new(CommandOutput {
                    status,
                    success: status == 0,
                    stdout: stdout.to_string(),
                    stderr: stderr.to_string(),
                }),
            }
        }

        fn calls(&self) -> Vec<Vec<String>> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl CommandRunner for FakeCommands {
        fn run(&self, program: &str, args: &[String]) -> Result<CommandOutput, String> {
            assert_eq!(program, "security");
            let mut call = vec![program.to_string()];
            call.extend(args.iter().cloned());
            self.calls.lock().unwrap().push(call);
            Ok((*self.reply).clone())
        }
    }

    fn response(status: u16, body: &str) -> HttpResponse {
        HttpResponse {
            status,
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: body.as_bytes().to_vec(),
        }
    }

    fn credentials() -> Credentials {
        Credentials {
            client_id: "client-id.apps.googleusercontent.com".into(),
            client_secret: "shhh".into(),
        }
    }

    fn session(http: FakeHttp, store: FakeStore) -> AuthSession<FakeHttp, FakeStore> {
        AuthSession::new(http, store, Box::new(|| Ok(credentials())))
    }

    fn param<'a>(request: &'a HttpRequest, key: &str) -> Option<String> {
        request
            .query()
            .into_iter()
            .find(|(existing, _)| existing == key)
            .map(|(_, value)| value)
    }

    fn form_param(request: &HttpRequest, key: &str) -> Option<String> {
        let body = String::from_utf8_lossy(&request.body).into_owned();
        parse_query(&body)
            .into_iter()
            .find(|(existing, _)| existing == key)
            .map(|(_, value)| value)
    }

    // ---- PKCE and encoding ------------------------------------------------

    #[test]
    fn pkce_challenge_matches_the_rfc_7636_vector() {
        // RFC 7636 Appendix B: the verifier and the challenge it must produce.
        let pkce = Pkce::from_verifier("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk");
        assert_eq!(
            pkce.challenge(),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        assert_eq!(
            pkce.verifier(),
            "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"
        );
    }

    #[test]
    fn generated_verifiers_are_url_safe_and_inside_the_rfc_range() {
        let first = Pkce::generate();
        let second = Pkce::generate();
        assert!(
            (43..=128).contains(&first.verifier().len()),
            "verifier length {} outside 43-128",
            first.verifier().len()
        );
        assert!(first
            .verifier()
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || ch == '.'));
        assert_ne!(first.verifier(), second.verifier());
        assert_ne!(first.challenge(), second.challenge());
    }

    #[test]
    fn sha256_matches_the_fips_180_4_vectors() {
        let hex = |digest: [u8; 32]| {
            digest
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        };
        assert_eq!(
            hex(sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex(sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn base64url_is_unpadded_and_uses_the_url_alphabet() {
        assert_eq!(base64url(b""), "");
        assert_eq!(base64url(b"f"), "Zg");
        assert_eq!(base64url(b"fo"), "Zm8");
        assert_eq!(base64url(b"foo"), "Zm9v");
        assert_eq!(base64url(&[0xfb, 0xff]), "-_8");
    }

    #[test]
    fn urlencoding_round_trips_reserved_characters() {
        assert_eq!(urlencode("a b/c:d"), "a%20b%2Fc%3Ad");
        assert_eq!(
            urlencode(SCOPE),
            "https%3A%2F%2Fwww.googleapis.com%2Fauth%2Fyoutube.force-ssl"
        );
        assert_eq!(urldecode("a%20b%2Fc%3Ad"), "a b/c:d");
        assert_eq!(urldecode("Le%C3%B3n"), "León");
        // Browsers send a space as `+` in query strings.
        assert_eq!(urldecode("a+b"), "a b");
        // A broken escape stays literal instead of vanishing.
        assert_eq!(urldecode("100%"), "100%");
    }

    #[test]
    fn query_parsing_decodes_both_halves() {
        assert_eq!(
            parse_query("code=4%2Fabc&state=x-y"),
            vec![
                ("code".to_string(), "4/abc".to_string()),
                ("state".to_string(), "x-y".to_string())
            ]
        );
        assert!(parse_query("").is_empty());
    }

    #[test]
    fn response_headers_are_read_case_insensitively() {
        // Ticket 03 resumes from `Range`, which arrives with this exact casing.
        let response = HttpResponse {
            status: 308,
            headers: vec![("Range".into(), "bytes=0-255".into())],
            body: Vec::new(),
        };
        assert_eq!(response.header("range"), Some("bytes=0-255"));
        assert_eq!(response.header("Range"), Some("bytes=0-255"));
        assert_eq!(response.header("Content-Range"), None);
    }

    // ---- consent URL ------------------------------------------------------

    #[test]
    fn consent_url_requests_offline_access_with_s256_pkce() {
        let pkce = Pkce::from_verifier("verifier-value");
        let url = consent_url(
            "client-id.apps.googleusercontent.com",
            "http://127.0.0.1:51234/oauth2callback",
            &pkce,
            "state-1",
        );
        assert!(url.starts_with("https://accounts.google.com/o/oauth2/v2/auth?"));
        let request = HttpRequest::get(url.as_str());
        assert_eq!(
            param(&request, "client_id").as_deref(),
            Some("client-id.apps.googleusercontent.com")
        );
        assert_eq!(
            param(&request, "redirect_uri").as_deref(),
            Some("http://127.0.0.1:51234/oauth2callback")
        );
        assert_eq!(param(&request, "response_type").as_deref(), Some("code"));
        assert_eq!(param(&request, "access_type").as_deref(), Some("offline"));
        assert_eq!(param(&request, "prompt").as_deref(), Some("consent"));
        assert_eq!(
            param(&request, "code_challenge_method").as_deref(),
            Some("S256")
        );
        assert_eq!(
            param(&request, "code_challenge").as_deref(),
            Some(pkce.challenge())
        );
        assert_eq!(param(&request, "state").as_deref(), Some("state-1"));
        // The verifier itself must never travel in the URL.
        assert!(!url.contains("verifier-value"));
    }

    #[test]
    fn consent_url_asks_for_the_force_ssl_scope() {
        let url = consent_url(
            "id",
            "http://127.0.0.1:1/oauth2callback",
            &Pkce::generate(),
            "s",
        );
        assert_eq!(
            param(&HttpRequest::get(url), "scope").as_deref(),
            Some(SCOPE)
        );
    }

    // ---- redirect handling ------------------------------------------------

    fn get(target: &str) -> String {
        format!("GET {target} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
    }

    #[test]
    fn callback_with_matching_state_yields_the_code() {
        let reply = handle_callback(&get("/oauth2callback?state=abc&code=4%2Fxyz"), "abc");
        assert_eq!(reply.status, 200);
        assert_eq!(reply.code.as_deref(), Some("4/xyz"));
        assert!(!reply.keep_listening);
    }

    #[test]
    fn callback_with_a_mismatched_state_is_rejected() {
        let reply = handle_callback(&get("/oauth2callback?state=other&code=4%2Fxyz"), "abc");
        assert_eq!(reply.status, 400);
        assert_eq!(reply.code, None);
        assert!(reply.body.contains("rejected"));
        assert!(!reply.keep_listening);
    }

    #[test]
    fn callback_without_a_state_is_rejected() {
        let reply = handle_callback(&get("/oauth2callback?code=4%2Fxyz"), "abc");
        assert_eq!(reply.status, 400);
        assert_eq!(reply.code, None);
    }

    #[test]
    fn unrelated_paths_keep_the_listener_waiting() {
        // Browsers ask for a favicon; that must not end the flow.
        let reply = handle_callback(&get("/favicon.ico"), "abc");
        assert_eq!(reply.status, 404);
        assert!(reply.keep_listening);
        assert_eq!(reply.code, None);
    }

    #[test]
    fn a_cancelled_sign_in_is_reported_in_plain_language() {
        let reply = handle_callback(&get("/oauth2callback?error=access_denied&state=abc"), "abc");
        assert_eq!(reply.status, 400);
        assert_eq!(reply.code, None);
        assert!(reply.body.contains("cancelled"));
        assert!(!reply.keep_listening);
    }

    #[test]
    fn a_missing_code_asks_the_editor_to_try_again() {
        let reply = handle_callback(&get("/oauth2callback?state=abc"), "abc");
        assert_eq!(reply.status, 400);
        assert!(
            reply.body.contains("try signing in again")
                || reply.body.contains("Try signing in again")
        );
    }

    #[test]
    fn only_get_is_answered_on_the_redirect_path() {
        let reply = handle_callback(
            "POST /oauth2callback?state=abc&code=x HTTP/1.1\r\n\r\n",
            "abc",
        );
        assert_eq!(reply.status, 405);
        assert_eq!(reply.code, None);
    }

    #[test]
    fn the_loopback_redirect_uri_uses_an_ephemeral_loopback_port() {
        let server = LoopbackServer::bind().expect("loopback bind");
        assert_ne!(server.port(), 0);
        assert_eq!(
            server.redirect_uri(),
            format!("http://127.0.0.1:{}/oauth2callback", server.port())
        );
    }

    // ---- client config ----------------------------------------------------

    #[test]
    fn credentials_parse_from_the_flat_config_shape() {
        let parsed = parse_credentials(r#"{"client_id":"id","client_secret":"secret"}"#)
            .expect("flat shape");
        assert_eq!(parsed.client_id, "id");
        assert_eq!(parsed.client_secret, "secret");
    }

    #[test]
    fn credentials_parse_from_googles_installed_app_shape() {
        let parsed = parse_credentials(
            r#"{"installed":{"client_id":"id","project_id":"p","client_secret":"secret"}}"#,
        )
        .expect("installed shape");
        assert_eq!(parsed.client_id, "id");
        assert_eq!(parsed.client_secret, "secret");
    }

    #[test]
    fn a_missing_client_id_points_at_the_config_file() {
        let error = parse_credentials(r#"{"client_secret":"secret"}"#).unwrap_err();
        let message = error.message();
        assert!(message.contains("youtube-client.json"), "{message}");
        assert!(message.contains("client_id"), "{message}");
    }

    #[test]
    fn a_broken_config_file_does_not_panic() {
        let error = parse_credentials("not json").unwrap_err();
        assert!(error.message().contains("youtube-client.json"));
    }

    #[test]
    fn debug_output_never_prints_the_client_secret() {
        let printed = format!("{:?}", credentials());
        assert!(!printed.contains("shhh"), "{printed}");
        assert!(printed.contains("client-id"));
    }

    // ---- Keychain boundary ------------------------------------------------

    #[test]
    fn the_keychain_reads_the_stored_refresh_token() {
        let commands = FakeCommands::new(0, "1//refresh-token\n", "");
        let store = KeychainStore::new(commands.clone(), KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT);
        assert_eq!(store.load().unwrap().as_deref(), Some("1//refresh-token"));
        assert_eq!(
            commands.calls(),
            vec![vec![
                "security".to_string(),
                "find-generic-password".to_string(),
                "-s".to_string(),
                "com.jesusgallego.video-cropper".to_string(),
                "-a".to_string(),
                "youtube".to_string(),
                "-w".to_string(),
            ]]
        );
    }

    #[test]
    fn the_keychain_treats_a_missing_item_as_not_signed_in() {
        let commands = FakeCommands::new(44, "", "security: item not found");
        let store = KeychainStore::new(commands, KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT);
        assert_eq!(store.load().unwrap(), None);
    }

    #[test]
    fn the_keychain_saves_with_replace() {
        let commands = FakeCommands::new(0, "", "");
        let store = KeychainStore::new(commands.clone(), KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT);
        store.save("1//new-token").unwrap();
        assert_eq!(
            commands.calls(),
            vec![vec![
                "security".to_string(),
                "add-generic-password".to_string(),
                "-s".to_string(),
                "com.jesusgallego.video-cropper".to_string(),
                "-a".to_string(),
                "youtube".to_string(),
                "-w".to_string(),
                "1//new-token".to_string(),
                "-U".to_string(),
            ]]
        );
    }

    #[test]
    fn clearing_a_missing_token_is_not_an_error() {
        let commands = FakeCommands::new(44, "", "security: item not found");
        let store = KeychainStore::new(commands, KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT);
        store.clear().unwrap();
    }

    #[test]
    fn a_failing_keychain_command_is_plain_language() {
        let commands = FakeCommands::new(1, "", "security: SecKeychainItemCreate failed");
        let store = KeychainStore::new(commands, KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT);
        let error = store.save("1//token").unwrap_err();
        let message = error.message();
        assert!(message.contains("Keychain"), "{message}");
        assert!(message.contains("SecKeychainItemCreate"), "{message}");
    }

    // ---- token exchange and refresh --------------------------------------

    #[test]
    fn exchanging_a_code_posts_the_pkce_verifier() {
        let http = FakeHttp::new(vec![response(
            200,
            r#"{"access_token":"ya29.access","expires_in":3599,"refresh_token":"1//refresh","scope":"s","token_type":"Bearer"}"#,
        )]);
        let store = FakeStore::empty();
        let mut session = session(http, store);
        session
            .finish_sign_in(
                "4/code",
                "the-verifier",
                "http://127.0.0.1:42/oauth2callback",
                100,
            )
            .expect("exchange");

        let request = &session.http.sent()[0];
        assert_eq!(request.method, "POST");
        assert_eq!(request.url, TOKEN_ENDPOINT);
        assert_eq!(
            form_param(request, "grant_type").as_deref(),
            Some("authorization_code")
        );
        assert_eq!(form_param(request, "code").as_deref(), Some("4/code"));
        assert_eq!(
            form_param(request, "code_verifier").as_deref(),
            Some("the-verifier")
        );
        assert_eq!(
            form_param(request, "redirect_uri").as_deref(),
            Some("http://127.0.0.1:42/oauth2callback")
        );
        assert_eq!(
            form_param(request, "client_secret").as_deref(),
            Some("shhh")
        );
        // The refresh token is persisted; the access token is only cached.
        assert_eq!(
            session.store.token.lock().unwrap().as_deref(),
            Some("1//refresh")
        );
        assert_eq!(session.access_token_at(100).unwrap(), "ya29.access");
    }

    #[test]
    fn a_token_error_keeps_googles_description() {
        let http = FakeHttp::new(vec![response(
            400,
            r#"{"error":"invalid_grant","error_description":"Bad Request"}"#,
        )]);
        let mut session = session(http, FakeStore::empty());
        let error = session
            .finish_sign_in("4/code", "v", "http://127.0.0.1:1/oauth2callback", 0)
            .unwrap_err();
        let message = error.message();
        assert!(message.contains("invalid_grant"), "{message}");
        assert!(message.contains("Bad Request"), "{message}");
        assert!(message.contains("sign in again"), "{message}");
    }

    #[test]
    fn a_refresh_uses_the_stored_refresh_token_and_is_cached() {
        let http = FakeHttp::new(vec![response(
            200,
            r#"{"access_token":"ya29.first","expires_in":3599}"#,
        )]);
        let mut session = session(http, FakeStore::with("1//refresh"));

        let first = session.access_token_at(1_000).unwrap();
        let second = session.access_token_at(1_010).unwrap();
        assert_eq!(first, "ya29.first");
        assert_eq!(second, "ya29.first");

        let sent = session.http.sent();
        assert_eq!(sent.len(), 1, "the cached token must not refresh again");
        assert_eq!(
            form_param(&sent[0], "grant_type").as_deref(),
            Some("refresh_token")
        );
        assert_eq!(
            form_param(&sent[0], "refresh_token").as_deref(),
            Some("1//refresh")
        );
        assert_eq!(
            form_param(&sent[0], "client_id").as_deref(),
            Some("client-id.apps.googleusercontent.com")
        );
    }

    #[test]
    fn an_expiring_access_token_is_refreshed_silently() {
        let http = FakeHttp::new(vec![
            response(200, r#"{"access_token":"ya29.old","expires_in":100}"#),
            response(200, r#"{"access_token":"ya29.new","expires_in":3600}"#),
        ]);
        let mut session = session(http, FakeStore::with("1//refresh"));
        assert_eq!(session.access_token_at(500).unwrap(), "ya29.old");
        // 100 s lifetime with a 60 s margin: expired at 500 + 41.
        assert_eq!(session.access_token_at(541).unwrap(), "ya29.new");
        assert_eq!(session.http.sent().len(), 2);
    }

    #[test]
    fn without_a_stored_token_the_editor_is_asked_to_sign_in() {
        let http = FakeHttp::new(vec![]);
        let mut session = session(http, FakeStore::empty());
        assert!(!session.has_stored_token().unwrap());
        let error = session.access_token_at(0).unwrap_err();
        assert!(error.message().contains("Not signed in"), "{error}");
        assert!(session.http.sent().is_empty(), "no network without a token");
    }

    #[test]
    fn signed_out_sessions_forget_the_cached_token_and_clear_the_keychain() {
        let http = FakeHttp::new(vec![response(
            200,
            r#"{"access_token":"ya29.access","expires_in":3600}"#,
        )]);
        let mut session = session(http, FakeStore::with("1//refresh"));
        session.access_token_at(0).unwrap();
        session.sign_out().unwrap();
        assert!(session.cached.is_none());
        assert!(*session.store.cleared.lock().unwrap());
        assert!(session.store.token.lock().unwrap().is_none());
    }

    #[test]
    fn an_authorized_call_sends_the_bearer_token() {
        let http = FakeHttp::new(vec![
            response(200, r#"{"access_token":"ya29.access","expires_in":3600}"#),
            response(200, r#"{"items":[]}"#),
        ]);
        let mut session = session(http, FakeStore::with("1//refresh"));
        let response = session
            .send_authorized(HttpRequest::get(
                "https://www.googleapis.com/youtube/v3/videos",
            ))
            .unwrap();
        assert_eq!(response.status, 200);
        let sent = session.http.sent();
        assert_eq!(sent[1].header("Authorization"), Some("Bearer ya29.access"));
    }

    #[test]
    fn a_401_refreshes_once_and_replays_the_call() {
        let http = FakeHttp::new(vec![
            response(200, r#"{"access_token":"ya29.stale","expires_in":3600}"#),
            response(
                401,
                r#"{"error":{"code":401,"message":"Invalid Credentials"}}"#,
            ),
            response(200, r#"{"access_token":"ya29.fresh","expires_in":3600}"#),
            response(200, r#"{"items":[]}"#),
        ]);
        let mut session = session(http, FakeStore::with("1//refresh"));
        let response = session
            .send_authorized(HttpRequest::get(
                "https://www.googleapis.com/youtube/v3/channels",
            ))
            .unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(response.text(), r#"{"items":[]}"#);
        let sent = session.http.sent();
        assert_eq!(sent.len(), 4);
        assert_eq!(sent[1].header("Authorization"), Some("Bearer ya29.stale"));
        assert_eq!(sent[3].header("Authorization"), Some("Bearer ya29.fresh"));
    }

    // ---- channel ----------------------------------------------------------

    #[test]
    fn channel_name_reads_the_first_item_title() {
        let http = FakeHttp::new(vec![
            response(200, r#"{"access_token":"ya29.access","expires_in":3600}"#),
            response(
                200,
                r#"{"items":[{"id":"UC1","snippet":{"title":"Palencia CF"}}]}"#,
            ),
        ]);
        let mut session = session(http, FakeStore::with("1//refresh"));
        assert_eq!(session.channel_name().unwrap(), "Palencia CF");
        let sent = session.http.sent();
        let call = &sent[1];
        assert!(call
            .url
            .starts_with("https://www.googleapis.com/youtube/v3/channels?"));
        assert_eq!(param(call, "part").as_deref(), Some("snippet"));
        assert_eq!(param(call, "mine").as_deref(), Some("true"));
        assert_eq!(call.header("Authorization"), Some("Bearer ya29.access"));
    }

    #[test]
    fn an_account_without_a_channel_is_explained() {
        let error = channel_title(&serde_json::json!({"items": []})).unwrap_err();
        assert!(error.message().contains("no YouTube channel"), "{error}");
    }

    #[test]
    fn a_personal_mode_mismatch_explains_itself() {
        let error = api_error(&response(
            403,
            r#"{"error":{"code":403,"message":"The user is not authorized","errors":[{"reason":"client_user_mismatch","message":"mismatch"}]}}"#,
        ));
        let message = error.message();
        assert!(message.contains("Personal-mode"), "{message}");
        assert!(message.contains("client_user_mismatch"), "{message}");
    }

    #[test]
    fn a_rejected_client_points_at_the_config_file() {
        let error = api_error(&response(
            401,
            r#"{"error":"invalid_client","error_description":"Unauthorized"}"#,
        ));
        let message = error.message();
        assert!(message.contains("youtube-client.json"), "{message}");
    }

    #[test]
    fn an_api_error_keeps_the_message_when_it_is_not_json() {
        let error = api_error(&HttpResponse {
            status: 500,
            headers: Vec::new(),
            body: b"backend error".to_vec(),
        });
        assert_eq!(
            error.message(),
            "YouTube refused the call (500): backend error"
        );
    }
}
