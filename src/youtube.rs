//! YouTube Data API client: OAuth (Personal-mode desktop flow, PKCE, loopback
//! redirect), refresh-token storage in the macOS Keychain, silent token
//! refresh and `channels.list?mine=true`.
//!
//! No GPUI types live here: every rule below is plain data and plain functions,
//! and every network call goes through the [`HttpTransport`] seam so tests run
//! offline. Tickets 03-06 build on [`AuthSession::send_authorized`] and
//! [`AuthSession::get_json`].

use std::fmt;
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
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
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct HttpRequest {
    pub(crate) method: String,
    pub(crate) url: String,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: Vec<u8>,
}

/// Requests carry `Authorization: Bearer …` once they are sent, and a derived
/// `Debug` would print the token into any log line or panic message. Same rule
/// as [`Credentials`]: the shape is useful, the secret is not.
impl fmt::Debug for HttpRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let headers = self
            .headers
            .iter()
            .map(|(name, value)| {
                let value = if name.eq_ignore_ascii_case("Authorization") {
                    "<redacted>"
                } else {
                    value.as_str()
                };
                (name.as_str(), value)
            })
            .collect::<Vec<_>>();
        f.debug_struct("HttpRequest")
            .field("method", &self.method)
            .field("url", &self.url)
            .field("headers", &headers)
            .field("body_len", &self.body.len())
            .finish()
    }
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

    /// JSON POST, which is what the resumable-session initiation speaks.
    pub(crate) fn post_json(url: impl Into<String>, body: &serde_json::Value) -> Self {
        Self {
            method: "POST".into(),
            url: url.into(),
            headers: vec![
                (
                    "Content-Type".into(),
                    "application/json; charset=UTF-8".into(),
                ),
                ("Accept".into(), "application/json".into()),
            ],
            // `json!` values are serialisable by construction; a failure here
            // would be a programming error, and an empty body is the honest
            // result rather than a panic on a worker thread.
            body: serde_json::to_vec(body).unwrap_or_default(),
        }
    }

    /// JSON PUT, which is what `videos.update` speaks.
    pub(crate) fn put_json(url: impl Into<String>, body: &serde_json::Value) -> Self {
        Self {
            method: "PUT".into(),
            ..Self::post_json(url, body)
        }
    }

    /// A request whose body is raw bytes: the thumbnail upload is one media
    /// POST of a JPEG, not JSON.
    pub(crate) fn post_bytes(url: impl Into<String>, content_type: &str, body: Vec<u8>) -> Self {
        Self {
            method: "POST".into(),
            url: url.into(),
            headers: vec![
                ("Content-Type".into(), content_type.to_string()),
                ("Accept".into(), "application/json".into()),
            ],
            body,
        }
    }

    /// A request whose payload is streamed from disk by
    /// [`HttpTransport::send_file`]; `body` stays empty on purpose so a
    /// multi-gigabyte file never lands in memory.
    pub(crate) fn without_body(method: &str, url: impl Into<String>) -> Self {
        Self {
            method: method.into(),
            url: url.into(),
            headers: Vec::new(),
            body: Vec::new(),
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

/// One HTTP response. Headers are kept as a list so `Location` (the resumable
/// session URI) and `Range` (resume) survive verbatim.
#[derive(Clone, Debug, Default)]
pub(crate) struct HttpResponse {
    pub(crate) status: u16,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: Vec<u8>,
}

impl HttpResponse {
    /// Read one header case-insensitively; `Location` and `Range` are how the
    /// resumable protocol talks.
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

/// Cooperative cancel for a running transfer. The worker checks it at every
/// chunk boundary, so cancelling never waits for a multi-gigabyte PUT.
pub(crate) type CancelFlag = Arc<AtomicBool>;

/// A fresh, uncancelled flag. One per upload attempt, so a cancelled transfer
/// cannot poison the next one.
pub(crate) fn cancel_flag() -> CancelFlag {
    Arc::new(AtomicBool::new(false))
}

pub(crate) fn cancel(flag: &CancelFlag) {
    flag.store(true, Ordering::SeqCst);
}

pub(crate) fn is_cancelled(flag: &CancelFlag) -> bool {
    flag.load(Ordering::SeqCst)
}

/// The bytes of a file to stream, never the bytes themselves.
#[derive(Clone, Debug)]
pub(crate) struct FileBody {
    pub(crate) path: PathBuf,
    /// First byte to send (`0` for a fresh transfer; ticket 06 resumes here).
    pub(crate) offset: u64,
    /// How many bytes to send from `offset`.
    pub(crate) len: u64,
    /// Checked between chunks; a set flag aborts with
    /// [`YoutubeError::Cancelled`].
    pub(crate) cancel: Option<CancelFlag>,
}

impl FileBody {
    /// Total size of the video, needed for `Content-Range`'s `/<total>`.
    pub(crate) fn total(&self) -> u64 {
        self.offset + self.len
    }
}

/// The one place bytes leave the process. Tests replace this.
pub(crate) trait HttpTransport: Send + Sync {
    fn send(&self, request: &HttpRequest) -> Result<HttpResponse, YoutubeError>;

    /// Stream `body` with `request`'s method, URL and headers, calling
    /// `progress` with the running byte count as chunks leave the process.
    /// The transport owns the read loop, so memory stays bounded however big
    /// the file is; `request.body` is ignored.
    fn send_file(
        &self,
        request: &HttpRequest,
        body: &FileBody,
        progress: &mut dyn FnMut(u64),
    ) -> Result<HttpResponse, YoutubeError>;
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
        finish_response(result)
    }

    fn send_file(
        &self,
        request: &HttpRequest,
        body: &FileBody,
        progress: &mut dyn FnMut(u64),
    ) -> Result<HttpResponse, YoutubeError> {
        let mut file = std::fs::File::open(&body.path).map_err(|error| {
            YoutubeError::Network(format!(
                "Could not read {} for the upload: {error}",
                body.path.display()
            ))
        })?;
        if body.offset > 0 {
            file.seek(SeekFrom::Start(body.offset)).map_err(|error| {
                YoutubeError::Network(format!(
                    "Could not seek to byte {} in {}: {error}",
                    body.offset,
                    body.path.display()
                ))
            })?;
        }
        let mut outgoing = self.agent.request(&request.method, &request.url);
        for (name, value) in &request.headers {
            outgoing = outgoing.set(name, value);
        }
        let reader = ProgressReader {
            inner: file.take(body.len),
            cancel: body.cancel.clone(),
            progress,
            sent: 0,
            last_report: Instant::now(),
        };
        let result = match outgoing.send(reader) {
            Ok(response) => Ok(response),
            Err(error) => {
                if body.cancel.as_ref().is_some_and(is_cancelled) {
                    return Err(YoutubeError::Cancelled);
                }
                Err(error)
            }
        };
        finish_response(result)
    }
}

/// How often the transfer tells the UI how many bytes have left. The export
/// progress bar polls at 50 ms, so 100 ms keeps the bar smooth without
/// reporting every 16 KB chunk.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

/// The file, one buffer at a time, with the byte count and the cancel flag
/// checked on the way out. This is what keeps memory constant on a 3 GB upload.
struct ProgressReader<'a> {
    inner: std::io::Take<std::fs::File>,
    cancel: Option<CancelFlag>,
    progress: &'a mut dyn FnMut(u64),
    sent: u64,
    last_report: Instant,
}

impl Read for ProgressReader<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        if self.cancel.as_ref().is_some_and(is_cancelled) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                "upload cancelled",
            ));
        }
        let read = self.inner.read(buffer)?;
        self.sent += read as u64;
        let now = Instant::now();
        if read == 0 || now.duration_since(self.last_report) >= PROGRESS_INTERVAL {
            self.last_report = now;
            (self.progress)(self.sent);
        }
        Ok(read)
    }
}

