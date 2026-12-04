use std::path::PathBuf;
use std::time::Instant;

use gpui::{div, img, prelude::*, px, rgb, AnyElement, Context, MouseButton};

use crate::app::CropPreview;
use crate::bg;
use crate::model::*;
use crate::upload::*;
use crate::widgets;
use crate::youtube::{self, AuthState};

/// How one attempt begins: a new session, or the one an earlier run recorded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum UploadAttempt {
    /// Nothing on the wire yet: initiate a session and send the whole file.
    Fresh,
    /// A recorded session: probe it, then send what is missing. `offset` is the
    /// byte count that survived, kept so the bar starts where it was.
    Resume {
        session_uri: String,
        offset: u64,
        total: u64,
    },
}

impl UploadAttempt {
    /// The first screen state of the attempt. A resumed one shows the bytes
    /// that survived, so the bar does not slide back to zero while probing.
    fn starting_state(&self, total: u64) -> UploadState {
        match self {
            UploadAttempt::Fresh => UploadState::starting(total),
            UploadAttempt::Resume {
                session_uri,
                offset,
                ..
            } => {
                let mut state = UploadState::starting(total);
                state.session(session_uri.clone());
                state.bytes_sent = (*offset).min(total);
                state
            }
        }
    }
}

impl CropPreview {
    /// Open the upload screen for the finished concat, pre-filled from the
    /// match details the Cover tab already holds, and ask YouTube who we are
    /// connected as. Nothing here touches the network on the UI thread.
    pub(crate) fn open_upload(&mut self, cx: &mut Context<Self>) {
        if self.concat_output.is_none() {
            return;
        }
        let home = self
            .cover_teams
            .get(self.cover_home)
            .map(|t| t.name.clone())
            .unwrap_or_else(|| "Home".into());
        let away = self
            .cover_teams
            .get(self.cover_away)
            .map(|t| t.name.clone())
            .unwrap_or_else(|| "Away".into());
        self.upload_form.prefill(
            suggest_title(
                &home,
                &away,
                self.cover_home_score,
                self.cover_away_score,
                self.cover_matchday,
                self.cover_competition,
            ),
            suggest_description(
                &home,
                &away,
                self.cover_home_score,
                self.cover_away_score,
                self.cover_matchday,
                &self.cover_date,
                self.cover_competition,
            ),
        );
        self.upload_form.focus = None;
        self.show_upload = true;
        self.refresh_youtube_status(cx);
        // Cached titles only: opening the screen never touches the network
        // (ticket 01). An empty cache leaves the picker asking for a Refresh.
        self.load_cached_playlists(cx);
    }

    /// Opening the screen: the cached titles, read on a worker thread, and the
    /// remembered choice beside them. No token, no request: ticket 01 says
    /// opening the screen must not touch the network, so an empty cache is a
    /// prompt to press **Refresh**, not a silent fetch.
    pub(crate) fn load_cached_playlists(&mut self, cx: &mut Context<Self>) {
        if !self.playlists.playlists.is_empty() {
            // Already on screen from this session; nothing to re-read.
            return;
        }
        let cache = youtube::playlist_cache_path();
        let choice_file = playlist_choice_path();
        bg::run(
            cx,
            move || {
                // Both files are read here, never on the UI thread.
                let playlists = youtube::read_cached_playlists(cache.as_deref())?;
                Some((
                    youtube::PlaylistLoad {
                        playlists,
                        error: None,
                    },
                    read_playlist_choice(choice_file.as_deref()),
                ))
            },
            |this, loaded, _cx| {
                if let Some((load, remembered)) = loaded {
                    this.playlists.apply_load(load, remembered);
                }
            },
        );
    }

    /// The editor's **Refresh**: always goes to the network, and falls back to
    /// the cached titles (with the reason) when that call fails.
    pub(crate) fn refresh_playlists(&mut self, cx: &mut Context<Self>) {
        if matches!(self.playlists.status, PlaylistStatus::Loading) {
            return;
        }
        self.playlists.status = PlaylistStatus::Loading;
        let auth = self.youtube.clone();
        let cache = youtube::playlist_cache_path();
        let choice_file = playlist_choice_path();
        bg::run(
            cx,
            move || {
                let mut session = youtube::lock(&auth);
                let load = youtube::refresh_playlists(&mut session, cache.as_deref());
                (load, read_playlist_choice(choice_file.as_deref()))
            },
            |this, (load, remembered), _cx| this.playlists.apply_load(load, remembered),
        );
        cx.notify();
    }

    /// Remember the editor's pick, including **No playlist**, which is sticky:
    /// the picker keeps saying "No playlist" and the insert step is skipped.
    /// The write is file IO, so it happens on the worker thread.
    pub(crate) fn choose_playlist(&mut self, choice: PlaylistChoice, cx: &mut Context<Self>) {
        if !self.playlists.choose(choice.clone()) {
            return;
        }
        let path = playlist_choice_path();
        bg::run(
            cx,
            move || write_playlist_choice(path.as_deref(), Some(&choice)),
            |_this, _result, _cx| {},
        );
    }

