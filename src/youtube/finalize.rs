use std::path::Path;

use crate::youtube::*;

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
pub(crate) fn check_thumbnail_size(bytes: u64) -> Result<(), YoutubeError> {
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
pub(crate) fn apply_step<H: HttpTransport, S: TokenStore>(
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::youtube::test_support::*;

    #[test]
    pub(crate) fn the_update_body_carries_the_complete_snippet_and_status() {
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
    pub(crate) fn the_update_body_carries_the_chosen_visibility_and_never_public() {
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
    pub(crate) fn the_update_body_carries_the_description_the_editor_finished() {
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
    pub(crate) fn the_thumbnail_request_posts_the_jpeg_as_one_media_upload() {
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
    pub(crate) fn an_impossible_thumbnail_is_refused_before_it_is_sent() {
        assert!(check_thumbnail_size(1).is_ok());
        assert!(check_thumbnail_size(MAX_THUMBNAIL_BYTES).is_ok());

        let too_big = check_thumbnail_size(MAX_THUMBNAIL_BYTES + 1).unwrap_err();
        assert!(too_big.message().contains("thumbnails"), "{too_big}");

        let empty = check_thumbnail_size(0).unwrap_err();
        assert!(empty.message().contains("empty"), "{empty}");
    }

    #[test]
    pub(crate) fn a_missing_cover_file_is_plain_language() {
        let path = std::env::temp_dir().join("vc-cover-that-does-not-exist.jpg");
        let _ = std::fs::remove_file(&path);
        let error = thumbnail_bytes(&path).unwrap_err();
        assert!(error.message().contains("cover"), "{error}");
    }

    #[test]
    pub(crate) fn the_done_state_links_to_the_watch_page_and_studio() {
        assert_eq!(watch_url("dQw4w9WgXcQ"), "https://youtu.be/dQw4w9WgXcQ");
        assert_eq!(
            studio_url("dQw4w9WgXcQ"),
            "https://studio.youtube.com/video/dQw4w9WgXcQ/edit"
        );
    }

    #[test]
    pub(crate) fn finalize_updates_the_metadata_then_sets_the_thumbnail() {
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
    pub(crate) fn without_a_cover_the_thumbnail_step_is_skipped() {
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
    pub(crate) fn a_refused_thumbnail_keeps_the_video_and_names_the_retry() {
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
    pub(crate) fn retrying_finalize_resends_only_the_failed_step() {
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
    pub(crate) fn a_metadata_failure_is_reported_with_googles_reason() {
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

    #[test]
    pub(crate) fn the_playlist_step_runs_after_the_thumbnail() {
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
    pub(crate) fn no_playlist_chosen_skips_the_insert_entirely() {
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
    pub(crate) fn a_deleted_playlist_is_a_readable_retryable_step_failure() {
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

    #[test]
    pub(crate) fn a_playlist_this_channel_cannot_file_into_is_not_a_silent_no_op() {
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
    pub(crate) fn a_failing_playlist_insert_that_is_not_about_the_playlist_keeps_googles_words() {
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
    pub(crate) fn the_persisted_step_and_visibility_names_round_trip() {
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
