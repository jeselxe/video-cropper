use std::fmt;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::youtube::*;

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
pub(crate) fn finish_response(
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    pub(crate) fn response_headers_are_read_case_insensitively() {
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

    #[test]
    pub(crate) fn request_debug_output_never_prints_the_bearer_token() {
        let request = HttpRequest::get("https://example.test/a")
            .with_header("Authorization", "Bearer ya29.secret");
        let printed = format!("{request:?}");
        assert!(!printed.contains("ya29.secret"), "{printed}");
        assert!(printed.contains("<redacted>"), "{printed}");
        // Everything else is still there to debug with.
        assert!(printed.contains("https://example.test/a"), "{printed}");
    }
}