    /// One worker round-trip that answers "are we connected, and to which
    /// channel?" from the Keychain plus `channels.list`. With no stored token
    /// it never sends a request, so opening the screen stays offline-safe.
    pub(crate) fn refresh_youtube_status(&mut self, cx: &mut Context<Self>) {
        if matches!(
            self.youtube_auth,
            Some(AuthState::Connecting) | Some(AuthState::Connected { .. })
        ) {
            return;
        }
        let auth = self.youtube.clone();
        bg::run(
            cx,
            move || {
                let mut session = youtube::lock(&auth);
                if !session.has_stored_token()? {
                    return Ok(None);
                }
                session.channel_name().map(Some)
            },
            |this, result, _cx| {
                this.youtube_auth = Some(match result {
                    Ok(Some(channel)) => AuthState::Connected { channel },
                    Ok(None) => AuthState::Disconnected,
                    Err(error) => AuthState::Failed {
                        message: error.message(),
                    },
                });
            },
        );
    }

    /// Run the whole OAuth flow on a worker thread: it blocks on the browser,
    /// so the window keeps painting while the editor signs in.
    pub(crate) fn youtube_sign_in(&mut self, cx: &mut Context<Self>) {
        if matches!(self.youtube_auth, Some(AuthState::Connecting)) {
            return;
        }
        self.youtube_auth = Some(AuthState::Connecting);
        let auth = self.youtube.clone();
        bg::run(
            cx,
            move || {
                let mut session = youtube::lock(&auth);
                youtube::sign_in(&mut session, &youtube::open_url)
            },
            |this, result, _cx| {
                this.youtube_auth = Some(match result {
                    Ok(channel) => AuthState::Connected { channel },
                    Err(error) => AuthState::Failed {
                        message: error.message(),
                    },
                });
            },
        );
        cx.notify();
    }

    /// Forget the token. The Keychain write happens off the UI thread; the
    /// screen shows the signed-out rows immediately.
    pub(crate) fn youtube_disconnect(&mut self, cx: &mut Context<Self>) {
        let auth = self.youtube.clone();
        self.youtube_auth = Some(AuthState::Disconnected);
        bg::run(
            cx,
            move || youtube::lock(&auth).sign_out(),
            |this, result, _cx| {
                if let Err(error) = result {
                    this.youtube_auth = Some(AuthState::Failed {
                        message: error.message(),
                    });
                }
            },
        );
        cx.notify();
    }

    pub(crate) fn close_upload(&mut self) {
        self.show_upload = false;
        self.upload_form.focus = None;
    }

    /// Start the resumable transfer on a worker thread.
    ///
    /// Everything network-bound (channel gate, category cache, session
    /// initiation, the byte transfer) happens inside `bg::run_streaming`, which
    /// hands snapshots of [`UploadState`] back to this thread. Nothing here
    /// touches the network, so the window keeps painting and the fields keep
    /// accepting keystrokes for the whole upload.
    pub(crate) fn upload_start(&mut self, cx: &mut Context<Self>) {
        self.run_upload(UploadAttempt::Fresh, cx);
    }

    /// Continue the session a previous attempt or launch recorded: the worker
    /// probes it with an empty `PUT` and then sends only the bytes YouTube is
    /// still missing.
    pub(crate) fn upload_resume(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.upload.as_ref() else {
            return;
        };
        let offset = state.bytes_sent;
        let total = state.bytes_total;
        let session_uri = state.session_uri.clone();
        match session_uri {
            Some(session_uri) => self.run_upload(
                UploadAttempt::Resume {
                    session_uri,
                    offset,
                    total,
                },
                cx,
            ),
            // Nothing recorded to probe: this is a fresh upload.
            None => self.run_upload(UploadAttempt::Fresh, cx),
        }
    }

