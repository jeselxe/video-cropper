use std::path::{Path, PathBuf};

use crate::youtube::*;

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
pub(crate) fn file_total(path: &Path) -> Result<u64, YoutubeError> {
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
pub(crate) fn send_from<H: HttpTransport, S: TokenStore>(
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
pub(crate) fn finish_transfer(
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::youtube::test_support::*;

    #[test]
    pub(crate) fn the_initiation_request_asks_for_a_private_resumable_upload() {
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
    pub(crate) fn a_typed_description_travels_with_the_insert_body() {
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
    pub(crate) fn the_session_uri_comes_from_the_location_header() {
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
    pub(crate) fn a_308_range_header_names_the_next_byte_to_send() {
        let partial = HttpResponse {
            status: 308,
            headers: vec![("Range".into(), "bytes=0-1234".into())],
            body: Vec::new(),
        };
        assert_eq!(resume_offset(&partial), Some(1235));
        assert_eq!(resume_offset(&response(308, "")), None);
    }

    #[test]
    pub(crate) fn a_201_reply_yields_the_video_id() {
        let created = created_reply(r#"{"kind":"youtube#video","id":"dQw4w9WgXcQ"}"#);
        assert_eq!(uploaded_video_id(&created).unwrap(), "dQw4w9WgXcQ");
        assert!(uploaded_video_id(&created_reply("{}")).is_err());
    }

    #[test]
    pub(crate) fn a_transfer_introduces_itself_then_streams_the_file_to_the_session_uri() {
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
    pub(crate) fn a_4xx_on_initiation_keeps_googles_message() {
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
    pub(crate) fn a_cancelled_transfer_sends_nothing() {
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

    #[test]
    pub(crate) fn the_probe_is_an_empty_put_with_a_wildcard_content_range() {
        let request = probe_request("https://upload.example/session/abc", 4096);
        assert_eq!(request.method, "PUT");
        assert!(request.body.is_empty());
        assert_eq!(request.header("Content-Length"), Some("0"));
        assert_eq!(request.header("Content-Range"), Some("bytes */4096"));
    }

    #[test]
    pub(crate) fn a_probe_answers_resume_expired_or_complete() {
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
    pub(crate) fn a_resume_sends_the_remainder_from_the_byte_the_probe_named() {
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
    pub(crate) fn an_expired_session_starts_a_new_one_from_zero_and_says_so() {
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
    pub(crate) fn a_probe_that_answers_2xx_needs_no_bytes_at_all() {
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
    pub(crate) fn the_category_id_is_read_from_the_cache_without_a_call() {
        let cache = categories_cache("cached");
        write_cached_category(Some(&cache), "22");
        assert_eq!(read_cached_category(Some(&cache)).as_deref(), Some("22"));

        let mut session = session(FakeHttp::new(Vec::new()), FakeStore::with("1//refresh"));
        assert_eq!(resolve_category_id(&mut session, Some(&cache)), "22");
        assert!(session.http.sent().is_empty());
        let _ = std::fs::remove_file(&cache);
    }

    #[test]
    pub(crate) fn a_missing_cache_resolves_sports_once_and_remembers_it() {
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
    pub(crate) fn a_failing_category_call_falls_back_to_the_documented_default() {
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
    pub(crate) fn the_sports_category_is_recognised_in_english_and_spanish() {
        let items = serde_json::json!({
            "items": [
                {"id": "10", "snippet": {"title": "Music"}},
                {"id": "23", "snippet": {"title": "Deportes"}},
            ]
        });
        assert_eq!(parse_category_id(&items).as_deref(), Some("23"));
        assert_eq!(parse_category_id(&serde_json::json!({"items": []})), None);
    }
}
