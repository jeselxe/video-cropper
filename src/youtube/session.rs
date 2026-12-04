use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::youtube::*;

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

pub(crate) struct CachedAccess {
    token: String,
    /// Unix seconds after which the token must be refreshed.
    expires_at: u64,
}

/// Holds the access-token cache and the refresh token. Everything network-bound
/// on it runs on a worker thread (`bg::run`), hence `Send` everywhere.
pub(crate) struct AuthSession<H: HttpTransport, S: TokenStore> {
    pub(crate) http: H,
    pub(crate) store: S,
    credentials: CredentialsSource,
    pub(crate) cached: Option<CachedAccess>,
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

pub(crate) fn bearer(token: &str) -> String {
    format!("Bearer {token}")
}

pub(crate) fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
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
    use crate::youtube::test_support::*;

    #[test]
    pub(crate) fn exchanging_a_code_posts_the_pkce_verifier() {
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
    pub(crate) fn a_token_error_keeps_googles_description() {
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
    pub(crate) fn a_refresh_uses_the_stored_refresh_token_and_is_cached() {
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
    pub(crate) fn an_expiring_access_token_is_refreshed_silently() {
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
    pub(crate) fn without_a_stored_token_the_editor_is_asked_to_sign_in() {
        let http = FakeHttp::new(vec![]);
        let mut session = session(http, FakeStore::empty());
        assert!(!session.has_stored_token().unwrap());
        let error = session.access_token_at(0).unwrap_err();
        assert!(error.message().contains("Not signed in"), "{error}");
        assert!(session.http.sent().is_empty(), "no network without a token");
    }

    #[test]
    pub(crate) fn signed_out_sessions_forget_the_cached_token_and_clear_the_keychain() {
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
    pub(crate) fn an_authorized_call_sends_the_bearer_token() {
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
    pub(crate) fn a_401_refreshes_once_and_replays_the_call() {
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

    #[test]
    pub(crate) fn channel_name_reads_the_first_item_title() {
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
    pub(crate) fn an_account_without_a_channel_is_explained() {
        let error = channel_title(&serde_json::json!({"items": []})).unwrap_err();
        assert!(error.message().contains("no YouTube channel"), "{error}");
    }

    #[test]
    pub(crate) fn a_channel_that_is_denied_long_uploads_blocks_the_transfer() {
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
    pub(crate) fn an_allowed_channel_costs_one_call_and_lets_the_upload_start() {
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
}