    /// One attempt, on a worker thread — or refused locally when the file
    /// cannot travel at all (gone, empty, over the size ceiling), because that
    /// answer never needs the network.
    fn run_upload(&mut self, attempt: UploadAttempt, cx: &mut Context<Self>) {
        if self
            .upload
            .as_ref()
            .map(UploadState::is_running)
            .unwrap_or(false)
        {
            return;
        }
        let Some(path) = self.concat_output.clone() else {
            return;
        };
        let total = match file_size(&path) {
            None => {
                self.refuse(file_missing_failure(&path), cx);
                return;
            }
            Some(0) => {
                self.refuse(empty_file_failure(&path), cx);
                return;
            }
            Some(total) => total,
        };
        if total > youtube::MAX_UPLOAD_BYTES {
            self.refuse(too_large_failure(total), cx);
            return;
        }
        // A recorded session for different bytes is not a resume: the offsets
        // would point into the wrong file, so the transfer starts over.
        let attempt = match attempt {
            UploadAttempt::Resume {
                session_uri,
                offset,
                total: recorded,
            } if recorded == total && offset < total => UploadAttempt::Resume {
                session_uri,
                offset,
                total,
            },
            _ => UploadAttempt::Fresh,
        };

        // A fresh flag per attempt: a cancel cannot leak into the next upload.
        let cancel = youtube::cancel_flag();
        self.upload_cancel = cancel.clone();
        let title = self.upload_form.title.trim().to_string();
        let description = self.upload_form.description.clone();
        // The cover is what becomes the thumbnail; `None` simply skips that
        // step instead of inventing an image.
        let cover = self.cover_path.clone();
        let local_path = path.clone();
        // The picker's choice travels with the worker: `None` skips
        // `playlistItems.insert` entirely ("No playlist" is a real choice). The
        // visibility and the playlist travel on the state as well, so the record
        // a relaunch reads can finish exactly this attempt.
        let playlist_id = self.playlists.playlist_id();
        let visibility = self.upload_form.visibility;
        let auth = self.youtube.clone();
        let record = record_path();
        self.upload = Some(
            attempt
                .starting_state(total)
                .with_path(local_path.clone())
                .with_choices(visibility, playlist_id.clone()),
        );

        bg::run_streaming(
            cx,
            move |report| {
                let mut state = attempt
                    .starting_state(total)
                    .with_path(local_path)
                    .with_choices(visibility, playlist_id.clone());
                // Every snapshot reaches the state file too, so a quit costs at
                // most one chunk. `persist` also removes the file once the
                // transfer cannot be continued any more.
                let mut publish = |state: &UploadState| {
                    persist(record.as_deref(), state);
                    report(state.clone());
                };
                publish(&state);
                let mut meter = RateMeter::new();
                let started = Instant::now();

                // One unit, once per install: cached under Application
                // Support, and a failure falls back to Sports. Resolved before
                // the transfer so `videos.update` can repeat the same id.
                let category_id = {
                    let mut session = youtube::lock(&auth);
                    youtube::resolve_category_id(
                        &mut session,
                        youtube::category_cache_path().as_deref(),
                    )
                };
                let metadata = youtube::UploadMetadata {
                    title,
                    description,
                    category_id,
                    visibility,
                };
                state.category_id = Some(metadata.category_id.clone());

                let result = {
                    let mut session = youtube::lock(&auth);
                    let mut on_event = |event: youtube::UploadEvent| match event {
                        youtube::UploadEvent::Session(uri) => {
                            state.session(uri);
                            publish(&state);
                        }
                        youtube::UploadEvent::Progress { sent, total } => {
                            let eta = meter.sample(sent, started.elapsed(), total);
                            state.progress(sent, eta);
                            publish(&state);
                        }
                        youtube::UploadEvent::Restarted => {
                            state.restarted();
                            publish(&state);
                        }
                    };
                    // The channel gate runs first: a channel that cannot upload
                    // has to read as a channel problem, not as a mystery once
                    // the bytes are already moving.
                    match session.check_channel_can_upload() {
                        Err(error) => Err(error),
                        Ok(()) => match &attempt {
                            UploadAttempt::Fresh => youtube::upload_video(
                                &mut session,
                                &path,
                                &metadata,
                                &cancel,
                                &mut on_event,
                            ),
                            UploadAttempt::Resume {
                                session_uri, total, ..
                            } => youtube::resume_upload(
                                &mut session,
                                &path,
                                &metadata,
                                session_uri,
                                *total,
                                &cancel,
                                &mut on_event,
                            ),
                        },
                    }
                };

                match result {
                    Ok(outcome) => {
                        // The bytes are up: from here on nothing can cost the
                        // transfer, only a retry of one cheap call.
                        state.finalize(outcome.video_id.clone());
                        // `publish` persists the snapshot as well as reporting
                        // it, so a restart mid-finalize resumes here too.
                        publish(&state);
                        let plan = youtube::FinalizePlan {
                            applied: Vec::new(),
                            playlist_id: playlist_id.clone(),
                        };
                        let mut on_step = |event: youtube::FinalizeEvent| {
                            state.finalize_event(&event);
                            publish(&state);
                        };
                        let finished = {
                            let mut session = youtube::lock(&auth);
                            youtube::finalize_video(
                                &mut session,
                                &outcome.video_id,
                                &metadata,
                                cover.as_deref(),
                                &plan,
                                &mut on_step,
                            )
                        };
                        match finished.failed {
                            Some(failure) => state.finalize_failed(failure.step, failure.message),
                            None => state.done(),
                        }
                    }
                    Err(youtube::YoutubeError::Cancelled) => state.cancel(),
                    Err(error) => state.fail_with(failure_for(&error)),
                }
                publish(&state);
            },
            |this, state, _cx| this.upload = Some(state),
        );
        cx.notify();
    }

    /// Fail without touching the network, with the copy and the one action the
    /// case deserves.
    fn refuse(&mut self, failure: UploadFailure, cx: &mut Context<Self>) {
        let mut state = UploadState::starting(0);
        state.fail_with(failure);
        persist(record_path().as_deref(), &state);
        self.upload = Some(state);
        cx.notify();
    }