/// Turn a ureq result into the crate's response shape: `4xx`/`5xx` arrive as an
/// error that still carries the body, which is where Google puts the
/// explanation we show the editor.
fn finish_response(
    result: Result<ureq::Response, ureq::Error>,
) -> Result<HttpResponse, YoutubeError> {
    let response = match result {
        Ok(response) => response,
        Err(ureq::Error::Status(_, response)) => response,
        Err(ureq::Error::Transport(error)) => {
            return Err(YoutubeError::Network(format!(
                "Could not reach YouTube: {error}"
            )))
        }
    };
    {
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

/// The URL the browser is opened at.
///
/// `access_type=offline` is always sent, but `prompt=consent` only when there is
/// no refresh token in the Keychain yet (ticket 02): forcing the consent screen
/// on every sign-in makes the editor click through it for nothing. Without a
/// first consent Google returns no refresh token at all, which is why the first
/// sign-in asks for one.
pub(crate) fn consent_url(
    client_id: &str,
    redirect_uri: &str,
    pkce: &Pkce,
    state: &str,
    needs_refresh_token: bool,
) -> String {
    let mut params = vec![
        ("client_id".to_string(), client_id.to_string()),
        ("redirect_uri".to_string(), redirect_uri.to_string()),
        ("response_type".to_string(), "code".to_string()),
        ("scope".to_string(), SCOPE.to_string()),
        ("access_type".to_string(), "offline".to_string()),
        ("include_granted_scopes".to_string(), "true".to_string()),
        ("code_challenge".to_string(), pkce.challenge().to_string()),
        ("code_challenge_method".to_string(), "S256".to_string()),
        ("state".to_string(), state.to_string()),
    ];
    if needs_refresh_token {
        params.push(("prompt".to_string(), "consent".to_string()));
    }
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
pub(crate) fn config_path() -> Option<PathBuf> {
    support_dir().map(|dir| dir.join(CONFIG_FILE))
}

/// `~/Library/Application Support/Video Cropper` — the one writable home on
/// macOS for state that is not a credential (the OAuth client, the caches, the
/// upload record). [`crate::utils::support_dir`] is the one place that path is
/// built; `None` means there is no `HOME` to build it from, so nothing is
/// cached rather than written to a relative path.
pub(crate) fn support_dir() -> Option<PathBuf> {
    crate::utils::support_dir()
}

/// Human-readable location used in error copy: the editor has to be able to
/// find the file without reading source. It is the literal documented path, so
/// the sentence reads the same whatever `HOME` happens to be.
pub(crate) fn config_hint() -> String {
    format!("~/Library/Application Support/Video Cropper/{CONFIG_FILE}")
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
    let path = config_path().ok_or_else(|| {
        YoutubeError::Config(format!(
            "No YouTube client found: this machine has no home folder, so the OAuth client \
             at {} cannot be read. Save the client JSON from Google Cloud there (the app \
             never creates or uploads this file).",
            config_hint()
        ))
    })?;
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
    /// Sign-in rejected, cancelled, or a token Google refused.
    Auth(String),
    /// No refresh token in the Keychain: the editor has not signed in yet. Its
    /// own variant because "not signed in" is a different screen state from a
    /// rejected sign-in, even though the same button fixes both.
    NotSignedIn,
    /// An API call came back non-2xx.
    Api {
        status: u16,
        message: String,
        reason: Option<String>,
    },
    /// The channel behind the token is not allowed to upload at all (no
    /// verified channel, or long uploads disabled). A channel problem, not a
    /// file or network one, so the screen can say which.
    Channel(String),
    /// The Keychain refused to read or write the refresh token.
    Keychain(String),
    /// The chosen playlist cannot take the video (deleted, not this channel's,
    /// unsupported). Its own variant so the sentence written for that case is
    /// never re-labelled as a network failure by the screen's failure mapper.
    PlaylistStep(String),
    /// The editor cancelled the transfer. Not a failure, so the screen says so
    /// in plain language instead of red.
    Cancelled,
}

impl YoutubeError {
    /// One plain-language sentence, safe to show in the status row.
    ///
    /// No status codes: "403" is not something an editor can act on, while
    /// Google's own message and reason name what the channel or playlist did
    /// wrong.
    pub(crate) fn message(&self) -> String {
        match self {
            YoutubeError::Config(message)
            | YoutubeError::Network(message)
            | YoutubeError::Auth(message)
            | YoutubeError::Keychain(message)
            | YoutubeError::Channel(message)
            | YoutubeError::PlaylistStep(message) => message.clone(),
            YoutubeError::NotSignedIn => {
                "Not signed in to YouTube. Sign in from the upload screen first.".into()
            }
            YoutubeError::Cancelled => {
                "The upload was cancelled. The file is still on disk.".into()
            }
            YoutubeError::Api {
                message, reason, ..
            } => match reason.as_deref() {
                Some("client_user_mismatch") => {
                    "This Google account is not the one that created the Cloud project. \
                     A Personal-mode OAuth client only authorises that single account \
                     (client_user_mismatch). Sign in with it, or switch the project to \
                     External in the Cloud console."
                        .into()
                }
                Some("invalid_client") | Some("unauthorized_client") => format!(
                    "Google rejected the app's client id or secret ({message}). Check {} \
                     against the OAuth client in your Cloud project.",
                    config_hint()
                ),
                Some("invalid_grant") => format!(
                    "Google no longer accepts the stored YouTube sign-in \
                     (invalid_grant: {message}). Disconnect and sign in again."
                ),
                Some(reason) => {
                    format!("YouTube refused the call ({reason}): {message}")
                }
                None => format!("YouTube refused the call: {message}"),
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

/// `channels.list?mine=true` for the signed-in account. `part=snippet,status`
/// is still one unit and answers both questions the screen asks: who are we
/// connected as, and may this channel upload long videos at all.
pub(crate) fn channel_url() -> String {
    format!("{API_BASE}/channels?part=snippet,status&mine=true")
}

/// Whether the channel may upload at all. `status.longUploadStatus` is
/// `allowed`, `eligible` or `denied`; an absent field predates the flag and is
/// not a rejection, so only an explicit `denied` blocks the transfer.
pub(crate) fn channel_can_upload(json: &serde_json::Value) -> bool {
    match json
        .pointer("/items/0/status/longUploadStatus")
        .and_then(|value| value.as_str())
    {
        Some(status) => !status.trim().eq_ignore_ascii_case("denied"),
        None => true,
    }
}

/// The channel-level refusal, in the editor's language: no status code, and a
/// recovery that happens in Studio rather than in this app.
pub(crate) fn channel_not_eligible() -> YoutubeError {
    YoutubeError::Channel(
        "This YouTube channel cannot take uploads: YouTube reports long uploads as \
         denied for it (an unverified channel, or uploads turned off). Check the \
         channel in YouTube Studio, then try again."
            .into(),
    )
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
        let refresh_token = self.store.load()?.ok_or(YoutubeError::NotSignedIn)?;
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
        let send = |session: &mut Self, request: HttpRequest| {
            let token = session.access_token()?;
            session
                .http
                .send(&request.with_header("Authorization", &bearer(&token)))
        };
        self.send_with_retry(send, request)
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

    /// Same replay rule as [`Self::send_authorized`], but the body streams from
    /// disk: a replay reopens the file instead of holding a multi-gigabyte
    /// buffer in memory, and `progress` restarts at zero for the second try.
    pub(crate) fn send_authorized_file(
        &mut self,
        request: HttpRequest,
        body: &FileBody,
        progress: &mut dyn FnMut(u64),
    ) -> Result<HttpResponse, YoutubeError> {
        let send = |session: &mut Self, request: HttpRequest| {
            let token = session.access_token()?;
            let authorized = request.with_header("Authorization", &bearer(&token));
            session.http.send_file(&authorized, body, &mut *progress)
        };
        self.send_with_retry(send, request)
    }

    /// The 401 rule, once: send the request, and when Google says the token is
    /// dead, drop the cached token, get a fresh one and replay the same request
    /// — exactly once, so a genuinely unauthorised call still fails.
    fn send_with_retry(
        &mut self,
        mut send: impl FnMut(&mut Self, HttpRequest) -> Result<HttpResponse, YoutubeError>,
        request: HttpRequest,
    ) -> Result<HttpResponse, YoutubeError> {
        let response = send(self, request.clone())?;
        if response.status != 401 {
            return Ok(response);
        }
        self.cached = None;
        send(self, request)
    }

    /// Display name of the channel the token belongs to.
    pub(crate) fn channel_name(&mut self) -> Result<String, YoutubeError> {
        let json = self.get_json(&channel_url())?;
        channel_title(&json)
    }

    /// Gate the transfer on the channel being able to upload at all, so a
    /// refusal reads as a channel problem before a single byte moves.
    pub(crate) fn check_channel_can_upload(&mut self) -> Result<(), YoutubeError> {
        let json = self.get_json(&channel_url())?;
        // No channel, no upload: `channel_title` already has copy for that.
        channel_title(&json)?;
        if channel_can_upload(&json) {
            Ok(())
        } else {
            Err(channel_not_eligible())
        }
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
// Resumable `videos.insert` (ticket 03)
// ---------------------------------------------------------------------------

/// The upload host is a different base path from the data API: the session is
/// created at `/upload/youtube/v3/videos`, the bytes go to the session URI it
/// returns.
pub(crate) const UPLOAD_BASE: &str = "https://www.googleapis.com/upload/youtube/v3";

/// Only ever MP4: the Concat tab emits H.264/AAC MP4.
pub(crate) const VIDEO_MIME: &str = "video/mp4";

/// `Sports` in the category list YouTube serves for `regionCode=ES` (and for
/// the default US list). Used when `videoCategories.list` cannot answer, so a
/// quota error or an offline moment never blocks an upload.
pub(crate) const DEFAULT_CATEGORY_ID: &str = "17";

/// Region asked of `videoCategories.list`; the app is for Spanish football.
pub(crate) const CATEGORY_REGION: &str = "ES";

/// Cached category id, next to the OAuth client in Application Support.
pub(crate) const CATEGORY_CACHE_FILE: &str = "youtube-category.json";

/// Where the resolved `categoryId` is remembered between runs; `None` when the
/// machine has no home folder, in which case nothing is cached.
pub(crate) fn category_cache_path() -> Option<PathBuf> {
    support_dir().map(|dir| dir.join(CATEGORY_CACHE_FILE))
}

/// The visibility this screen can give a video. `public` is deliberately not a
/// variant: the spec says this screen never publishes, so the type cannot say
/// it (publishing is a later, deliberate action in Studio).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Visibility {
    /// The default. YouTube's Spanish UI calls it "Oculto".
    #[default]
    Unlisted,
    /// Hidden even with the link.
    Private,
}

impl Visibility {
    /// Both choices, in the order the screen shows them.
    pub(crate) const ALL: [Visibility; 2] = [Visibility::Unlisted, Visibility::Private];

    /// The `status.privacyStatus` value YouTube expects, and the name this
    /// choice travels under in `upload.json`.
    pub(crate) fn privacy_status(self) -> &'static str {
        match self {
            Visibility::Unlisted => "unlisted",
            Visibility::Private => "private",
        }
    }

    /// The row label the editor reads.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Visibility::Unlisted => "Oculto (unlisted)",
            Visibility::Private => "Privado (private)",
        }
    }

    /// Read a persisted value back. An unknown name is `None`, so a record from
    /// a future version is ignored instead of guessed at.
    pub(crate) fn from_str(text: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|visibility| visibility.privacy_status() == text.trim())
    }
}

/// What the insert body carries before the bytes move. Edits made while the
/// transfer runs travel in ticket 04's finalize `videos.update`, so the values
/// here are a snapshot, not the last word.
#[derive(Clone, Debug, Default)]
pub(crate) struct UploadMetadata {
    pub(crate) title: String,
    pub(crate) description: String,
    pub(crate) category_id: String,
    /// Applied by the finalize `videos.update`. The insert itself is always
    /// `private`, whatever this says (spec "Decisions" 2).
    pub(crate) visibility: Visibility,
}

/// One thing the worker shows the UI while a transfer runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum UploadEvent {
    /// The resumable session exists. Ticket 06 persists this URI.
    Session(String),
    /// Bytes have left the process; emitted at most every 100 ms.
    Progress { sent: u64, total: u64 },
    /// The recorded session had expired (`404`), so a fresh one was created and
    /// the transfer began again at byte zero. Reported once, so the screen can
    /// say why the bar went back to zero.
    Restarted,
}

/// What a completed transfer yields: the id YouTube mints at `201 Created`,
/// which is what ticket 04's finalize calls need.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct UploadOutcome {
    pub(crate) video_id: String,
    pub(crate) session_uri: String,
}

/// `POST .../videos?uploadType=resumable` — session initiation. The query
/// carries `part` and `notifySubscribers` (a query parameter, never a body
/// field: spec "Traps") and the headers announce the payload that follows.
pub(crate) fn resumable_init_url() -> String {
    format!("{UPLOAD_BASE}/videos?uploadType=resumable&part=snippet,status&notifySubscribers=false")
}

/// The initiation request: metadata in the body, payload shape in the headers.
///
/// `status.privacyStatus` is always set explicitly: omitting it defaults to
/// `public`, which would publish a half-described video (spec "Decisions" 2).
pub(crate) fn init_upload_request(metadata: &UploadMetadata, total_bytes: u64) -> HttpRequest {
    let mut snippet = serde_json::json!({
        "title": metadata.title,
        "categoryId": metadata.category_id,
    });
    // Belt and braces: if ticket 04's finalize never runs, the description the
    // editor had already typed still lands with the video.
    if !metadata.description.trim().is_empty() {
        snippet["description"] = serde_json::Value::String(metadata.description.clone());
    }
    let body = serde_json::json!({
        "snippet": snippet,
        "status": { "privacyStatus": "private" },
    });
    HttpRequest::post_json(resumable_init_url(), &body)
        .with_header("X-Upload-Content-Length", &total_bytes.to_string())
        .with_header("X-Upload-Content-Type", VIDEO_MIME)
}

/// The session URI comes back in `Location`, not in the body.
pub(crate) fn session_uri(response: &HttpResponse) -> Result<String, YoutubeError> {
    match response.header("Location") {
        Some(uri) if !uri.trim().is_empty() => Ok(uri.trim().to_string()),
        _ => Err(YoutubeError::Api {
            status: response.status,
            message: "YouTube accepted the upload but returned no session URI \
                      (no Location header), so the transfer cannot start."
                .into(),
            reason: None,
        }),
    }
}

/// `201 Created` (or `200`) body: `{"kind": "youtube#video", "id": "…"}`.
pub(crate) fn uploaded_video_id(response: &HttpResponse) -> Result<String, YoutubeError> {
    let json: serde_json::Value = serde_json::from_slice(&response.body).map_err(|error| {
        YoutubeError::Network(format!("YouTube's upload reply was not JSON: {error}"))
    })?;
    match json.get("id").and_then(|value| value.as_str()) {
        Some(id) if !id.trim().is_empty() => Ok(id.trim().to_string()),
        _ => Err(YoutubeError::Network(
            "YouTube finished the upload without naming the video, so there is nothing to \
             finalize."
                .into(),
        )),
    }
}

/// Where a `308 Resume Incomplete` says to continue: `Range: bytes=0-N` means
/// byte `N` arrived and `N+1` is next. `None` for a fresh session (no `Range`
/// header). Ticket 06 persists the result; ticket 03 only reads it back.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn resume_offset(response: &HttpResponse) -> Option<u64> {
    let range = response.header("Range")?;
    let (_, span) = range.split_once('=')?;
    let (_, last) = span.split_once('-')?;
    last.trim().parse::<u64>().ok().map(|last| last + 1)
}

/// YouTube's ceiling for one upload: 256 GiB. Checked before the transfer so a
/// hopeless export says so in a second instead of after an hour.
pub(crate) const MAX_UPLOAD_BYTES: u64 = 256 * 1024 * 1024 * 1024;

/// The empty `PUT` that asks an existing session where it stands. The
/// `bytes */<total>` wildcard means "I am sending nothing, tell me what you
/// already have" ([resumable upload protocol](https://developers.google.com/youtube/data/guides/using_resumable_upload_protocol)).
pub(crate) fn probe_request(session_uri: &str, total: u64) -> HttpRequest {
    HttpRequest::without_body("PUT", session_uri)
        .with_header("Content-Length", "0")
        .with_header("Content-Range", &format!("bytes */{total}"))
}

/// What the probe said about a transfer this app recorded but never finished.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ProbeOutcome {
    /// The session is alive; `offset` is the next byte to send (`0` when the
    /// server sent no `Range`, meaning it kept nothing).
    Resume { offset: u64 },
    /// `404`: the session is gone, so the transfer has to start over.
    Expired,
    /// `2xx`: every byte arrived before the app quit; the video already exists.
    Complete { video_id: String },
}

