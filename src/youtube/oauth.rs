use std::fmt;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::youtube::*;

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

pub(crate) fn token_request(kind: TokenRequest<'_>, credentials: &Credentials) -> HttpRequest {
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

pub(crate) enum TokenRequest<'a> {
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

pub(crate) fn answer_once(
    mut stream: TcpStream,
    expected_state: &str,
) -> Result<CallbackReply, YoutubeError> {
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

pub(crate) fn status_reason(status: u16) -> &'static str {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::youtube::test_support::*;

    #[test]
    pub(crate) fn pkce_challenge_matches_the_rfc_7636_vector() {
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
    pub(crate) fn generated_verifiers_are_url_safe_and_inside_the_rfc_range() {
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
    pub(crate) fn consent_url_requests_offline_access_with_s256_pkce() {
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
    pub(crate) fn consent_url_asks_for_the_force_ssl_scope() {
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
    pub(crate) fn a_second_sign_in_does_not_force_the_consent_screen_again() {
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

    #[test]
    pub(crate) fn callback_with_matching_state_yields_the_code() {
        let reply = handle_callback(&get("/oauth2callback?state=abc&code=4%2Fxyz"), "abc");
        assert_eq!(reply.status, 200);
        assert_eq!(reply.code.as_deref(), Some("4/xyz"));
        assert!(!reply.keep_listening);
    }

    #[test]
    pub(crate) fn callback_with_a_mismatched_state_is_rejected() {
        let reply = handle_callback(&get("/oauth2callback?state=other&code=4%2Fxyz"), "abc");
        assert_eq!(reply.status, 400);
        assert_eq!(reply.code, None);
        assert!(reply.body.contains("rejected"));
        assert!(!reply.keep_listening);
    }

    #[test]
    pub(crate) fn callback_without_a_state_is_rejected() {
        let reply = handle_callback(&get("/oauth2callback?code=4%2Fxyz"), "abc");
        assert_eq!(reply.status, 400);
        assert_eq!(reply.code, None);
    }

    #[test]
    pub(crate) fn unrelated_paths_keep_the_listener_waiting() {
        // Browsers ask for a favicon; that must not end the flow.
        let reply = handle_callback(&get("/favicon.ico"), "abc");
        assert_eq!(reply.status, 404);
        assert!(reply.keep_listening);
        assert_eq!(reply.code, None);
    }

    #[test]
    pub(crate) fn a_cancelled_sign_in_is_reported_in_plain_language() {
        let reply = handle_callback(&get("/oauth2callback?error=access_denied&state=abc"), "abc");
        assert_eq!(reply.status, 400);
        assert_eq!(reply.code, None);
        assert!(reply.body.contains("cancelled"));
        assert!(!reply.keep_listening);
    }

    #[test]
    pub(crate) fn a_missing_code_asks_the_editor_to_try_again() {
        let reply = handle_callback(&get("/oauth2callback?state=abc"), "abc");
        assert_eq!(reply.status, 400);
        assert!(
            reply.body.contains("try signing in again")
                || reply.body.contains("Try signing in again")
        );
    }

    #[test]
    pub(crate) fn only_get_is_answered_on_the_redirect_path() {
        let reply = handle_callback(
            "POST /oauth2callback?state=abc&code=x HTTP/1.1\r\n\r\n",
            "abc",
        );
        assert_eq!(reply.status, 405);
        assert_eq!(reply.code, None);
    }

    #[test]
    pub(crate) fn the_loopback_redirect_uri_uses_an_ephemeral_loopback_port() {
        let server = LoopbackServer::bind().expect("loopback bind");
        assert_ne!(server.port(), 0);
        assert_eq!(
            server.redirect_uri(),
            format!("http://127.0.0.1:{}/oauth2callback", server.port())
        );
    }

    #[test]
    pub(crate) fn credentials_parse_from_the_flat_config_shape() {
        let parsed = parse_credentials(r#"{"client_id":"id","client_secret":"secret"}"#)
            .expect("flat shape");
        assert_eq!(parsed.client_id, "id");
        assert_eq!(parsed.client_secret, "secret");
    }

    #[test]
    pub(crate) fn credentials_parse_from_googles_installed_app_shape() {
        let parsed = parse_credentials(
            r#"{"installed":{"client_id":"id","project_id":"p","client_secret":"secret"}}"#,
        )
        .expect("installed shape");
        assert_eq!(parsed.client_id, "id");
        assert_eq!(parsed.client_secret, "secret");
    }

    #[test]
    pub(crate) fn a_missing_client_id_points_at_the_config_file() {
        let error = parse_credentials(r#"{"client_secret":"secret"}"#).unwrap_err();
        let message = error.message();
        assert!(message.contains("youtube-client.json"), "{message}");
        assert!(message.contains("client_id"), "{message}");
    }

    #[test]
    pub(crate) fn a_broken_config_file_does_not_panic() {
        let error = parse_credentials("not json").unwrap_err();
        assert!(error.message().contains("youtube-client.json"));
    }

    #[test]
    pub(crate) fn debug_output_never_prints_the_client_secret() {
        let printed = format!("{:?}", credentials());
        assert!(!printed.contains("shhh"), "{printed}");
        assert!(printed.contains("client-id"));
    }
}