    /// Retry finalize after a failed step: `videos.update`, `thumbnails.set`
    /// and (ticket 05) `playlistItems.insert` are cheap, so the retry re-runs
    /// the failed step and the ones after it — never the transfer, and never a
    /// step YouTube already accepted.
    pub(crate) fn retry_finalize(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.upload.clone() else {
            return;
        };
        if !state.can_retry_finalize() {
            return;
        }
        let Some(video_id) = state.video_id.clone() else {
            return;
        };
        let visibility = self.upload_form.visibility;
        let playlist_id = self.playlists.playlist_id();
        let metadata = youtube::UploadMetadata {
            title: self.upload_form.title.trim().to_string(),
            description: self.upload_form.description.clone(),
            category_id: state
                .category_id
                .clone()
                .unwrap_or_else(|| youtube::DEFAULT_CATEGORY_ID.to_string()),
            visibility,
        };
        let plan = youtube::FinalizePlan {
            applied: state.applied_steps(),
            playlist_id: playlist_id.clone(),
        };
        let cover = self.cover_path.clone();
        let auth = self.youtube.clone();
        let record = record_path();

        bg::run_streaming(
            cx,
            move |report| {
                let mut state = state;
                state.retrying();
                state.visibility = visibility;
                state.playlist_id = playlist_id;
                // A quit during the retry has to come back to the same place,
                // so every step reaches the state file as well as the screen.
                persist(record.as_deref(), &state);
                report(state.clone());
                let mut on_step = |event: youtube::FinalizeEvent| {
                    state.finalize_event(&event);
                    persist(record.as_deref(), &state);
                    report(state.clone());
                };
                let finished = {
                    let mut session = youtube::lock(&auth);
                    youtube::finalize_video(
                        &mut session,
                        &video_id,
                        &metadata,
                        cover.as_deref(),
                        &plan,
                        &mut on_step,
                    )
                };
                match finished.failed {
                    Some(failure) => state.finalize_failed(failure.step, failure.message),
                    None => state.done(),
                }
                persist(record.as_deref(), &state);
                report(state);
            },
            |this, state, _cx| this.upload = Some(state),
        );
        cx.notify();
    }

    /// Cooperative cancel: the worker notices at its next chunk boundary, the
    /// local file stays where it is, and the screen becomes usable again.
    pub(crate) fn upload_cancel_now(&mut self) {
        youtube::cancel(&self.upload_cancel);
        if let Some(state) = self.upload.as_mut() {
            state.cancel();
            // A cancelled transfer is not resumable by design: the record goes
            // so the next launch does not offer it back.
            persist(record_path().as_deref(), state);
        }
    }

    /// Run the one action a mapped failure offers. Every case ends somewhere
    /// useful: the same session again, a new sign-in, a new export, or Studio.
    pub(crate) fn apply_recovery(&mut self, recovery: Recovery, cx: &mut Context<Self>) {
        match recovery {
            Recovery::TryAgain | Recovery::WaitForReset => {
                let resumable = self
                    .upload
                    .as_ref()
                    .map(UploadState::can_resume)
                    .unwrap_or(false);
                if resumable {
                    self.upload_resume(cx);
                } else {
                    self.upload_start(cx);
                }
            }
            // The bytes are up, so only the cheap calls are repeated.
            Recovery::RetryFinalize => self.retry_finalize(cx),
            Recovery::SignInAgain => self.youtube_sign_in(cx),
            // The fix is a new export, which starts on the Concat tab.
            Recovery::ExportAgain | Recovery::ShorterFile => self.close_upload(),
            Recovery::FixChannel => {
                bg::run(
                    cx,
                    || youtube::open_url(STUDIO_URL),
                    |_this, _result, _cx| {},
                );
            }
        }
    }

    /// Pick up an interrupted transfer at launch: the file path, the session
    /// and the bytes already sent all come back from the record, so `⌘U` offers
    /// Resume instead of starting a second upload.
    pub(crate) fn restore_upload_session(&mut self) {
        let Some(record) = record_path().and_then(|path| load_record(&path)) else {
            return;
        };
        self.concat_output = Some(record.file_path.clone());
        // The interrupted upload lives on Concat, so land the editor there and
        // leave the screen one keystroke away instead of forcing an overlay.
        self.active_tool = Tool::Concat;
        // The retry has to apply the visibility the editor chose and file the
        // video where they said, so the record seeds the screen's choices.
        self.upload_form.visibility = record.visibility;
        if let Some(playlist_id) = record.playlist_id.clone() {
            self.playlists.choose(PlaylistChoice::Id(playlist_id));
        }
        self.upload = Some(UploadState::from_record(&record));
    }