/// Read the probe's answer: `308` resumes, `404` restarts, `2xx` means done.
pub(crate) fn probe_outcome(response: &HttpResponse) -> Result<ProbeOutcome, YoutubeError> {
    match response.status {
        308 => Ok(ProbeOutcome::Resume {
            offset: resume_offset(response).unwrap_or(0),
        }),
        404 => Ok(ProbeOutcome::Expired),
        status if (200..300).contains(&status) => Ok(ProbeOutcome::Complete {
            video_id: uploaded_video_id(response)?,
        }),
        _ => Err(api_error(response)),
    }
}

/// Read one of the small JSON caches under Application Support. A missing,
/// unreadable or malformed file is simply no cache: the caller fetches again.
pub(crate) fn read_json_cache(path: Option<&Path>) -> Option<serde_json::Value> {
    let text = std::fs::read_to_string(path?).ok()?;
    serde_json::from_str(&text).ok()
}

/// Write one of the small JSON caches. A failure costs one extra call (or one
/// forgotten preselection) next launch, so it never fails the caller. `None`
/// means there is no cache directory to write to.
pub(crate) fn write_json_cache(path: Option<&Path>, value: &serde_json::Value) {
    let Some(path) = path else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(path, value.to_string());
}

/// The cached `Sports` id, if one was resolved on an earlier run.
pub(crate) fn read_cached_category(path: Option<&Path>) -> Option<String> {
    let json = read_json_cache(path)?;
    let id = json.get("categoryId")?.as_str()?.trim();
    (!id.is_empty()).then(|| id.to_string())
}

/// Remember the resolved id. A failure here costs one extra call next launch,
/// so it never fails the upload.
pub(crate) fn write_cached_category(path: Option<&Path>, category_id: &str) {
    write_json_cache(
        path,
        &serde_json::json!({ "categoryId": category_id, "regionCode": CATEGORY_REGION }),
    );
}

/// `videoCategories.list?part=snippet&regionCode=ES` — one unit, once, cached.
pub(crate) fn video_categories_url(region: &str) -> String {
    format!("{API_BASE}/videoCategories?part=snippet&regionCode={region}")
}

/// The id whose snippet title is `Sports` (English) or `Deportes` (Spanish).
pub(crate) fn parse_category_id(json: &serde_json::Value) -> Option<String> {
    let items = json.get("items")?.as_array()?;
    items.iter().find_map(|item| {
        let title = item.pointer("/snippet/title")?.as_str()?.trim();
        let sports = title.eq_ignore_ascii_case("sports") || title.eq_ignore_ascii_case("deportes");
        if !sports {
            return None;
        }
        let id = item.get("id")?.as_str()?.trim();
        (!id.is_empty()).then(|| id.to_string())
    })
}

/// The category id to upload with: the cache, then one `videoCategories.list`,
/// then [`DEFAULT_CATEGORY_ID`]. Never an error, because a category is not worth
/// losing a transfer over.
pub(crate) fn resolve_category_id<H: HttpTransport, S: TokenStore>(
    session: &mut AuthSession<H, S>,
    cache_path: Option<&Path>,
) -> String {
    if let Some(cached) = read_cached_category(cache_path) {
        return cached;
    }
    match session.get_json(&video_categories_url(CATEGORY_REGION)) {
        Ok(json) => match parse_category_id(&json) {
            Some(id) => {
                write_cached_category(cache_path, &id);
                id
            }
            None => DEFAULT_CATEGORY_ID.to_string(),
        },
        Err(_) => DEFAULT_CATEGORY_ID.to_string(),
    }
}

/// Initiate a resumable session, stream the file to it and return the id
/// YouTube minted. Runs on a worker thread: it blocks for the length of the
/// transfer, reports progress through `report` and stops at the next chunk
/// when `cancel` is set.
pub(crate) fn upload_video<H: HttpTransport, S: TokenStore>(
    session: &mut AuthSession<H, S>,
    path: &Path,
    metadata: &UploadMetadata,
    cancel: &CancelFlag,
    report: &mut dyn FnMut(UploadEvent),
) -> Result<UploadOutcome, YoutubeError> {
    if is_cancelled(cancel) {
        return Err(YoutubeError::Cancelled);
    }
    let total = file_total(path)?;

    let initiation = session.send_authorized(init_upload_request(metadata, total))?;
    if !initiation.is_success() {
        return Err(api_error(&initiation));
    }
    let session_uri = session_uri(&initiation)?;
    report(UploadEvent::Session(session_uri.clone()));

    let response = send_from(session, &session_uri, path, 0, total, cancel, report)?;
    finish_transfer(response, session_uri)
}

/// Continue a session a previous run recorded. The probe is an empty `PUT`:
/// `308` says where to resume, `404` means the session expired (a fresh one is
/// created and the file is sent from zero, with an event saying so), and `2xx`
/// means the bytes all arrived before the app quit — the video id is then
/// already in the reply, so the screen can go straight to finalizing.
pub(crate) fn resume_upload<H: HttpTransport, S: TokenStore>(
    session: &mut AuthSession<H, S>,
    path: &Path,
    metadata: &UploadMetadata,
    session_uri: &str,
    total: u64,
    cancel: &CancelFlag,
    report: &mut dyn FnMut(UploadEvent),
) -> Result<UploadOutcome, YoutubeError> {
    if is_cancelled(cancel) {
        return Err(YoutubeError::Cancelled);
    }
    let total = total.max(file_total(path)?);
    let probe = session.send_authorized(probe_request(session_uri, total))?;
    match probe_outcome(&probe)? {
        ProbeOutcome::Complete { video_id } => {
            report(UploadEvent::Progress { sent: total, total });
            Ok(UploadOutcome {
                video_id,
                session_uri: session_uri.to_string(),
            })
        }
        ProbeOutcome::Expired => {
            // The protocol forgot this session, so nothing of the transfer can
            // be kept: a new session starts at byte zero.
            report(UploadEvent::Restarted);
            upload_video(session, path, metadata, cancel, report)
        }
        ProbeOutcome::Resume { offset } => {
            if offset >= total {
                return Err(YoutubeError::Network(
                    "YouTube reported the whole file received but never finished the \
                     upload, so there is no video id to finalize. Start the upload \
                     again."
                        .into(),
                ));
            }
            report(UploadEvent::Session(session_uri.to_string()));
            let response = send_from(session, session_uri, path, offset, total, cancel, report)?;
            finish_transfer(response, session_uri.to_string())
        }
    }
}

/// Total size of the file about to travel; the empty file is refused here
/// because a zero-byte PUT is not an upload.
fn file_total(path: &Path) -> Result<u64, YoutubeError> {
    let total = std::fs::metadata(path)
        .map_err(|error| {
            YoutubeError::Network(format!(
                "Could not read {} for the upload: {error}",
                path.display()
            ))
        })?
        .len();
    if total == 0 {
        return Err(YoutubeError::Network(format!(
            "{} is empty, so there is nothing to upload.",
            path.display()
        )));
    }
    Ok(total)
}

/// The one place a `PUT` to a session is built, so a fresh transfer and a
/// resumed one cannot disagree about `Content-Range`.
fn send_from<H: HttpTransport, S: TokenStore>(
    session: &mut AuthSession<H, S>,
    session_uri: &str,
    path: &Path,
    offset: u64,
    total: u64,
    cancel: &CancelFlag,
    report: &mut dyn FnMut(UploadEvent),
) -> Result<HttpResponse, YoutubeError> {
    if is_cancelled(cancel) {
        return Err(YoutubeError::Cancelled);
    }
    let body = FileBody {
        path: path.to_path_buf(),
        offset,
        len: total.saturating_sub(offset),
        cancel: Some(cancel.clone()),
    };
    let put = HttpRequest::without_body("PUT", session_uri)
        .with_header("Content-Length", &body.len.to_string())
        .with_header("Content-Type", VIDEO_MIME)
        .with_header(
            "Content-Range",
            &format!("bytes {}-{}/{total}", body.offset, body.total() - 1),
        );
    let mut on_bytes = |sent: u64| {
        report(UploadEvent::Progress {
            sent: offset + sent,
            total,
        })
    };
    session.send_authorized_file(put, &body, &mut on_bytes)
}

/// Turn the last `PUT` of a transfer into the id YouTube minted.
fn finish_transfer(
    response: HttpResponse,
    session_uri: String,
) -> Result<UploadOutcome, YoutubeError> {
    if !response.is_success() {
        return Err(api_error(&response));
    }
    Ok(UploadOutcome {
        video_id: uploaded_video_id(&response)?,
        session_uri,
    })
}

// ---------------------------------------------------------------------------
// Finalize: metadata, thumbnail, playlist seam (ticket 04)
// ---------------------------------------------------------------------------

/// YouTube's ceiling for a custom thumbnail (the ticket's 50 MiB). Checked
/// before reading the file so an impossible upload never starts.
pub(crate) const MAX_THUMBNAIL_BYTES: u64 = 50 * 1024 * 1024;

/// The Cover tab only ever renders JPEG, and so does this upload.
pub(crate) const THUMBNAIL_MIME: &str = "image/jpeg";

/// The calls that turn a finished transfer into a correct video, in the only
/// order that works: the metadata the editor finished typing, then the
/// thumbnail that describes it, then the playlist ticket 05 adds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FinalizeStep {
    /// `videos.update?part=snippet,status`.
    Metadata,
    /// `thumbnails.set` with the cover JPEG.
    Thumbnail,
    /// Ticket 05's `playlistItems.insert`; see [`apply_playlist_step`].
    Playlist,
}

impl FinalizeStep {
    /// The per-step line the upload screen shows.
    pub(crate) fn label(self) -> &'static str {
        match self {
            FinalizeStep::Metadata => "Title, description and visibility",
            FinalizeStep::Thumbnail => "Thumbnail",
            FinalizeStep::Playlist => "Playlist",
        }
    }

    /// Stable name in `upload.json`, so a restart in the middle of finalize
    /// knows which steps YouTube already accepted.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            FinalizeStep::Metadata => "metadata",
            FinalizeStep::Thumbnail => "thumbnail",
            FinalizeStep::Playlist => "playlist",
        }
    }

    /// Read a persisted name back. An unknown name is skipped rather than
    /// guessed at, so a record from a future version re-runs the step it does
    /// not understand — a cheap call, never a lost video.
    pub(crate) fn from_str(text: &str) -> Option<Self> {
        FINALIZE_ORDER
            .into_iter()
            .find(|step| step.as_str() == text.trim())
    }
}

/// The order the steps run in. A retry resumes at the first unapplied one.
pub(crate) const FINALIZE_ORDER: [FinalizeStep; 3] = [
    FinalizeStep::Metadata,
    FinalizeStep::Thumbnail,
    FinalizeStep::Playlist,
];

/// One thing the worker tells the UI while the details are applied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum FinalizeEvent {
    /// The step is on the wire.
    Started(FinalizeStep),
    /// YouTube accepted it; a retry must never send it again.
    Applied(FinalizeStep),
    /// The step failed; the video stays, the step is what the retry offers.
    Failed { step: FinalizeStep, message: String },
    /// Nothing to do for this step (no cover, no playlist chosen).
    Skipped(FinalizeStep),
}

/// `PUT videos?part=snippet,status` — the video id travels in the body, so the
/// URL is the same for every video. `notifySubscribers=false` is a query
/// parameter, never a body field (spec "Traps").
pub(crate) fn videos_update_url() -> String {
    format!("{API_BASE}/videos?part=snippet,status&notifySubscribers=false")
}