    /// **Generate cover** on the upload screen. The cover is rendered by the
    /// Cover tab, which already holds the same match details, so the shortest
    /// honest implementation is to close this overlay and land the editor
    /// there (the upload screen is one `⌘U` away again afterwards).
    pub(crate) fn upload_generate_cover(&mut self) {
        self.close_upload();
        self.active_tool = Tool::Cover;
    }

    /// Keystrokes while the upload screen is up. `Esc` closes it; otherwise the
    /// focused field owns the keyboard so global shortcuts never fire mid-word.
    /// Returns whether anything changed.
    pub(crate) fn handle_upload_keystroke(&mut self, keystroke: &gpui::Keystroke) -> bool {
        if keystroke.key == "escape" {
            let was_open = self.show_upload;
            self.close_upload();
            return was_open;
        }
        self.upload_form
            .type_keystroke(&keystroke.key, keystroke.key_char.as_deref())
    }

    pub(crate) fn render_upload(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let focus = self.upload_form.focus;
        let title = self.upload_form.title.clone();
        let description = self.upload_form.description.clone();
        let auth_state = self.youtube_auth.clone();

        let mut card = div()
            .id("upload-card")
            .w(px(640.0))
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(BORDER))
            .rounded_md()
            .shadow_lg()
            // The card grows with the form, so cap it to the window and let the
            // body scroll instead of pushing the header and actions off-screen.
            .max_h(gpui::relative(0.92))
            .overflow_hidden()
            .text_color(rgb(TEXT))
            .on_click(cx.listener(|_this, _event, _window, cx| {
                cx.stop_propagation();
            }))
            .child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(TEXT))
                            .child("Upload to YouTube"),
                    )
                    .child(div().text_xs().text_color(rgb(MUTED)).child("Esc to close")),
            );

        // Everything between the header and the actions scrolls: the form is
        // taller than the window once a transfer panel, a failure, a playlist
        // list and the Done panel are on screen together.
        let mut body = div()
            .id("upload-body")
            .flex()
            .flex_col()
            .gap_2()
            .flex_1()
            .min_h(px(0.0))
            // `Overflow::Scroll` with a zero scrollbar width behaves like
            // `Hidden`, so the width is what makes the body scrollable at all.
            .scrollbar_width(px(6.0))
            .overflow_y_scroll();

        let mut details = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(widgets::section_label("Concat output"))
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(TEXT))
                    .child(output_name(self.concat_output.as_ref())),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child(output_size(self.concat_output.as_ref())),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child(cover_note(self.cover_path.as_ref())),
            );
        if self.cover_path.is_none() {
            // No cover yet: the Cover tab renders it from the same match
            // details, so that is where this button takes the editor.
            details = details.child(widgets::button_cx(
                cx,
                "Generate cover",
                "upload-generate-cover",
                |this, _event, cx| {
                    this.upload_generate_cover();
                    cx.notify();
                },
            ));
        }
        body = body.child(
            widgets::panel()
                .flex()
                .gap_2()
                .items_center()
                .child(thumbnail(self.cover_path.as_ref()))
                .child(details),
        );

        body = body.child(auth_panel(auth_state.as_ref(), cx));

        body = body
            .child(text_field(
                cx,
                UploadField::Title,
                "Title",
                &title,
                "Match title",
                px(32.0),
                focus == Some(UploadField::Title),
            ))
            .child(text_field(
                cx,
                UploadField::Description,
                "Description",
                &description,
                "Describe the match",
                px(96.0),
                focus == Some(UploadField::Description),
            ))
            .child(visibility_panel(&self.upload_form, cx))
            .child(playlist_panel(&self.playlists, cx));

        let upload_state = self.upload.clone();
        let running = upload_state
            .as_ref()
            .map(UploadState::is_running)
            .unwrap_or(false);
        let done = upload_state
            .as_ref()
            .map(|state| state.phase == UploadPhase::Done)
            .unwrap_or(false);
        // A recorded session outlives a quit, so the one action on offer is
        // Resume — Start would throw the bytes YouTube already has away.
        let resumable = upload_state
            .as_ref()
            .map(UploadState::can_resume)
            .unwrap_or(false);
        // A video that already exists has nothing left to transfer: its screen
        // offers Retry finalize instead, so Start must not send the file twice.
        let has_video = upload_state
            .as_ref()
            .map(|state| state.video_id.is_some())
            .unwrap_or(false);
        // Start needs a finished file, a working YouTube connection and no
        // transfer already in flight. Once the video is up and its details are
        // applied there is nothing left to start.
        let ready = self.concat_output.is_some()
            && matches!(auth_state, Some(AuthState::Connected { .. }))
            && !running
            && !done
            && !resumable
            && !has_video;
        if let Some(state) = upload_state.as_ref() {
            body = body.child(transfer_panel(state));
            if done {
                body = body.child(done_panel(state));
            }
            // One message, one recovery action: every failure carries the only
            // fix that helps (a finalize failure carries Retry finalize, a
            // restored mid-finalize record carries it too), and a resumable
            // session without a failure still offers Resume.
            if let Some(recovery) = state.recovery() {
                let label = recovery.label(resumable);
                body = body.child(widgets::button_cx(
                    cx,
                    label,
                    "upload-recovery",
                    move |this, _event, cx| {
                        this.apply_recovery(recovery, cx);
                        cx.notify();
                    },
                ));
            } else if resumable {
                body = body.child(widgets::button_cx(
                    cx,
                    "Resume upload",
                    "upload-resume",
                    |this, _event, cx| {
                        this.upload_resume(cx);
                        cx.notify();
                    },
                ));
            }
            if let Some(studio) = state.studio_url() {
                body = body.child(widgets::button_cx(
                    cx,
                    "Open in Studio",
                    "upload-open-studio",
                    move |_this, _event, cx| {
                        let url = studio.clone();
                        // `open` blocks; the click handler does not.
                        bg::run(
                            cx,
                            move || youtube::open_url(&url),
                            |_this, _result, _cx| {},
                        );
                    },
                ));
            }
        }

        card = card.child(body);

        let mut start = div()
            .id("upload-start")
            .flex_shrink_0()
            .h(px(36.0))
            .w_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(if ready { rgb(ACCENT) } else { rgb(PANEL_ALT) })
            .border_1()
            .border_color(rgb(BORDER))
            .rounded_sm()
            .text_color(rgb(if ready { 0xffffff } else { 0x5a616b }));
        if ready {
            // Only a ready button starts a transfer, so a stray click cannot
            // launch an upload that is going to fail on the missing token.
            start = start
                .cursor_pointer()
                .hover(|style| style.bg(rgb(ACCENT)))
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.upload_start(cx);
                    cx.notify();
                }));
        }

        card = card
            .child(start.child(if running {
                "Uploading…"
            } else {
                "Start upload"
            }))
            .child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child(if ready {
                        "The transfer starts right away; keep editing while it runs."
                    } else if running {
                        "Edits are applied once the transfer finishes."
                    } else {
                        "Sign in to YouTube and export the sequence to start an upload."
                    }),
            );

        // Cancel is a transfer action. Once the video exists there is nothing
        // left to cancel: the screen offers Retry finalize instead, and
        // cancelling there would throw an uploaded video away.
        if running && !has_video {
            card = card.child(widgets::button_cx(
                cx,
                "Cancel upload",
                "upload-cancel",
                |this, _event, cx| {
                    this.upload_cancel_now();
                    cx.notify();
                },
            ));
        }

        div()
            .id("upload-backdrop")
            .absolute()
            .top_0()
            .left_0()
            .w_full()
            .h_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(gpui::rgba(0x000000aa))
            .on_click(cx.listener(|this, _event, _window, cx| {
                this.close_upload();
                cx.notify();
            }))
            .child(card)
            .into_any_element()
    }
}

/// Where a channel-level problem gets fixed; `Recovery::FixChannel` opens it.
const STUDIO_URL: &str = "https://studio.youtube.com";

/// The YouTube connection row: sign in, waiting, connected, or the reason the
/// last attempt failed. Sits inside the upload card, above the metadata fields.
/// The playlist part of the screen: the channel's titles as chips, **No
/// playlist** as a first-class choice, and a Refresh that re-fetches the list.
/// Titles only: an id is never something the editor should have to read.
fn playlist_panel(picker: &PlaylistPicker, cx: &mut Context<CropPreview>) -> AnyElement {
    let mut chips = div().flex().flex_wrap().gap_1().child(playlist_chip(
        "No playlist".to_string(),
        matches!(picker.choice, PlaylistChoice::NoPlaylist),
        "upload-playlist-none".into(),
        PlaylistChoice::NoPlaylist,
        cx,
    ));
    for (index, playlist) in picker.playlists.iter().enumerate() {
        let selected = picker.choice == PlaylistChoice::Id(playlist.id.clone());
        chips = chips.child(playlist_chip(
            playlist.title.clone(),
            selected,
            ("upload-playlist", index).into(),
            PlaylistChoice::Id(playlist.id.clone()),
            cx,
        ));
    }

    widgets::panel()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(widgets::section_label("Playlist"))
                .child(widgets::button_cx(
                    cx,
                    "Refresh",
                    "upload-playlist-refresh",
                    |this, _event, cx| this.refresh_playlists(cx),
                )),
        )
        .child(chips)
        .child(
            div()
                .text_xs()
                .text_color(rgb(if picker.is_failed() {
                    ERROR_TEXT
                } else {
                    MUTED
                }))
                .child(picker.status_label()),
        )
        .child(widgets::stat_row("Selected", picker.label()))
        .into_any_element()
}