/// The finalize body: the **complete** `snippet` and `status` objects.
///
/// `videos.update` clears every property it is not sent and resets
/// `embeddable`/`publicStatsViewable` to `false`, so a diff here would ship
/// non-embeddable videos (spec "Traps"). Every field the app wants to end up
/// with is therefore always present.
pub(crate) fn videos_update_request(video_id: &str, metadata: &UploadMetadata) -> HttpRequest {
    let body = serde_json::json!({
        "id": video_id,
        "snippet": {
            "id": video_id,
            "title": metadata.title,
            "description": metadata.description,
            "categoryId": metadata.category_id,
        },
        "status": {
            "privacyStatus": metadata.visibility.privacy_status(),
            "embeddable": true,
            "publicStatsViewable": true,
            "license": "youtube",
            "selfDeclaredMadeForKids": false,
        },
    });
    HttpRequest::put_json(videos_update_url(), &body)
}

/// `POST thumbnails/set?uploadType=media` — one media upload of the JPEG.
pub(crate) fn thumbnails_set_url(video_id: &str) -> String {
    format!(
        "{UPLOAD_BASE}/thumbnails/set?videoId={}&uploadType=media",
        urlencode(video_id)
    )
}

/// The thumbnail request: the JPEG bytes are the body, `Content-Type` says so.
pub(crate) fn thumbnails_set_request(video_id: &str, jpeg: Vec<u8>) -> HttpRequest {
    HttpRequest::post_bytes(thumbnails_set_url(video_id), THUMBNAIL_MIME, jpeg)
}

/// The public page a viewer gets.
pub(crate) fn watch_url(video_id: &str) -> String {
    format!("https://youtu.be/{video_id}")
}

/// The Studio page where the editor finishes publishing.
pub(crate) fn studio_url(video_id: &str) -> String {
    format!("https://studio.youtube.com/video/{video_id}/edit")
}

/// Refuse up front what `thumbnails.set` cannot accept, so the editor reads a
/// sentence instead of a `4xx`.
fn check_thumbnail_size(bytes: u64) -> Result<(), YoutubeError> {
    if bytes == 0 {
        return Err(YoutubeError::Network(
            "The cover JPEG is empty, so YouTube would reject it as a thumbnail.".into(),
        ));
    }
    if bytes > MAX_THUMBNAIL_BYTES {
        return Err(YoutubeError::Network(format!(
            "The cover JPEG is {:.1} MiB but YouTube refuses thumbnails above {} MiB.",
            bytes as f64 / (1024.0 * 1024.0),
            MAX_THUMBNAIL_BYTES / (1024 * 1024),
        )));
    }
    Ok(())
}

/// The bytes of the cover JPEG, or the reason it cannot be the thumbnail.
pub(crate) fn thumbnail_bytes(path: &Path) -> Result<Vec<u8>, YoutubeError> {
    let len = std::fs::metadata(path)
        .map_err(|error| {
            YoutubeError::Network(format!(
                "Could not read the cover at {} for the thumbnail: {error}",
                path.display()
            ))
        })?
        .len();
    check_thumbnail_size(len)?;
    std::fs::read(path).map_err(|error| {
        YoutubeError::Network(format!(
            "Could not read the cover at {} for the thumbnail: {error}",
            path.display()
        ))
    })
}

/// Which steps to attempt and which YouTube already accepted, so a retry never
/// re-sends a step that worked.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct FinalizePlan {
    /// Applied by an earlier attempt; skipped here.
    pub(crate) applied: Vec<FinalizeStep>,
    /// Filled by ticket 05's playlist picker; `None` skips the step.
    pub(crate) playlist_id: Option<String>,
}

/// The step that stopped a finalize attempt, and the plain-language reason.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FinalizeFailure {
    pub(crate) step: FinalizeStep,
    pub(crate) message: String,
}

/// What one finalize attempt achieved. `failed` names the step the screen
/// offers to retry; the uploaded video is kept either way.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct FinalizeOutcome {
    pub(crate) applied: Vec<FinalizeStep>,
    pub(crate) failed: Option<FinalizeFailure>,
}

/// Apply the final metadata, then the thumbnail, then hand off to ticket 05.
///
/// Runs on a worker thread: it blocks for three small calls. A failure stops
/// the sequence at that step and is reported, never rethrown as fatal — the
/// bytes are already up, so the worst case is a retry of one cheap call.
pub(crate) fn finalize_video<H: HttpTransport, S: TokenStore>(
    session: &mut AuthSession<H, S>,
    video_id: &str,
    metadata: &UploadMetadata,
    thumbnail_path: Option<&Path>,
    plan: &FinalizePlan,
    report: &mut dyn FnMut(FinalizeEvent),
) -> FinalizeOutcome {
    let mut outcome = FinalizeOutcome::default();
    for step in FINALIZE_ORDER {
        if plan.applied.contains(&step) {
            continue;
        }
        let runnable = match step {
            FinalizeStep::Metadata => true,
            FinalizeStep::Thumbnail => thumbnail_path.is_some(),
            FinalizeStep::Playlist => plan.playlist_id.is_some(),
        };
        if !runnable {
            report(FinalizeEvent::Skipped(step));
            continue;
        }
        report(FinalizeEvent::Started(step));
        let result = match step {
            FinalizeStep::Metadata => apply_step(
                session,
                || Ok(videos_update_request(video_id, metadata)),
                api_error,
            ),
            FinalizeStep::Thumbnail => match thumbnail_path {
                Some(path) => apply_step(
                    session,
                    || Ok(thumbnails_set_request(video_id, thumbnail_bytes(path)?)),
                    api_error,
                ),
                // `runnable` above guarantees a cover for this step.
                None => Ok(()),
            },
            FinalizeStep::Playlist => match plan.playlist_id.as_deref() {
                Some(playlist_id) => apply_step(
                    session,
                    || Ok(playlist_items_insert_request(video_id, playlist_id)),
                    playlist_step_error,
                ),
                // `runnable` above guarantees a chosen playlist for this step.
                None => Ok(()),
            },
        };
        match result {
            Ok(()) => {
                outcome.applied.push(step);
                report(FinalizeEvent::Applied(step));
            }
            Err(error) => {
                let message = error.message();
                report(FinalizeEvent::Failed {
                    step,
                    message: message.clone(),
                });
                outcome.failed = Some(FinalizeFailure { step, message });
                return outcome;
            }
        }
    }
    outcome
}

/// One finalize step, in the shape all three share: build the request, send it
/// authorized, and turn a non-2xx into the error the step reports. `refusal` is
/// how that step words a rejection — the playlist step has its own sentence for
/// a stale playlist, the other two keep Google's message.
fn apply_step<H: HttpTransport, S: TokenStore>(
    session: &mut AuthSession<H, S>,
    build: impl FnOnce() -> Result<HttpRequest, YoutubeError>,
    refusal: fn(&HttpResponse) -> YoutubeError,
) -> Result<(), YoutubeError> {
    let response = session.send_authorized(build()?)?;
    if response.is_success() {
        return Ok(());
    }
    Err(refusal(&response))
}

// ---------------------------------------------------------------------------
// Playlists (ticket 05)
// ---------------------------------------------------------------------------

/// One playlist as the picker shows it: the title the editor reads, and the id
/// `playlistItems.insert` needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Playlist {
    pub(crate) id: String,
    pub(crate) title: String,
}

/// Where the picker's playlists are cached between runs, next to the OAuth
/// client and the category cache.
pub(crate) const PLAYLIST_CACHE_FILE: &str = "youtube-playlists.json";

/// `~/Library/Application Support/Video Cropper/youtube-playlists.json`, or
/// `None` when there is no home folder to cache under.
pub(crate) fn playlist_cache_path() -> Option<PathBuf> {
    support_dir().map(|dir| dir.join(PLAYLIST_CACHE_FILE))
}

/// `playlists.list?part=snippet&mine=true&maxResults=50` — one unit per page.
/// `pageToken` is only added when Google handed one back.
pub(crate) fn playlists_list_url(page_token: Option<&str>) -> String {
    let mut url = format!("{API_BASE}/playlists?part=snippet&mine=true&maxResults=50");
    if let Some(token) = page_token.map(str::trim).filter(|token| !token.is_empty()) {
        url.push_str(&format!("&pageToken={}", urlencode(token)));
    }
    url
}

/// One playlist out of an item of `playlists.list`; an entry without an id or a
/// title is not something the picker can show, so it is dropped.
fn parse_playlist(item: &serde_json::Value) -> Option<Playlist> {
    let id = item.get("id")?.as_str()?.trim();
    let title = item.pointer("/snippet/title")?.as_str()?.trim();
    if id.is_empty() || title.is_empty() {
        return None;
    }
    Some(Playlist {
        id: id.to_string(),
        title: title.to_string(),
    })
}

/// What one page of `playlists.list` holds: the playlists themselves and the
/// `nextPageToken` for the page after it, when there is one.
pub(crate) fn parse_playlists_page(json: &serde_json::Value) -> (Vec<Playlist>, Option<String>) {
    let playlists = json
        .get("items")
        .and_then(|items| items.as_array())
        .map(|items| items.iter().filter_map(parse_playlist).collect())
        .unwrap_or_default();
    let next = json
        .get("nextPageToken")
        .and_then(|token| token.as_str())
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .map(str::to_string);
    (playlists, next)
}

/// How many pages [`fetch_playlists`] follows before giving up. 50 titles per
/// page, so this is 1000 playlists — past any football channel, and a bound on
/// a `nextPageToken` that never stops coming.
const MAX_PLAYLIST_PAGES: usize = 20;

/// Every playlist the channel owns, page by page, one unit per page.
pub(crate) fn fetch_playlists<H: HttpTransport, S: TokenStore>(
    session: &mut AuthSession<H, S>,
) -> Result<Vec<Playlist>, YoutubeError> {
    let mut playlists = Vec::new();
    let mut page_token: Option<String> = None;
    for _ in 0..MAX_PLAYLIST_PAGES {
        let json = session.get_json(&playlists_list_url(page_token.as_deref()))?;
        let (page, next) = parse_playlists_page(&json);
        playlists.extend(page);
        match next {
            Some(token) => page_token = Some(token),
            None => return Ok(playlists),
        }
    }
    Ok(playlists)
}

/// The cached playlists, or `None` when the file is missing, unreadable or not
/// the shape [`write_cached_playlists`] wrote. A bad cache costs one Refresh,
/// and nothing else.
pub(crate) fn read_cached_playlists(path: Option<&Path>) -> Option<Vec<Playlist>> {
    let json = read_json_cache(path)?;
    let items = json.get("playlists")?.as_array()?;
    Some(items.iter().filter_map(parse_playlist).collect())
}

/// Remember the list so the picker opens without a call. A failure here costs
/// one extra call next launch, so it never fails the screen.
pub(crate) fn write_cached_playlists(path: Option<&Path>, playlists: &[Playlist]) {
    let items = playlists
        .iter()
        .map(|playlist| {
            serde_json::json!({
                "id": playlist.id,
                "snippet": { "title": playlist.title },
            })
        })
        .collect::<Vec<_>>();
    write_json_cache(path, &serde_json::json!({ "playlists": items }));
}

/// What one load of the picker produced: the titles to show, and — when the
/// network failed and the cache answered instead — the sentence to show above
/// them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PlaylistLoad {
    pub(crate) playlists: Vec<Playlist>,
    pub(crate) error: Option<String>,
}

/// The playlists the picker shows after an explicit **Refresh**: every page of
/// `playlists.list`, written back to the cache. When the call fails the cached
/// titles are still shown, with the reason, so a Refresh never empties the
/// picker. Opening the screen does not come through here (ticket 01: opening
/// touches no network); it reads [`read_cached_playlists`] instead.
pub(crate) fn refresh_playlists<H: HttpTransport, S: TokenStore>(
    session: &mut AuthSession<H, S>,
    cache_path: Option<&Path>,
) -> PlaylistLoad {
    let cached = read_cached_playlists(cache_path);
    match fetch_playlists(session) {
        Ok(playlists) => {
            write_cached_playlists(cache_path, &playlists);
            PlaylistLoad {
                playlists,
                error: None,
            }
        }
        Err(error) => PlaylistLoad {
            playlists: cached.unwrap_or_default(),
            error: Some(error.message()),
        },
    }
}