/// The visibility part of the screen: **Oculto** by default, `private` as the
/// other choice. There is no `public` chip because there is no `public` state
/// (spec: never publish from this screen); publishing stays a deliberate action
/// in Studio.
fn visibility_panel(form: &UploadForm, cx: &mut Context<CropPreview>) -> AnyElement {
    let mut chips = div().flex().flex_wrap().gap_1();
    for (index, visibility) in youtube::Visibility::ALL.into_iter().enumerate() {
        chips = chips.child(visibility_chip(
            visibility.label().to_string(),
            form.visibility == visibility,
            ("upload-visibility", index).into(),
            visibility,
            cx,
        ));
    }
    widgets::panel()
        .flex()
        .flex_col()
        .gap_1()
        .child(widgets::section_label("Visibility"))
        .child(chips)
        .child(
            div().text_xs().text_color(rgb(MUTED)).child(
                "Unlisted or private only. Publishing is a separate action in YouTube Studio.",
            ),
        )
        .into_any_element()
}

/// One selectable visibility. Same shape as a playlist chip, so the two pickers
/// read as the same kind of choice.
fn visibility_chip(
    label: String,
    selected: bool,
    id: gpui::ElementId,
    visibility: youtube::Visibility,
    cx: &mut Context<CropPreview>,
) -> AnyElement {
    div()
        .id(id)
        .px_2()
        .py_1()
        .bg(rgb(if selected { ACCENT } else { PANEL_ALT }))
        .border_1()
        .border_color(rgb(if selected { ACCENT } else { BORDER }))
        .rounded_sm()
        .text_xs()
        .text_color(rgb(if selected { 0xffffff } else { TEXT }))
        .cursor_pointer()
        .hover(|style| style.border_color(rgb(ACCENT)))
        .child(label)
        .on_click(cx.listener(move |this, _event, _window, cx| {
            this.upload_form.visibility = visibility;
            cx.notify();
        }))
        .into_any_element()
}

/// One selectable playlist. The selected chip is the accent colour, so the
/// choice reads at a glance and "No playlist" looks like what it is: a choice.
fn playlist_chip(
    label: String,
    selected: bool,
    id: gpui::ElementId,
    choice: PlaylistChoice,
    cx: &mut Context<CropPreview>,
) -> AnyElement {
    div()
        .id(id)
        .px_2()
        .py_1()
        .bg(rgb(if selected { ACCENT } else { PANEL_ALT }))
        .border_1()
        .border_color(rgb(if selected { ACCENT } else { BORDER }))
        .rounded_sm()
        .text_xs()
        .text_color(rgb(if selected { 0xffffff } else { TEXT }))
        .cursor_pointer()
        .hover(|style| style.border_color(rgb(ACCENT)))
        .child(label)
        .on_click(cx.listener(move |this, _event, _window, cx| {
            this.choose_playlist(choice.clone(), cx);
            cx.notify();
        }))
        .into_any_element()
}

fn auth_panel(state: Option<&AuthState>, cx: &mut Context<CropPreview>) -> AnyElement {
    let mut panel = widgets::panel()
        .flex()
        .flex_col()
        .gap_1()
        .child(widgets::section_label("YouTube"));

    match state {
        None | Some(AuthState::Disconnected) => {
            panel = panel
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(MUTED))
                        .child("Sign in with the Google account that owns the channel."),
                )
                .child(widgets::button_cx(
                    cx,
                    "Sign in to YouTube",
                    "youtube-sign-in",
                    |this, _event, cx| this.youtube_sign_in(cx),
                ));
        }
        Some(AuthState::Connecting) => {
            panel = panel.child(div().text_xs().text_color(rgb(MUTED)).child(
                "Waiting for the browser — finish the Google sign-in there and this row updates.",
            ));
        }
        Some(AuthState::Connected { channel }) => {
            panel = panel
                .child(widgets::stat_row("Channel", channel.clone()))
                .child(widgets::button_cx(
                    cx,
                    "Disconnect",
                    "youtube-disconnect",
                    |this, _event, cx| this.youtube_disconnect(cx),
                ));
        }
        Some(AuthState::Failed { message }) => {
            panel = panel
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(ERROR_TEXT))
                        .child(message.clone()),
                )
                .child(widgets::button_cx(
                    cx,
                    "Try signing in again",
                    "youtube-sign-in",
                    |this, _event, cx| this.youtube_sign_in(cx),
                ));
        }
    }

    panel.into_any_element()
}

/// The transfer block: bar, bytes, ETA and one plain-language line for the
/// current phase. Same visual rhythm as the export panel on Concat.
fn transfer_panel(state: &UploadState) -> AnyElement {
    let failed = state.phase == UploadPhase::Failed;
    // Nothing is on the wire in Idle (a cancel leaves the screen there), so the
    // numbers would only restate "nothing is happening".
    let transferring = state.phase != UploadPhase::Idle;
    let mut panel = widgets::panel()
        .flex()
        .flex_col()
        .gap_1()
        .child(widgets::section_label("Transfer"));
    if transferring {
        panel = panel
            .child(
                div()
                    .h(px(4.0))
                    .w_full()
                    .bg(rgb(PANEL_ALT))
                    .rounded_sm()
                    .child(
                        div()
                            .h(px(4.0))
                            .w(gpui::relative(state.percentage()))
                            .bg(rgb(ACCENT)),
                    ),
            )
            .child(widgets::stat_row(
                "Sent",
                format!(
                    "{} of {}",
                    format_size(state.bytes_sent),
                    format_size(state.bytes_total)
                ),
            ))
            .child(widgets::stat_row("Time left", format_eta(state.eta)));
    }
    panel
        .child(
            div()
                .text_xs()
                .text_color(rgb(if failed { ERROR_TEXT } else { MUTED }))
                .child(state.status_label()),
        )
        .children(
            state
                .notice
                .as_ref()
                .map(|notice| div().text_xs().text_color(rgb(MUTED)).child(notice.clone())),
        )
        .children(state.steps.iter().map(step_row))
        .into_any_element()
}

/// One finalize step: the mark says whether YouTube accepted it.
fn step_row(entry: &FinalizeStepState) -> AnyElement {
    let color = match entry.state {
        StepState::Failed => ERROR_TEXT,
        StepState::Applied => TEXT,
        StepState::Running => TEXT,
        StepState::Pending | StepState::Skipped => MUTED,
    };
    div()
        .flex()
        .items_center()
        .gap_2()
        .text_xs()
        .text_color(rgb(color))
        .child(div().w(px(12.0)).child(entry.state.mark()))
        .child(div().child(entry.step.label()))
        .into_any_element()
}

/// The Done block: the watch URL, the Studio URL and the local file, so the
/// editor never has to go looking for what they just uploaded.
fn done_panel(state: &UploadState) -> AnyElement {
    let mut panel = widgets::panel()
        .flex()
        .flex_col()
        .gap_1()
        .child(widgets::section_label("Uploaded"))
        .child(widgets::stat_row(
            "Visibility",
            state.visibility.label().to_string(),
        ));
    if let Some(url) = state.watch_url() {
        panel = panel.child(widgets::stat_row("Watch", url));
    }
    if let Some(url) = state.studio_url() {
        panel = panel.child(widgets::stat_row("Studio", url));
    }
    if let Some(path) = state.local_path.as_ref() {
        panel = panel.child(widgets::stat_row("File", path.display().to_string()));
    }
    panel.into_any_element()
}

/// Cover JPEG currently on disk, shown as the upload thumbnail.
fn thumbnail(cover: Option<&std::path::PathBuf>) -> AnyElement {
    let frame = div()
        .w(px(160.0))
        .h(px(90.0))
        .bg(rgb(BG))
        .border_1()
        .border_color(rgb(BORDER))
        .rounded_sm()
        .overflow_hidden()
        .flex()
        .items_center()
        .justify_center()
        .text_xs()
        .text_color(rgb(MUTED));
    match cover {
        Some(path) => frame.child(img(path.clone()).w(px(160.0)).h(px(90.0))),
        None => frame.child("No cover yet — generate one in the Cover tab."),
    }
    .into_any_element()
}

/// What the screen says about the thumbnail, whether or not there is one.
fn cover_note(cover: Option<&PathBuf>) -> &'static str {
    match cover {
        Some(_) => "Thumbnail: the cover from the Cover tab.",
        None => "No cover yet — generate one in the Cover tab.",
    }
}

fn output_name(output: Option<&std::path::PathBuf>) -> String {
    output
        .and_then(|path| path.file_name())
        .and_then(|name| name.to_str())
        .map(|name| name.to_string())
        .unwrap_or_else(|| "No finished export".into())
}

fn output_size(output: Option<&std::path::PathBuf>) -> String {
    output
        .and_then(|path| file_size(path))
        .map(format_size)
        .unwrap_or_else(|| "—".into())
}

/// A clickable text box. Multi-line text is rendered line by line with a block
/// caret on the last line, so the editor can see where typing lands.
fn text_field(
    cx: &mut Context<CropPreview>,
    which: UploadField,
    label: &'static str,
    text: &str,
    placeholder: &'static str,
    height: gpui::Pixels,
    focused: bool,
) -> AnyElement {
    let mut lines = text
        .split('\n')
        .map(|line| line.to_string())
        .collect::<Vec<_>>();
    if let Some(last) = lines.last_mut() {
        if focused {
            last.push('▌');
        }
    }
    let empty = text.is_empty();
    let mut boxed = div()
        .h(height)
        .w_full()
        .px_2()
        .py_1()
        .bg(rgb(BG))
        .border_1()
        .border_color(rgb(if focused { ACCENT } else { BORDER }))
        .rounded_sm()
        .overflow_hidden()
        .flex()
        .flex_col()
        .cursor_text();
    if empty && !focused {
        boxed = boxed.text_color(rgb(MUTED)).child(placeholder);
    } else {
        for line in lines {
            boxed = boxed.child(div().text_sm().text_color(rgb(TEXT)).child(line));
        }
    }
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(widgets::section_label(label))
        .child(boxed.on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _event, _window, cx| {
                this.upload_form.focus = Some(which);
                cx.notify();
            }),
        ))
        .into_any_element()
}