/// `POST playlistItems?part=snippet` — one unit, the only call that files the
/// video into a playlist. The privacy of the video is not touched here.
pub(crate) fn playlist_items_insert_url() -> String {
    format!("{API_BASE}/playlistItems?part=snippet")
}

/// The insert body: `snippet.playlistId` names the playlist, and the
/// `resourceId` names the video. No `status` object, so filing a video can never
/// publish it (spec "Traps": the video is `unlisted` by then).
pub(crate) fn playlist_items_insert_request(video_id: &str, playlist_id: &str) -> HttpRequest {
    let body = serde_json::json!({
        "snippet": {
            "playlistId": playlist_id,
            "resourceId": {
                "kind": "youtube#video",
                "videoId": video_id,
            },
        },
    });
    HttpRequest::post_json(playlist_items_insert_url(), &body)
}

/// A stale choice — the playlist was deleted, is not this channel's, or is not
/// a playlist anything can be filed into — is worth its own sentence: the video
/// is uploaded and visible, and what needs fixing is the picker.
pub(crate) fn playlist_step_error(response: &HttpResponse) -> YoutubeError {
    let error = api_error(response);
    let stale = matches!(
        &error,
        YoutubeError::Api {
            reason: Some(reason),
            ..
        } if matches!(
            reason.as_str(),
            "playlistNotFound" | "playlistItemsNotAccessible" | "playlistOperationUnsupported"
        )
    );
    if !stale {
        return error;
    }
    YoutubeError::PlaylistStep(
        "That playlist is no longer on this channel, so the video was not filed into it. \
         The upload itself worked — press Refresh in the playlist picker, choose another \
         playlist and use Retry finalize."
            .into(),
    )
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
    // Consent only buys a refresh token, so only ask for it when there is none.
    let needs_refresh_token = !session.has_stored_token()?;
    let url = consent_url(
        &credentials.client_id,
        &redirect_uri,
        &pkce,
        &state,
        needs_refresh_token,
    );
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
        /// The file bodies the uploader streamed, in order.
        files: Mutex<Vec<FileBody>>,
        replies: Mutex<VecDeque<HttpResponse>>,
    }

    impl FakeHttp {
        fn new(replies: Vec<HttpResponse>) -> Self {
            Self {
                sent: Mutex::new(Vec::new()),
                files: Mutex::new(Vec::new()),
                replies: Mutex::new(replies.into()),
            }
        }

        fn sent(&self) -> Vec<HttpRequest> {
            self.sent.lock().unwrap().clone()
        }

        fn files(&self) -> Vec<FileBody> {
            self.files.lock().unwrap().clone()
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

        /// No sockets in tests: the file body is recorded and the transfer is
        /// pretended to be instantaneous.
        fn send_file(
            &self,
            request: &HttpRequest,
            body: &FileBody,
            progress: &mut dyn FnMut(u64),
        ) -> Result<HttpResponse, YoutubeError> {
            self.sent.lock().unwrap().push(request.clone());
            self.files.lock().unwrap().push(body.clone());
            progress(0);
            progress(body.len);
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
        // No refresh token stored yet: this is the sign-in that has to ask for one.
        let url = consent_url(
            "client-id.apps.googleusercontent.com",
            "http://127.0.0.1:51234/oauth2callback",
            &pkce,
            "state-1",
            true,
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
            false,
        );
        assert_eq!(
            param(&HttpRequest::get(url), "scope").as_deref(),
            Some(SCOPE)
        );
    }

    #[test]
    fn a_second_sign_in_does_not_force_the_consent_screen_again() {
        // A stored refresh token means consent buys nothing, so it is not asked
        // for: the editor should not have to click through Google's consent
        // screen to re-authorise a client they already granted.
        let url = consent_url(
            "id",
            "http://127.0.0.1:1/oauth2callback",
            &Pkce::generate(),
            "s",
            false,
        );
        let request = HttpRequest::get(url);
        assert_eq!(param(&request, "prompt"), None);
        // Offline access is still requested: it is what keeps the session alive.
        assert_eq!(param(&request, "access_type").as_deref(), Some("offline"));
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
        // Ticket 06 added `status` to the same one-unit call: it carries
        // `longUploadStatus`, which decides whether the channel may upload.
        assert_eq!(param(call, "part").as_deref(), Some("snippet,status"));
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
        assert_eq!(error.message(), "YouTube refused the call: backend error");
    }

    // ---- resumable upload (ticket 03) -------------------------------------

    use std::path::PathBuf;

    fn token_reply() -> HttpResponse {
        response(200, r#"{"access_token":"ya29.access","expires_in":3600}"#)
    }

    fn created_reply(body: &str) -> HttpResponse {
        HttpResponse {
            status: 201,
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: body.as_bytes().to_vec(),
        }
    }

    fn session_reply(uri: &str) -> HttpResponse {
        HttpResponse {
            status: 200,
            headers: vec![("Location".into(), uri.to_string())],
            body: Vec::new(),
        }
    }

    fn metadata() -> UploadMetadata {
        UploadMetadata {
            title: "Palencia 2-1 León · J5 · Masculina".into(),
            description: String::new(),
            category_id: DEFAULT_CATEGORY_ID.into(),
            visibility: Visibility::Unlisted,
        }
    }

    /// A file on disk to stream, cleaned up first so a rerun starts fresh.
    fn video_file(name: &str, bytes: usize) -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("vc-upload-{}-{name}.mp4", std::process::id()));
        std::fs::write(&path, vec![0x41u8; bytes]).unwrap();
        path
    }

    fn categories_cache(name: &str) -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("vc-category-{}-{name}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        path
    }

    #[test]
    fn the_initiation_request_asks_for_a_private_resumable_upload() {
        let request = init_upload_request(&metadata(), 4_294_967_296);

        assert_eq!(request.method, "POST");
        assert_eq!(
            request.url,
            "https://www.googleapis.com/upload/youtube/v3/videos\
             ?uploadType=resumable&part=snippet,status&notifySubscribers=false"
        );
        assert_eq!(param(&request, "uploadType").as_deref(), Some("resumable"));
        assert_eq!(param(&request, "part").as_deref(), Some("snippet,status"));
        assert_eq!(
            param(&request, "notifySubscribers").as_deref(),
            Some("false")
        );
        assert_eq!(
            request.header("X-Upload-Content-Length"),
            Some("4294967296")
        );
        assert_eq!(request.header("X-Upload-Content-Type"), Some("video/mp4"));

        let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(
            body["snippet"]["title"],
            "Palencia 2-1 León · J5 · Masculina"
        );
        assert_eq!(body["snippet"]["categoryId"], DEFAULT_CATEGORY_ID);
        // Never omitted: the default is `public`.
        assert_eq!(body["status"]["privacyStatus"], "private");
        assert!(body["snippet"]["description"].is_null());
    }

    #[test]
    fn a_typed_description_travels_with_the_insert_body() {
        let request = init_upload_request(
            &UploadMetadata {
                description: "Jornada 5 · Masculina · 12/04/2026".into(),
                ..metadata()
            },
            10,
        );
        let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(
            body["snippet"]["description"],
            "Jornada 5 · Masculina · 12/04/2026"
        );
    }

    #[test]
    fn the_session_uri_comes_from_the_location_header() {
        let accepted = HttpResponse {
            status: 200,
            headers: vec![("location".into(), "https://upload.example/abc".into())],
            body: Vec::new(),
        };
        assert_eq!(
            session_uri(&accepted).unwrap(),
            "https://upload.example/abc"
        );

        let error = session_uri(&response(200, "{}")).unwrap_err();
        assert!(error.message().contains("Location"), "{error}");
    }

    #[test]
    fn a_308_range_header_names_the_next_byte_to_send() {
        let partial = HttpResponse {
            status: 308,
            headers: vec![("Range".into(), "bytes=0-1234".into())],
            body: Vec::new(),
        };
        assert_eq!(resume_offset(&partial), Some(1235));
        assert_eq!(resume_offset(&response(308, "")), None);
    }

    #[test]
    fn a_201_reply_yields_the_video_id() {
        let created = created_reply(r#"{"kind":"youtube#video","id":"dQw4w9WgXcQ"}"#);
        assert_eq!(uploaded_video_id(&created).unwrap(), "dQw4w9WgXcQ");
        assert!(uploaded_video_id(&created_reply("{}")).is_err());
    }

    #[test]
    fn a_transfer_introduces_itself_then_streams_the_file_to_the_session_uri() {
        let path = video_file("stream", 4096);
        let http = FakeHttp::new(vec![
            token_reply(),
            session_reply("https://upload.example/session/abc"),
            created_reply(r#"{"id":"vid-1"}"#),
        ]);
        let mut session = session(http, FakeStore::with("1//refresh"));
        let cancel = cancel_flag();
        let mut events = Vec::new();

        let outcome = upload_video(&mut session, &path, &metadata(), &cancel, &mut |event| {
            events.push(event)
        })
        .unwrap();

        assert_eq!(outcome.video_id, "vid-1");
        assert_eq!(outcome.session_uri, "https://upload.example/session/abc");
        assert_eq!(
            events,
            vec![
                UploadEvent::Session("https://upload.example/session/abc".into()),
                UploadEvent::Progress {
                    sent: 0,
                    total: 4096
                },
                UploadEvent::Progress {
                    sent: 4096,
                    total: 4096
                },
            ]
        );

        let sent = session.http.sent();
        let initiation = &sent[1];
        assert_eq!(initiation.method, "POST");
        assert_eq!(
            initiation.header("Authorization"),
            Some("Bearer ya29.access")
        );

        let put = &sent[2];
        assert_eq!(put.method, "PUT");
        assert_eq!(put.url, "https://upload.example/session/abc");
        assert_eq!(put.header("Content-Length"), Some("4096"));
        assert_eq!(put.header("Content-Range"), Some("bytes 0-4095/4096"));
        assert_eq!(put.header("Authorization"), Some("Bearer ya29.access"));

        let files = session.http.files();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, path);
        assert_eq!(files[0].offset, 0);
        assert_eq!(files[0].len, 4096);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_4xx_on_initiation_keeps_googles_message() {
        let path = video_file("refused", 16);
        let http = FakeHttp::new(vec![
            token_reply(),
            response(
                403,
                r#"{"error":{"code":403,"message":"The request cannot be completed because you have exceeded your quota.","errors":[{"reason":"quotaExceeded","message":"quota"}]}}"#,
            ),
        ]);
        let mut session = session(http, FakeStore::with("1//refresh"));
        let cancel = cancel_flag();

        let error =
            upload_video(&mut session, &path, &metadata(), &cancel, &mut |_| {}).unwrap_err();

        let message = error.message();
        assert!(message.contains("exceeded your quota"), "{message}");
        assert!(message.contains("quotaExceeded"), "{message}");
        // The status code is not something an editor can act on.
        assert!(!message.contains("403"), "{message}");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_cancelled_transfer_sends_nothing() {
        let path = video_file("cancelled", 16);
        let mut session = session(FakeHttp::new(Vec::new()), FakeStore::with("1//refresh"));
        let cancel = cancel_flag();
        super::cancel(&cancel);

        let error =
            upload_video(&mut session, &path, &metadata(), &cancel, &mut |_| {}).unwrap_err();

        assert_eq!(error, YoutubeError::Cancelled);
        assert!(session.http.sent().is_empty());
        // The local file is untouched: cancelling never deletes anything.
        assert!(path.exists());
        let _ = std::fs::remove_file(&path);
    }

    // ---- resume, expiry and the channel gate (ticket 06) -----------------

    fn partial_reply(last_byte: u64) -> HttpResponse {
        HttpResponse {
            status: 308,
            headers: vec![("Range".into(), format!("bytes=0-{last_byte}"))],
            body: Vec::new(),
        }
    }

    #[test]
    fn the_probe_is_an_empty_put_with_a_wildcard_content_range() {
        let request = probe_request("https://upload.example/session/abc", 4096);
        assert_eq!(request.method, "PUT");
        assert!(request.body.is_empty());
        assert_eq!(request.header("Content-Length"), Some("0"));
        assert_eq!(request.header("Content-Range"), Some("bytes */4096"));
    }

    #[test]
    fn a_probe_answers_resume_expired_or_complete() {
        assert_eq!(
            probe_outcome(&partial_reply(1023)).unwrap(),
            ProbeOutcome::Resume { offset: 1024 }
        );
        // No `Range` header: the server kept nothing, so resume from zero.
        assert_eq!(
            probe_outcome(&response(308, "")).unwrap(),
            ProbeOutcome::Resume { offset: 0 }
        );
        assert_eq!(
            probe_outcome(&response(404, "")).unwrap(),
            ProbeOutcome::Expired
        );
        // A `2xx` to the probe means the transfer already finished.
        assert_eq!(
            probe_outcome(&created_reply(r#"{"id":"vid-1"}"#)).unwrap(),
            ProbeOutcome::Complete {
                video_id: "vid-1".into()
            }
        );
        assert!(probe_outcome(&response(500, r#"{"error":{"message":"boom"}}"#)).is_err());
    }

    #[test]
    fn a_resume_sends_the_remainder_from_the_byte_the_probe_named() {
        let path = video_file("resume", 4096);
        let http = FakeHttp::new(vec![
            token_reply(),
            partial_reply(1023),
            created_reply(r#"{"id":"vid-1"}"#),
        ]);
        let mut session = session(http, FakeStore::with("1//refresh"));
        let cancel = cancel_flag();
        let mut events = Vec::new();

        let outcome = resume_upload(
            &mut session,
            &path,
            &metadata(),
            "https://upload.example/session/abc",
            4096,
            &cancel,
            &mut |event| events.push(event),
        )
        .unwrap();

        assert_eq!(outcome.video_id, "vid-1");
        assert_eq!(outcome.session_uri, "https://upload.example/session/abc");
        assert_eq!(
            events,
            vec![
                UploadEvent::Session("https://upload.example/session/abc".into()),
                UploadEvent::Progress {
                    sent: 1024,
                    total: 4096
                },
                UploadEvent::Progress {
                    sent: 4096,
                    total: 4096
                },
            ]
        );

        let sent = session.http.sent();
        assert_eq!(sent[1].method, "PUT");
        assert_eq!(sent[1].header("Content-Range"), Some("bytes */4096"));
        let put = &sent[2];
        assert_eq!(put.url, "https://upload.example/session/abc");
        assert_eq!(put.header("Content-Range"), Some("bytes 1024-4095/4096"));
        assert_eq!(put.header("Content-Length"), Some("3072"));

        let files = session.http.files();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].offset, 1024);
        assert_eq!(files[0].len, 3072);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn an_expired_session_starts_a_new_one_from_zero_and_says_so() {
        let path = video_file("expired", 4096);
        let http = FakeHttp::new(vec![
            token_reply(),
            response(404, ""),
            session_reply("https://upload.example/session/new"),
            created_reply(r#"{"id":"vid-2"}"#),
        ]);
        let mut session = session(http, FakeStore::with("1//refresh"));
        let cancel = cancel_flag();
        let mut events = Vec::new();

        let outcome = resume_upload(
            &mut session,
            &path,
            &metadata(),
            "https://upload.example/session/old",
            4096,
            &cancel,
            &mut |event| events.push(event),
        )
        .unwrap();

        assert_eq!(outcome.video_id, "vid-2");
        assert_eq!(outcome.session_uri, "https://upload.example/session/new");
        // The screen is told why the bar went back to zero.
        assert_eq!(events.first(), Some(&UploadEvent::Restarted));
        assert_eq!(
            events[1],
            UploadEvent::Session("https://upload.example/session/new".into())
        );

        let files = session.http.files();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].offset, 0);
        assert_eq!(files[0].len, 4096);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_probe_that_answers_2xx_needs_no_bytes_at_all() {
        let path = video_file("already-up", 4096);
        let http = FakeHttp::new(vec![token_reply(), created_reply(r#"{"id":"vid-9"}"#)]);
        let mut session = session(http, FakeStore::with("1//refresh"));
        let cancel = cancel_flag();
        let mut events = Vec::new();

        let outcome = resume_upload(
            &mut session,
            &path,
            &metadata(),
            "https://upload.example/session/abc",
            4096,
            &cancel,
            &mut |event| events.push(event),
        )
        .unwrap();

        assert_eq!(outcome.video_id, "vid-9");
        assert!(session.http.files().is_empty());
        assert_eq!(
            events,
            vec![UploadEvent::Progress {
                sent: 4096,
                total: 4096
            }]
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_channel_that_is_denied_long_uploads_blocks_the_transfer() {
        assert!(channel_can_upload(&serde_json::json!(
            {"items": [{"status": {"longUploadStatus": "allowed"}}]}
        )));
        // A channel that predates the flag is not a refusal.
        assert!(channel_can_upload(&serde_json::json!(
            {"items": [{"snippet": {"title": "Club"}}]}
        )));
        assert!(!channel_can_upload(&serde_json::json!(
            {"items": [{"status": {"longUploadStatus": "denied"}}]}
        )));

        let http = FakeHttp::new(vec![
            token_reply(),
            response(
                200,
                r#"{"items":[{"snippet":{"title":"Club"},"status":{"longUploadStatus":"denied"}}]}"#,
            ),
        ]);
        let mut session = session(http, FakeStore::with("1//refresh"));
        let error = session.check_channel_can_upload().unwrap_err();
        assert!(matches!(error, YoutubeError::Channel(_)));
        // No status code in the copy: this is a channel problem, not an HTTP one.
        assert!(!error.message().contains("403"), "{error}");
        assert!(error.message().contains("cannot take uploads"), "{error}");
    }

    #[test]
    fn an_allowed_channel_costs_one_call_and_lets_the_upload_start() {
        let http = FakeHttp::new(vec![
            token_reply(),
            response(
                200,
                r#"{"items":[{"snippet":{"title":"Club"},"status":{"longUploadStatus":"allowed"}}]}"#,
            ),
        ]);
        let mut session = session(http, FakeStore::with("1//refresh"));
        assert_eq!(session.check_channel_can_upload(), Ok(()));
        let sent = session.http.sent();
        assert_eq!(
            sent[1].url,
            "https://www.googleapis.com/youtube/v3/channels?part=snippet,status&mine=true"
        );
    }

    #[test]
    fn the_category_id_is_read_from_the_cache_without_a_call() {
        let cache = categories_cache("cached");
        write_cached_category(Some(&cache), "22");
        assert_eq!(read_cached_category(Some(&cache)).as_deref(), Some("22"));

        let mut session = session(FakeHttp::new(Vec::new()), FakeStore::with("1//refresh"));
        assert_eq!(resolve_category_id(&mut session, Some(&cache)), "22");
        assert!(session.http.sent().is_empty());
        let _ = std::fs::remove_file(&cache);
    }

    #[test]
    fn a_missing_cache_resolves_sports_once_and_remembers_it() {
        let cache = categories_cache("fresh");
        let http = FakeHttp::new(vec![
            token_reply(),
            response(
                200,
                r#"{"items":[{"id":"10","snippet":{"title":"Music"}},{"id":"17","snippet":{"title":"Sports"}}]}"#,
            ),
        ]);
        let mut session = session(http, FakeStore::with("1//refresh"));

        assert_eq!(resolve_category_id(&mut session, Some(&cache)), "17");
        assert_eq!(read_cached_category(Some(&cache)).as_deref(), Some("17"));
        let call = &session.http.sent()[1];
        assert_eq!(call.method, "GET");
        assert_eq!(
            call.url,
            "https://www.googleapis.com/youtube/v3/videoCategories?part=snippet&regionCode=ES"
        );

        // Second run: cached, so no network at all.
        assert_eq!(resolve_category_id(&mut session, Some(&cache)), "17");
        assert_eq!(session.http.sent().len(), 2);
        let _ = std::fs::remove_file(&cache);
    }

    #[test]
    fn a_failing_category_call_falls_back_to_the_documented_default() {
        let cache = categories_cache("broken");
        let http = FakeHttp::new(vec![
            token_reply(),
            response(403, r#"{"error":{"message":"quota"}}"#),
        ]);
        let mut session = session(http, FakeStore::with("1//refresh"));

        assert_eq!(
            resolve_category_id(&mut session, Some(&cache)),
            DEFAULT_CATEGORY_ID
        );
        assert_eq!(DEFAULT_CATEGORY_ID, "17");
        // Nothing half-baked is cached, so the next launch asks again.
        assert!(!cache.exists());
    }

    #[test]
    fn the_sports_category_is_recognised_in_english_and_spanish() {
        let items = serde_json::json!({
            "items": [
                {"id": "10", "snippet": {"title": "Music"}},
                {"id": "23", "snippet": {"title": "Deportes"}},
            ]
        });
        assert_eq!(parse_category_id(&items).as_deref(), Some("23"));
        assert_eq!(parse_category_id(&serde_json::json!({"items": []})), None);
    }

    // ---- finalize (ticket 04) ---------------------------------------------

    /// A cover JPEG on disk: the file is never decoded here, only uploaded.
    fn jpeg_file(name: &str, bytes: usize) -> PathBuf {
        let path = std::env::temp_dir().join(format!("vc-cover-{}-{name}.jpg", std::process::id()));
        let mut contents = vec![0xffu8, 0xd8, 0xff, 0xe0];
        contents.resize(bytes.max(4), 0x00);
        std::fs::write(&path, contents).unwrap();
        path
    }

    #[test]
    fn the_update_body_carries_the_complete_snippet_and_status() {
        let request = videos_update_request("vid-1", &metadata());

        assert_eq!(request.method, "PUT");
        assert_eq!(
            request.url,
            "https://www.googleapis.com/youtube/v3/videos\
             ?part=snippet,status&notifySubscribers=false"
        );
        assert_eq!(param(&request, "part").as_deref(), Some("snippet,status"));
        assert_eq!(
            param(&request, "notifySubscribers").as_deref(),
            Some("false")
        );
        assert_eq!(
            request.header("Content-Type"),
            Some("application/json; charset=UTF-8")
        );

        let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(body["id"], "vid-1");
        // `videos.update` clears whatever it is not sent, so a missing key
        // here would silently ship a broken video. Assert every one of them.
        for key in ["id", "title", "description", "categoryId"] {
            assert!(
                body["snippet"].get(key).is_some(),
                "snippet.{key} missing from {body}"
            );
        }
        for key in [
            "privacyStatus",
            "embeddable",
            "publicStatsViewable",
            "license",
            "selfDeclaredMadeForKids",
        ] {
            assert!(
                body["status"].get(key).is_some(),
                "status.{key} missing from {body}"
            );
        }

        assert_eq!(body["snippet"]["id"], "vid-1");
        assert_eq!(
            body["snippet"]["title"],
            "Palencia 2-1 León · J5 · Masculina"
        );
        assert_eq!(body["snippet"]["description"], "");
        assert_eq!(body["snippet"]["categoryId"], DEFAULT_CATEGORY_ID);
        // `private` at insert, `unlisted` at finalize (spec "Decisions" 2).
        assert_eq!(body["status"]["privacyStatus"], "unlisted");
        assert_eq!(body["status"]["embeddable"], true);
        assert_eq!(body["status"]["publicStatsViewable"], true);
        assert_eq!(body["status"]["license"], "youtube");
        assert_eq!(body["status"]["selfDeclaredMadeForKids"], false);
    }

    #[test]
    fn the_update_body_carries_the_chosen_visibility_and_never_public() {
        let private = videos_update_request(
            "vid-1",
            &UploadMetadata {
                visibility: Visibility::Private,
                ..metadata()
            },
        );
        let body: serde_json::Value = serde_json::from_slice(&private.body).unwrap();
        assert_eq!(body["status"]["privacyStatus"], "private");

        // `public` is unrepresentable: the enum has exactly the two safe values,
        // and the default is the unlisted one the spec asks for.
        assert_eq!(Visibility::default(), Visibility::Unlisted);
        assert!(!Visibility::ALL
            .iter()
            .any(|visibility| visibility.privacy_status() == "public"));
        assert_eq!(Visibility::ALL.len(), 2);

        // The insert stays `private` whatever the finalize choice is, so a
        // half-described video is never visible.
        let init = init_upload_request(&metadata(), 10);
        let body: serde_json::Value = serde_json::from_slice(&init.body).unwrap();
        assert_eq!(body["status"]["privacyStatus"], "private");
    }

    #[test]
    fn request_debug_output_never_prints_the_bearer_token() {
        let request = HttpRequest::get("https://example.test/a")
            .with_header("Authorization", "Bearer ya29.secret");
        let printed = format!("{request:?}");
        assert!(!printed.contains("ya29.secret"), "{printed}");
        assert!(printed.contains("<redacted>"), "{printed}");
        // Everything else is still there to debug with.
        assert!(printed.contains("https://example.test/a"), "{printed}");
    }

    #[test]
    fn the_update_body_carries_the_description_the_editor_finished() {
        let request = videos_update_request(
            "vid-1",
            &UploadMetadata {
                description: "Jornada 5 · Masculina · 12/04/2026".into(),
                ..metadata()
            },
        );
        let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(
            body["snippet"]["description"],
            "Jornada 5 · Masculina · 12/04/2026"
        );
    }

    #[test]
    fn the_thumbnail_request_posts_the_jpeg_as_one_media_upload() {
        let jpeg = vec![0xffu8, 0xd8, 0xff, 0xe0, 0x00, 0x10];
        let request = thumbnails_set_request("vid 1", jpeg.clone());

        assert_eq!(request.method, "POST");
        assert_eq!(
            request.url,
            "https://www.googleapis.com/upload/youtube/v3/thumbnails/set\
             ?videoId=vid%201&uploadType=media"
        );
        assert_eq!(param(&request, "videoId").as_deref(), Some("vid 1"));
        assert_eq!(param(&request, "uploadType").as_deref(), Some("media"));
        // The JPEG is the body, and `Content-Type` is what makes it one.
        assert_eq!(request.header("Content-Type"), Some("image/jpeg"));
        assert_eq!(request.body, jpeg);
    }

    #[test]
    fn an_impossible_thumbnail_is_refused_before_it_is_sent() {
        assert!(check_thumbnail_size(1).is_ok());
        assert!(check_thumbnail_size(MAX_THUMBNAIL_BYTES).is_ok());

        let too_big = check_thumbnail_size(MAX_THUMBNAIL_BYTES + 1).unwrap_err();
        assert!(too_big.message().contains("thumbnails"), "{too_big}");

        let empty = check_thumbnail_size(0).unwrap_err();
        assert!(empty.message().contains("empty"), "{empty}");
    }

    #[test]
    fn a_missing_cover_file_is_plain_language() {
        let path = std::env::temp_dir().join("vc-cover-that-does-not-exist.jpg");
        let _ = std::fs::remove_file(&path);
        let error = thumbnail_bytes(&path).unwrap_err();
        assert!(error.message().contains("cover"), "{error}");
    }

    #[test]
    fn the_done_state_links_to_the_watch_page_and_studio() {
        assert_eq!(watch_url("dQw4w9WgXcQ"), "https://youtu.be/dQw4w9WgXcQ");
        assert_eq!(
            studio_url("dQw4w9WgXcQ"),
            "https://studio.youtube.com/video/dQw4w9WgXcQ/edit"
        );
    }

    #[test]
    fn finalize_updates_the_metadata_then_sets_the_thumbnail() {
        let cover = jpeg_file("order", 64);
        let http = FakeHttp::new(vec![
            token_reply(),
            response(200, r#"{"id":"vid-1"}"#),
            response(200, r#"{"kind":"youtube#thumbnailSetResponse"}"#),
        ]);
        let mut session = session(http, FakeStore::with("1//refresh"));
        let mut events = Vec::new();

        let outcome = finalize_video(
            &mut session,
            "vid-1",
            &metadata(),
            Some(&cover),
            &FinalizePlan::default(),
            &mut |event| events.push(event),
        );

        assert!(outcome.failed.is_none(), "{:?}", outcome.failed);
        assert_eq!(
            outcome.applied,
            vec![FinalizeStep::Metadata, FinalizeStep::Thumbnail]
        );
        assert_eq!(
            events,
            vec![
                FinalizeEvent::Started(FinalizeStep::Metadata),
                FinalizeEvent::Applied(FinalizeStep::Metadata),
                FinalizeEvent::Started(FinalizeStep::Thumbnail),
                FinalizeEvent::Applied(FinalizeStep::Thumbnail),
                // No playlist chosen: nothing to insert (ticket 05).
                FinalizeEvent::Skipped(FinalizeStep::Playlist),
            ]
        );

        let sent = session.http.sent();
        assert_eq!(sent.len(), 3, "one token call, then one call per step");
        assert_eq!(sent[1].method, "PUT");
        assert_eq!(sent[1].url, videos_update_url());
        assert_eq!(sent[2].method, "POST");
        assert_eq!(sent[2].url, thumbnails_set_url("vid-1"));
        assert_eq!(sent[2].header("Content-Type"), Some("image/jpeg"));
        assert_eq!(sent[2].header("Authorization"), Some("Bearer ya29.access"));
        assert_eq!(sent[2].body.len(), 64);
        let _ = std::fs::remove_file(&cover);
    }

    #[test]
    fn without_a_cover_the_thumbnail_step_is_skipped() {
        let http = FakeHttp::new(vec![token_reply(), response(200, r#"{"id":"vid-1"}"#)]);
        let mut session = session(http, FakeStore::with("1//refresh"));
        let mut events = Vec::new();

        let outcome = finalize_video(
            &mut session,
            "vid-1",
            &metadata(),
            None,
            &FinalizePlan::default(),
            &mut |event| events.push(event),
        );

        assert_eq!(outcome.applied, vec![FinalizeStep::Metadata]);
        assert_eq!(
            events,
            vec![
                FinalizeEvent::Started(FinalizeStep::Metadata),
                FinalizeEvent::Applied(FinalizeStep::Metadata),
                FinalizeEvent::Skipped(FinalizeStep::Thumbnail),
                FinalizeEvent::Skipped(FinalizeStep::Playlist),
            ]
        );
        assert_eq!(session.http.sent().len(), 2, "no thumbnail call at all");
    }

    #[test]
    fn a_refused_thumbnail_keeps_the_video_and_names_the_retry() {
        let cover = jpeg_file("refused", 32);
        let http = FakeHttp::new(vec![
            token_reply(),
            response(200, r#"{"id":"vid-1"}"#),
            response(
                403,
                r#"{"error":{"code":403,"message":"The uploader is not allowed to upload custom thumbnails.","errors":[{"reason":"forbidden","message":"forbidden"}]}}"#,
            ),
        ]);
        let mut session = session(http, FakeStore::with("1//refresh"));

        let outcome = finalize_video(
            &mut session,
            "vid-1",
            &metadata(),
            Some(&cover),
            &FinalizePlan::default(),
            &mut |_| {},
        );

        let failure = outcome.failed.expect("a 4xx is a failed step, not a panic");
        assert_eq!(failure.step, FinalizeStep::Thumbnail);
        // Google's own sentence survives, so the editor knows whose fault it is.
        assert!(
            failure.message.contains("custom thumbnails"),
            "{}",
            failure.message
        );
        // No status code: the editor acts on Google's sentence, not on "403".
        assert!(!failure.message.contains("403"), "{}", failure.message);
        // The metadata step stays applied and no later step is attempted.
        assert_eq!(outcome.applied, vec![FinalizeStep::Metadata]);
        assert_eq!(session.http.sent().len(), 3);
        let _ = std::fs::remove_file(&cover);
    }

    #[test]
    fn retrying_finalize_resends_only_the_failed_step() {
        let cover = jpeg_file("retry", 32);
        let http = FakeHttp::new(vec![
            token_reply(),
            response(200, r#"{"id":"vid-1"}"#),
            response(403, r#"{"error":{"message":"forbidden"}}"#),
            response(200, r#"{"kind":"youtube#thumbnailSetResponse"}"#),
        ]);
        let mut session = session(http, FakeStore::with("1//refresh"));

        let first = finalize_video(
            &mut session,
            "vid-1",
            &metadata(),
            Some(&cover),
            &FinalizePlan::default(),
            &mut |_| {},
        );
        assert_eq!(
            first.failed.as_ref().map(|f| f.step),
            Some(FinalizeStep::Thumbnail)
        );

        // What the screen hands back on a retry: what YouTube already accepted.
        let plan = FinalizePlan {
            applied: first.applied.clone(),
            playlist_id: None,
        };
        let second = finalize_video(
            &mut session,
            "vid-1",
            &metadata(),
            Some(&cover),
            &plan,
            &mut |_| {},
        );

        assert!(second.failed.is_none(), "{:?}", second.failed);
        assert_eq!(second.applied, vec![FinalizeStep::Thumbnail]);
        let sent = session.http.sent();
        assert_eq!(sent.len(), 4, "the retry must not repeat videos.update");
        assert_eq!(sent[3].url, thumbnails_set_url("vid-1"));
        let _ = std::fs::remove_file(&cover);
    }

    #[test]
    fn a_metadata_failure_is_reported_with_googles_reason() {
        let http = FakeHttp::new(vec![
            token_reply(),
            response(
                403,
                r#"{"error":{"code":403,"message":"The request cannot be completed because you have exceeded your quota.","errors":[{"reason":"quotaExceeded","message":"quota"}]}}"#,
            ),
        ]);
        let mut session = session(http, FakeStore::with("1//refresh"));
        let mut events = Vec::new();

        let outcome = finalize_video(
            &mut session,
            "vid-1",
            &metadata(),
            None,
            &FinalizePlan::default(),
            &mut |event| events.push(event),
        );

        let failure = outcome.failed.expect("a quota error fails the step");
        assert_eq!(failure.step, FinalizeStep::Metadata);
        assert!(
            failure.message.contains("quotaExceeded"),
            "{}",
            failure.message
        );
        assert!(!failure.message.contains("403"), "{}", failure.message);
        assert!(matches!(
            events.last(),
            Some(FinalizeEvent::Failed {
                step: FinalizeStep::Metadata,
                ..
            })
        ));
        assert_eq!(session.http.sent().len(), 2, "nothing is retried blindly");
    }

    // ---- Playlists (ticket 05) -------------------------------------------

    fn playlists_cache(name: &str) -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("vc-playlists-{}-{name}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        path
    }

    fn page(items: &str, next: Option<&str>) -> String {
        match next {
            Some(token) => format!(r#"{{"items":[{items}],"nextPageToken":"{token}"}}"#),
            None => format!(r#"{{"items":[{items}]}}"#),
        }
    }

    fn item(id: &str, title: &str) -> String {
        format!(r#"{{"kind":"youtube#playlist","id":"{id}","snippet":{{"title":"{title}"}}}}"#)
    }

    #[test]
    fn the_list_request_asks_for_the_channels_own_playlists() {
        let cache = playlists_cache("shape");
        let http = FakeHttp::new(vec![
            token_reply(),
            response(200, &page(&item("PL1", "Primer equipo"), None)),
        ]);
        let mut session = session(http, FakeStore::with("1//refresh"));

        let load = refresh_playlists(&mut session, Some(&cache));

        assert_eq!(load.error, None);
        assert_eq!(
            load.playlists,
            vec![Playlist {
                id: "PL1".into(),
                title: "Primer equipo".into(),
            }]
        );
        let sent = session.http.sent();
        assert_eq!(sent.len(), 2, "one token call, then one page");
        assert_eq!(sent[1].method, "GET");
        assert_eq!(sent[1].url, playlists_list_url(None));
        assert_eq!(sent[1].header("Authorization"), Some("Bearer ya29.access"));
        assert_eq!(param(&sent[1], "part").as_deref(), Some("snippet"));
        assert_eq!(param(&sent[1], "mine").as_deref(), Some("true"));
        assert_eq!(param(&sent[1], "maxResults").as_deref(), Some("50"));
        assert_eq!(param(&sent[1], "pageToken"), None);
        let _ = std::fs::remove_file(&cache);
    }

    #[test]
    fn every_page_is_followed_until_the_token_runs_out() {
        let cache = playlists_cache("pages");
        let http = FakeHttp::new(vec![
            token_reply(),
            response(
                200,
                &page(
                    &format!(
                        "{},{}",
                        item("PL1", "Primer equipo"),
                        item("PL2", "Juvenil")
                    ),
                    Some("page two/=="),
                ),
            ),
            response(200, &page(&item("PL3", "Femenino"), None)),
        ]);
        let mut session = session(http, FakeStore::with("1//refresh"));

        let load = refresh_playlists(&mut session, Some(&cache));

        assert_eq!(load.error, None);
        assert_eq!(
            load.playlists
                .iter()
                .map(|playlist| playlist.id.as_str())
                .collect::<Vec<_>>(),
            vec!["PL1", "PL2", "PL3"]
        );
        let sent = session.http.sent();
        assert_eq!(sent.len(), 3);
        assert_eq!(param(&sent[1], "pageToken"), None);
        // The token is url-encoded, so a token with `/` or `=` still travels.
        assert_eq!(param(&sent[2], "pageToken").as_deref(), Some("page two/=="));
        assert!(
            sent[2].url.contains("pageToken=page%20two%2F%3D%3D"),
            "{}",
            sent[2].url
        );
        let _ = std::fs::remove_file(&cache);
    }

    #[test]
    fn the_cached_titles_answer_without_a_call() {
        let cache = playlists_cache("cached");
        write_cached_playlists(
            Some(&cache),
            &[Playlist {
                id: "PL9".into(),
                title: "Alevín".into(),
            }],
        );
        // This is the whole open-the-screen path: read the cache, no session,
        // no token, no network (ticket 01).
        assert_eq!(
            read_cached_playlists(Some(&cache)),
            Some(vec![Playlist {
                id: "PL9".into(),
                title: "Alevín".into(),
            }])
        );
        let _ = std::fs::remove_file(&cache);
    }

    #[test]
    fn a_cache_that_cannot_be_read_is_no_cache_until_a_refresh_rewrites_it() {
        let cache = playlists_cache("corrupt");
        std::fs::write(&cache, "{not json at all").unwrap();
        assert_eq!(read_cached_playlists(Some(&cache)), None);

        let http = FakeHttp::new(vec![
            token_reply(),
            response(200, &page(&item("PL1", "Primer equipo"), None)),
        ]);
        let mut session = session(http, FakeStore::with("1//refresh"));
        let load = refresh_playlists(&mut session, Some(&cache));

        assert_eq!(load.error, None);
        assert_eq!(load.playlists.len(), 1);
        assert!(
            read_cached_playlists(Some(&cache)).is_some(),
            "the cache is rewritten"
        );
        let _ = std::fs::remove_file(&cache);
    }

    #[test]
    fn a_refresh_that_fails_still_shows_the_cached_titles_with_the_reason() {
        let cache = playlists_cache("refresh-fails");
        write_cached_playlists(
            Some(&cache),
            &[Playlist {
                id: "PL9".into(),
                title: "Alevín".into(),
            }],
        );
        let http = FakeHttp::new(vec![token_reply()]);
        let mut session = session(http, FakeStore::with("1//refresh"));

        let load = refresh_playlists(&mut session, Some(&cache));

        assert_eq!(load.playlists.len(), 1, "the picker is never emptied");
        assert!(
            load.error
                .as_deref()
                .is_some_and(|message| !message.is_empty()),
            "{:?}",
            load.error
        );
        let _ = std::fs::remove_file(&cache);
    }

    #[test]
    fn a_refresh_without_a_cache_and_without_a_network_says_so() {
        let cache = playlists_cache("no-cache");
        let http = FakeHttp::new(vec![]);
        let mut session = session(http, FakeStore::with("1//refresh"));

        let load = refresh_playlists(&mut session, Some(&cache));

        assert!(load.playlists.is_empty());
        assert!(load.error.is_some(), "a silent empty picker is a bug");
        assert_eq!(read_cached_playlists(Some(&cache)), None);
        let _ = std::fs::remove_file(&cache);
    }

    #[test]
    fn a_machine_without_a_home_folder_simply_caches_nothing() {
        // `None` is "no cache directory", never a relative path: writing into
        // the process's working directory is how state ends up in a repo.
        assert_eq!(read_cached_playlists(None), None);
        write_cached_playlists(
            None,
            &[Playlist {
                id: "PL1".into(),
                title: "Primer equipo".into(),
            }],
        );
        assert_eq!(read_cached_category(None), None);
        write_cached_category(None, "17");
    }

    #[test]
    fn the_insert_body_names_the_playlist_and_the_video() {
        let request = playlist_items_insert_request("vid-1", "PL1");

        assert_eq!(request.method, "POST");
        assert_eq!(
            request.url,
            "https://www.googleapis.com/youtube/v3/playlistItems?part=snippet"
        );
        assert_eq!(param(&request, "part").as_deref(), Some("snippet"));
        let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(body["snippet"]["playlistId"], "PL1");
        assert_eq!(body["snippet"]["resourceId"]["kind"], "youtube#video");
        assert_eq!(body["snippet"]["resourceId"]["videoId"], "vid-1");
        // Filing a video must never republish it (spec "Traps").
        assert!(body.get("status").is_none(), "{body}");
    }

    #[test]
    fn the_playlist_step_runs_after_the_thumbnail() {
        let cover = jpeg_file("playlist-order", 32);
        let http = FakeHttp::new(vec![
            token_reply(),
            response(200, r#"{"id":"vid-1"}"#),
            response(200, r#"{"kind":"youtube#thumbnailSetResponse"}"#),
            created_reply(r#"{"kind":"youtube#playlistItem","id":"item-1"}"#),
        ]);
        let mut session = session(http, FakeStore::with("1//refresh"));
        let mut events = Vec::new();
        let plan = FinalizePlan {
            applied: Vec::new(),
            playlist_id: Some("PL1".into()),
        };

        let outcome = finalize_video(
            &mut session,
            "vid-1",
            &metadata(),
            Some(&cover),
            &plan,
            &mut |event| events.push(event),
        );

        assert!(outcome.failed.is_none(), "{:?}", outcome.failed);
        assert_eq!(
            outcome.applied,
            vec![
                FinalizeStep::Metadata,
                FinalizeStep::Thumbnail,
                FinalizeStep::Playlist
            ]
        );
        assert_eq!(
            events.last(),
            Some(&FinalizeEvent::Applied(FinalizeStep::Playlist))
        );
        let sent = session.http.sent();
        assert_eq!(sent.len(), 4, "token, metadata, thumbnail, playlist");
        assert_eq!(sent[2].url, thumbnails_set_url("vid-1"));
        assert_eq!(sent[3].url, playlist_items_insert_url());
        assert_eq!(sent[3].header("Authorization"), Some("Bearer ya29.access"));
        let _ = std::fs::remove_file(&cover);
    }

    #[test]
    fn no_playlist_chosen_skips_the_insert_entirely() {
        let cover = jpeg_file("playlist-none", 32);
        let http = FakeHttp::new(vec![
            token_reply(),
            response(200, r#"{"id":"vid-1"}"#),
            response(200, r#"{"kind":"youtube#thumbnailSetResponse"}"#),
        ]);
        let mut session = session(http, FakeStore::with("1//refresh"));
        let mut events = Vec::new();

        let outcome = finalize_video(
            &mut session,
            "vid-1",
            &metadata(),
            Some(&cover),
            &FinalizePlan::default(),
            &mut |event| events.push(event),
        );

        assert!(outcome.failed.is_none());
        assert!(events.contains(&FinalizeEvent::Skipped(FinalizeStep::Playlist)));
        assert!(
            !session
                .http
                .sent()
                .iter()
                .any(|request| request.url == playlist_items_insert_url()),
            "no insert call at all"
        );
        let _ = std::fs::remove_file(&cover);
    }

    #[test]
    fn a_deleted_playlist_is_a_readable_retryable_step_failure() {
        let cover = jpeg_file("playlist-stale", 32);
        let http = FakeHttp::new(vec![
            token_reply(),
            response(200, r#"{"id":"vid-1"}"#),
            response(200, r#"{"kind":"youtube#thumbnailSetResponse"}"#),
            response(
                404,
                r#"{"error":{"code":404,"message":"The playlist identified with the request's playlistId parameter cannot be found.","errors":[{"reason":"playlistNotFound","message":"not found"}]}}"#,
            ),
        ]);
        let mut session = session(http, FakeStore::with("1//refresh"));
        let plan = FinalizePlan {
            applied: Vec::new(),
            playlist_id: Some("PLgone".into()),
        };

        let outcome = finalize_video(
            &mut session,
            "vid-1",
            &metadata(),
            Some(&cover),
            &plan,
            &mut |_| {},
        );

        let failure = outcome.failed.expect("a stale playlist fails its own step");
        assert_eq!(failure.step, FinalizeStep::Playlist);
        assert!(
            failure.message.contains("Refresh"),
            "the message must name the fix: {}",
            failure.message
        );
        assert!(
            failure.message.contains("upload itself worked"),
            "the video is kept, and the message says so: {}",
            failure.message
        );
        // The video is uploaded and its details applied: only this step is left.
        assert_eq!(
            outcome.applied,
            vec![FinalizeStep::Metadata, FinalizeStep::Thumbnail]
        );
        let _ = std::fs::remove_file(&cover);
    }

    /// Finalize with only the playlist step left to run.
    fn only_the_playlist_left(playlist_id: &str) -> FinalizePlan {
        FinalizePlan {
            applied: vec![FinalizeStep::Metadata, FinalizeStep::Thumbnail],
            playlist_id: Some(playlist_id.into()),
        }
    }

    #[test]
    fn a_playlist_this_channel_cannot_file_into_is_not_a_silent_no_op() {
        let http = FakeHttp::new(vec![
            token_reply(),
            response(
                403,
                r#"{"error":{"code":403,"message":"The request is not supported for this playlist.","errors":[{"reason":"playlistOperationUnsupported","message":"unsupported"}]}}"#,
            ),
        ]);
        let mut session = session(http, FakeStore::with("1//refresh"));

        let outcome = finalize_video(
            &mut session,
            "vid-1",
            &metadata(),
            None,
            &only_the_playlist_left("PLother"),
            &mut |_| {},
        );
        let failure = outcome.failed.expect("a refusal is never a silent skip");

        assert!(failure.message.contains("Refresh"), "{}", failure.message);
        // The failed step's request is still a real insert, not a skipped step.
        assert_eq!(session.http.sent()[1].url, playlist_items_insert_url());
    }

    #[test]
    fn a_failing_playlist_insert_that_is_not_about_the_playlist_keeps_googles_words() {
        let http = FakeHttp::new(vec![
            token_reply(),
            response(
                403,
                r#"{"error":{"code":403,"message":"The request cannot be completed because you have exceeded your quota.","errors":[{"reason":"quotaExceeded","message":"quota"}]}}"#,
            ),
        ]);
        let mut session = session(http, FakeStore::with("1//refresh"));

        let outcome = finalize_video(
            &mut session,
            "vid-1",
            &metadata(),
            None,
            &only_the_playlist_left("PL1"),
            &mut |_| {},
        );
        let failure = outcome.failed.expect("a quota error fails the step");

        assert!(
            failure.message.contains("quotaExceeded"),
            "{}",
            failure.message
        );
        assert!(!failure.message.contains("Refresh"), "{}", failure.message);
    }

    #[test]
    fn the_persisted_step_and_visibility_names_round_trip() {
        for step in FINALIZE_ORDER {
            assert_eq!(FinalizeStep::from_str(step.as_str()), Some(step));
        }
        assert_eq!(FinalizeStep::from_str("teleporting"), None);

        for visibility in Visibility::ALL {
            assert_eq!(
                Visibility::from_str(visibility.privacy_status()),
                Some(visibility)
            );
        }
        assert_eq!(Visibility::from_str("public"), None);
    }
}
