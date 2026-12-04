use std::path::Path;
use std::time::{Duration, Instant};

use gpui::{div, img, prelude::*, px, rgb, AnyElement, Context, MouseButton};

use crate::app::CropPreview;
use crate::bg;
use crate::model::*;
use crate::widgets;
use crate::youtube::{self, AuthState};

/// Which upload field owns the keyboard.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum UploadField {
    Title,
    Description,
}

/// Text state for the upload screen.
///
/// Plain data with plain methods: the editing rules are testable without a
/// window, and tickets 02-06 can hang the transfer state next to it.
#[derive(Clone, Default)]
pub(crate) struct UploadForm {
    pub(crate) title: String,
    pub(crate) description: String,
    pub(crate) focus: Option<UploadField>,
}

/// Human-readable file size: `48.3 MB` below a gigabyte, `1.42 GB` above.
pub(crate) fn format_size(bytes: u64) -> String {
    const MB: f64 = 1_000_000.0;
    const GB: f64 = 1_000_000_000.0;
    let bytes = bytes as f64;
    if bytes >= GB {
        format!("{:.2} GB", bytes / GB)
    } else {
        format!("{:.1} MB", bytes / MB)
    }
}

/// Size of a finished concat, or `None` when the file vanished between the
/// export and opening the screen.
pub(crate) fn file_size(path: &Path) -> Option<u64> {
    std::fs::metadata(path).ok().map(|meta| meta.len())
}

/// YouTube title pre-filled from the match details the Cover tab already holds.
pub(crate) fn suggest_title(
    home: &str,
    away: &str,
    home_score: u32,
    away_score: u32,
    matchday: u32,
    competition: char,
) -> String {
    format!(
        "{home} {home_score}-{away_score} {away} · J{matchday} · {}",
        competition_label(competition)
    )
}

/// Editable description skeleton built from the same match details.
pub(crate) fn suggest_description(
    home: &str,
    away: &str,
    home_score: u32,
    away_score: u32,
    matchday: u32,
    date: &str,
    competition: char,
) -> String {
    format!(
        "{home} {home_score}-{away_score} {away}\nJornada {matchday} · {} · {date}",
        competition_label(competition)
    )
}

/// `m` / `f` on the Cover tab mean the men's / women's competition.
pub(crate) fn competition_label(competition: char) -> &'static str {
    if competition == 'f' {
        "Femenina"
    } else {
        "Masculina"
    }
}

impl UploadForm {
    /// Pre-fill from the cover details, but never overwrite what the editor
    /// already typed (reopening the screen keeps their edits).
    pub(crate) fn prefill(&mut self, title: String, description: String) {
        if self.title.is_empty() {
            self.title = title;
        }
        if self.description.is_empty() {
            self.description = description;
        }
    }

    /// Apply one keystroke to the focused field. Returns whether anything
    /// changed. `escape` is handled by the caller, which owns the overlay.
    pub(crate) fn type_keystroke(&mut self, key: &str, text: Option<&str>) -> bool {
        let Some(field) = self.focus else {
            return false;
        };
        match key {
            "backspace" | "delete" => match self.buffer_mut(field).pop() {
                Some(_) => true,
                None => false,
            },
            "enter" | "return" | "tab" => match field {
                // A title is one line: Enter moves on to the description.
                UploadField::Title => {
                    self.focus = Some(UploadField::Description);
                    true
                }
                UploadField::Description => {
                    self.buffer_mut(field).push('\n');
                    true
                }
            },
            _ => {
                let Some(text) = text else {
                    return false;
                };
                let mut changed = false;
                for ch in text.chars() {
                    // Control characters (arrows, function keys) are not text.
                    if ch.is_control() || (field == UploadField::Title && ch == '\n') {
                        continue;
                    }
                    self.buffer_mut(field).push(ch);
                    changed = true;
                }
                changed
            }
        }
    }

    fn buffer_mut(&mut self, field: UploadField) -> &mut String {
        match field {
            UploadField::Title => &mut self.title,
            UploadField::Description => &mut self.description,
        }
    }
}

// ---------------------------------------------------------------------------
// Transfer state
// ---------------------------------------------------------------------------

/// Where a transfer is in its life.
///
/// `Finalizing` is deliberately where ticket 03 stops: the bytes are up and
/// the video id exists, which is exactly the hand-off ticket 04 needs for
/// `videos.update`, `thumbnails.set` and `playlistItems.insert`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) enum UploadPhase {
    #[default]
    Idle,
    Starting,
    Uploading,
    Finalizing,
    Failed,
    Cancelled,
}

/// Everything the upload screen shows about a transfer. Snapshots of this are
/// published from the worker through `bg::run_streaming` and applied on the UI
/// thread, exactly like `ExportState`.
#[derive(Clone, Debug, Default)]
pub(crate) struct UploadState {
    pub(crate) phase: UploadPhase,
    pub(crate) bytes_sent: u64,
    pub(crate) bytes_total: u64,
    /// Smoothed time left; `None` until two snapshots have arrived.
    pub(crate) eta: Option<Duration>,
    pub(crate) video_id: Option<String>,
    pub(crate) error: Option<String>,
    /// The resumable session URI. Ticket 06 persists it (and [`Self::resume_offset`])
    /// so a restart can continue the same session instead of restarting.
    pub(crate) session_uri: Option<String>,
}

impl UploadState {
    /// Idle → Starting, with the size of the file about to move.
    pub(crate) fn starting(bytes_total: u64) -> Self {
        Self {
            phase: UploadPhase::Starting,
            bytes_total,
            ..Default::default()
        }
    }

    /// Remember the session URI the initiation call returned.
    pub(crate) fn session(&mut self, uri: String) {
        self.session_uri = Some(uri);
    }

    /// Record bytes on the wire. The first snapshot leaves `Starting`; later
    /// ones just move the numbers. Ignored once the transfer is over, so a
    /// straggler cannot undo a cancel.
    pub(crate) fn progress(&mut self, bytes_sent: u64, eta: Option<Duration>) -> bool {
        if !matches!(self.phase, UploadPhase::Starting | UploadPhase::Uploading) {
            return false;
        }
        self.phase = UploadPhase::Uploading;
        self.bytes_sent = if self.bytes_total > 0 {
            bytes_sent.min(self.bytes_total)
        } else {
            bytes_sent
        };
        self.eta = eta;
        true
    }

    /// Uploading → Finalizing with the id YouTube minted at `201 Created`.
    pub(crate) fn finalize(&mut self, video_id: String) {
        self.phase = UploadPhase::Finalizing;
        self.video_id = Some(video_id);
        self.bytes_sent = self.bytes_total;
        self.eta = None;
        self.error = None;
    }

    /// → Failed. The bytes already sent are kept: ticket 06 retries from them.
    pub(crate) fn fail(&mut self, message: String) {
        self.phase = UploadPhase::Failed;
        self.error = Some(message);
        self.eta = None;
    }

    /// → Cancelled. The local file stays and the session is forgotten, so the
    /// screen is left with no orphaned transfer to resume by accident.
    pub(crate) fn cancel(&mut self) {
        self.phase = UploadPhase::Cancelled;
        self.eta = None;
        self.session_uri = None;
        self.error = None;
    }

    /// Whether a transfer is still in flight (Start is disabled, Cancel is shown).
    pub(crate) fn is_running(&self) -> bool {
        matches!(
            self.phase,
            UploadPhase::Starting | UploadPhase::Uploading | UploadPhase::Finalizing
        )
    }

    /// Transferred share, `0.0..=1.0`, for the bar.
    pub(crate) fn percentage(&self) -> f32 {
        if self.bytes_total == 0 {
            return 0.0;
        }
        (self.bytes_sent as f32 / self.bytes_total as f32).clamp(0.0, 1.0)
    }

    /// Bytes YouTube has accepted. Ticket 06 resumes the session from here;
    /// unused until then, tagged the same way as the other forward seams.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn resume_offset(&self) -> u64 {
        self.bytes_sent
    }

    /// One line under the bar: the phase, and for a transfer the numbers.
    pub(crate) fn status_label(&self) -> String {
        match self.phase {
            UploadPhase::Idle => "Ready when you are.".into(),
            UploadPhase::Starting => "Starting the upload…".into(),
            UploadPhase::Uploading => format!(
                "{:.0}% · {} of {} · {}",
                self.percentage() * 100.0,
                format_size(self.bytes_sent),
                format_size(self.bytes_total),
                format_eta(self.eta),
            ),
            UploadPhase::Finalizing => "The file is up. Applying the details…".into(),
            UploadPhase::Failed => self
                .error
                .clone()
                .unwrap_or_else(|| "The upload failed.".into()),
            UploadPhase::Cancelled => "Cancelled. The file is still on disk.".into(),
        }
    }
}

/// `4 min 20 s left`, `38 s left`, or `estimating…` before the first sample.
pub(crate) fn format_eta(eta: Option<Duration>) -> String {
    let Some(eta) = eta else {
        return "estimating…".into();
    };
    let seconds = eta.as_secs();
    if seconds < 60 {
        format!("{seconds} s left")
    } else {
        format!("{} min {} s left", seconds / 60, seconds % 60)
    }
}

/// Weight of the newest observation in the smoothed rate.
const RATE_SMOOTHING: f64 = 0.3;

/// Bytes-per-second moving average, used for the ETA.
///
/// The caller supplies the clock instead of reading one, so the arithmetic is
/// testable to the second. A single sample cannot know a rate: the first two
/// snapshots establish one.
#[derive(Clone, Debug, Default)]
pub(crate) struct RateMeter {
    last_bytes: u64,
    last_at: Duration,
    bytes_per_second: f64,
}

impl RateMeter {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Feed one observation of `bytes_sent` at `at` (time since the transfer
    /// began) and get the remaining time, if a rate is known yet.
    pub(crate) fn sample(
        &mut self,
        bytes_sent: u64,
        at: Duration,
        bytes_total: u64,
    ) -> Option<Duration> {
        let moved = bytes_sent.saturating_sub(self.last_bytes) as f64;
        let elapsed = at.saturating_sub(self.last_at).as_secs_f64();
        self.last_bytes = bytes_sent;
        self.last_at = at;
        if moved > 0.0 && elapsed > 0.0 {
            let instant = moved / elapsed;
            self.bytes_per_second = if self.bytes_per_second > 0.0 {
                RATE_SMOOTHING * instant + (1.0 - RATE_SMOOTHING) * self.bytes_per_second
            } else {
                instant
            };
        }
        if self.bytes_per_second <= 0.0 {
            return None;
        }
        let remaining = bytes_total.saturating_sub(bytes_sent) as f64;
        Some(Duration::from_secs_f64(remaining / self.bytes_per_second))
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
    /// Everything network-bound (category cache, session initiation, the byte
    /// transfer) happens inside `bg::run_streaming`, which hands snapshots of
    /// [`UploadState`] back to this thread. Nothing here touches the network,
    /// so the window keeps painting and the fields keep accepting keystrokes
    /// for the whole upload.
    pub(crate) fn upload_start(&mut self, cx: &mut Context<Self>) {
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
        let Some(total) = file_size(&path) else {
            let mut state = UploadState::starting(0);
            state.fail(format!(
                "{} is no longer on disk, so there is nothing to upload.",
                path.display()
            ));
            self.upload = Some(state);
            cx.notify();
            return;
        };

        // A fresh flag per attempt: a cancel cannot leak into the next upload.
        let cancel = youtube::cancel_flag();
        self.upload_cancel = cancel.clone();
        let title = self.upload_form.title.trim().to_string();
        let description = self.upload_form.description.clone();
        let auth = self.youtube.clone();
        self.upload = Some(UploadState::starting(total));

        bg::run_streaming(
            cx,
            move |report| {
                let mut state = UploadState::starting(total);
                report(state.clone());
                let mut meter = RateMeter::new();
                let started = Instant::now();

                let result = {
                    let mut session = youtube::lock(&auth);
                    // One unit, once per install: cached under Application
                    // Support, and a failure falls back to Sports.
                    let category_id =
                        youtube::resolve_category_id(&mut session, &youtube::category_cache_path());
                    let metadata = youtube::UploadMetadata {
                        title,
                        description,
                        category_id,
                    };
                    let mut publish = |event: youtube::UploadEvent| match event {
                        youtube::UploadEvent::Session(uri) => {
                            state.session(uri);
                            report(state.clone());
                        }
                        youtube::UploadEvent::Progress { sent, total } => {
                            let eta = meter.sample(sent, started.elapsed(), total);
                            state.progress(sent, eta);
                            report(state.clone());
                        }
                    };
                    youtube::upload_video(&mut session, &path, &metadata, &cancel, &mut publish)
                };

                match result {
                    Ok(outcome) => state.finalize(outcome.video_id),
                    Err(youtube::YoutubeError::Cancelled) => state.cancel(),
                    Err(error) => state.fail(error.message()),
                }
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
        }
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
            .text_color(rgb(TEXT))
            .on_click(cx.listener(|_this, _event, _window, cx| {
                cx.stop_propagation();
            }))
            .child(
                div()
                    .flex()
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

        card = card.child(
            widgets::panel()
                .flex()
                .gap_2()
                .items_center()
                .child(thumbnail(self.cover_path.as_ref()))
                .child(
                    div()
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
                        ),
                ),
        );

        card = card.child(auth_panel(auth_state.as_ref(), cx));

        card = card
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
            .child(
                widgets::panel()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(widgets::stat_row("Playlist", "—".into()))
                    .child(widgets::stat_row("Visibility", "Oculto (unlisted)".into()))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child("Playlists load once the upload steps land."),
                    ),
            );

        let upload_state = self.upload.clone();
        let running = upload_state
            .as_ref()
            .map(UploadState::is_running)
            .unwrap_or(false);
        // Start needs a finished file, a working YouTube connection and no
        // transfer already in flight.
        let ready = self.concat_output.is_some()
            && matches!(auth_state, Some(AuthState::Connected { .. }))
            && !running;
        if let Some(state) = upload_state.as_ref() {
            card = card.child(transfer_panel(state));
        }

        let mut start = div()
            .id("upload-start")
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
                .hover(|style| style.bg(rgb(0x2f74e0)))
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
            .child(div().text_xs().text_color(rgb(MUTED)).child(if ready {
                "The transfer starts right away; keep editing while it runs."
            } else if running {
                "Edits are applied once the transfer finishes."
            } else {
                "Sign in to YouTube and export the sequence to start an upload."
            }));

        if running {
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

/// Plain-language errors read in red, everything else in the muted grey.
const ERROR_TEXT: u32 = 0xf87171;

/// The YouTube connection row: sign in, waiting, connected, or the reason the
/// last attempt failed. Sits inside the upload card, above the metadata fields.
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
    widgets::panel()
        .flex()
        .flex_col()
        .gap_1()
        .child(widgets::section_label("Transfer"))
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
        .child(widgets::stat_row("Time left", format_eta(state.eta)))
        .child(
            div()
                .text_xs()
                .text_color(rgb(if failed { ERROR_TEXT } else { MUTED }))
                .child(state.status_label()),
        )
        .into_any_element()
}

/// Cover JPEG currently on disk, shown as the upload thumbnail.
fn thumbnail(cover: Option<&std::path::PathBuf>) -> AnyElement {
    let frame = div()
        .w(px(160.0))
        .h(px(90.0))
        .bg(rgb(0x070809))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_read_in_megabytes_below_a_gigabyte() {
        assert_eq!(format_size(0), "0.0 MB");
        assert_eq!(format_size(48_300_000), "48.3 MB");
        assert_eq!(format_size(999_000_000), "999.0 MB");
    }

    #[test]
    fn sizes_read_in_gigabytes_from_one_gigabyte() {
        assert_eq!(format_size(1_000_000_000), "1.00 GB");
        assert_eq!(format_size(2_412_500_000), "2.41 GB");
    }

    #[test]
    fn title_follows_the_match_line() {
        assert_eq!(
            suggest_title("Palencia", "León", 2, 1, 5, 'm'),
            "Palencia 2-1 León · J5 · Masculina"
        );
        assert_eq!(
            suggest_title("A", "B", 0, 0, 1, 'f'),
            "A 0-0 B · J1 · Femenina"
        );
    }

    #[test]
    fn description_is_a_multiline_match_skeleton() {
        assert_eq!(
            suggest_description("Palencia", "León", 2, 1, 5, "12/04/2026", 'f'),
            "Palencia 2-1 León\nJornada 5 · Femenina · 12/04/2026"
        );
    }

    #[test]
    fn prefill_fills_empty_fields_only() {
        let mut form = UploadForm::default();
        form.prefill("Title".into(), "Desc".into());
        assert_eq!(form.title, "Title");
        assert_eq!(form.description, "Desc");

        form.title = "Edited".into();
        form.prefill("Suggested".into(), "Other".into());
        assert_eq!(form.title, "Edited");
        assert_eq!(form.description, "Desc");
    }

    #[test]
    fn typing_appends_to_the_focused_field() {
        let mut form = UploadForm {
            focus: Some(UploadField::Title),
            ..Default::default()
        };
        assert!(form.type_keystroke("a", Some("a")));
        assert!(form.type_keystroke("b", Some("b")));
        assert_eq!(form.title, "ab");
        assert_eq!(form.description, "");
    }

    #[test]
    fn unfocused_form_ignores_text() {
        let mut form = UploadForm::default();
        assert!(!form.type_keystroke("a", Some("a")));
        assert_eq!(form.title, "");
    }

    #[test]
    fn backspace_removes_the_last_character() {
        let mut form = UploadForm {
            title: "León".into(),
            focus: Some(UploadField::Title),
            ..Default::default()
        };
        assert!(form.type_keystroke("backspace", None));
        assert_eq!(form.title, "Leó");
        // `pop` is char-wise, so a two-byte `ó` goes in one press.
        for expected in ["Le", "L", ""] {
            assert!(form.type_keystroke("backspace", None));
            assert_eq!(form.title, expected);
        }
        assert!(!form.type_keystroke("backspace", None));
    }

    #[test]
    fn enter_moves_from_title_to_description_then_inserts_newlines() {
        let mut form = UploadForm {
            title: "Title".into(),
            focus: Some(UploadField::Title),
            ..Default::default()
        };
        assert!(form.type_keystroke("enter", None));
        assert_eq!(form.focus, Some(UploadField::Description));

        form.type_keystroke("a", Some("a"));
        form.type_keystroke("enter", None);
        form.type_keystroke("b", Some("b"));
        assert_eq!(form.description, "a\nb");
        assert_eq!(form.title, "Title");
    }

    #[test]
    fn control_characters_are_not_text() {
        let mut form = UploadForm {
            focus: Some(UploadField::Description),
            ..Default::default()
        };
        assert!(!form.type_keystroke("left", Some("\u{1b}")));
        assert_eq!(form.description, "");
        assert!(form.type_keystroke("é", Some("é")));
        assert_eq!(form.description, "é");
    }

    // ---- transfer state (ticket 03) --------------------------------------

    #[test]
    fn a_transfer_moves_from_starting_through_uploading_to_finalizing() {
        let mut state = UploadState::starting(1_000);
        assert_eq!(state.phase, UploadPhase::Starting);
        assert_eq!(state.bytes_total, 1_000);
        assert!(state.is_running());

        state.session("https://upload.example/abc".into());
        assert_eq!(state.phase, UploadPhase::Starting);
        assert_eq!(
            state.session_uri.as_deref(),
            Some("https://upload.example/abc")
        );

        assert!(state.progress(400, Some(Duration::from_secs(6))));
        assert_eq!(state.phase, UploadPhase::Uploading);
        assert_eq!(state.bytes_sent, 400);
        assert_eq!(state.eta, Some(Duration::from_secs(6)));

        state.finalize("vid-1".into());
        assert_eq!(state.phase, UploadPhase::Finalizing);
        assert_eq!(state.video_id.as_deref(), Some("vid-1"));
        assert_eq!(state.bytes_sent, 1_000);
        assert!(state.eta.is_none());
        // Still "running": ticket 04's finalize step owns this phase.
        assert!(state.is_running());
    }

    #[test]
    fn later_progress_never_rewinds_a_finished_transfer() {
        let mut state = UploadState::starting(1_000);
        state.finalize("vid-1".into());
        assert!(!state.progress(10, None));
        assert_eq!(state.bytes_sent, 1_000);

        let mut cancelled = UploadState::starting(1_000);
        cancelled.cancel();
        assert!(!cancelled.progress(10, None));
        assert_eq!(cancelled.phase, UploadPhase::Cancelled);
    }

    #[test]
    fn percentage_is_bytes_sent_over_bytes_total() {
        let mut state = UploadState::starting(2_000);
        assert_eq!(state.percentage(), 0.0);
        state.progress(500, None);
        assert_eq!(state.percentage(), 0.25);
        state.progress(2_000, None);
        assert_eq!(state.percentage(), 1.0);

        // A snapshot beyond the file size cannot overfill the bar.
        state.progress(9_000, None);
        assert_eq!(state.bytes_sent, 2_000);
        assert_eq!(state.percentage(), 1.0);

        // An unknown size never divides by zero.
        assert_eq!(UploadState::default().percentage(), 0.0);
    }

    #[test]
    fn the_status_line_reads_the_phase_and_the_numbers() {
        let mut state = UploadState::starting(10_000_000);
        assert_eq!(state.status_label(), "Starting the upload…");

        state.progress(5_000_000, Some(Duration::from_secs(80)));
        assert_eq!(
            state.status_label(),
            "50% · 5.0 MB of 10.0 MB · 1 min 20 s left"
        );

        state.fail("quota exceeded".into());
        assert_eq!(state.status_label(), "quota exceeded");
        assert!(!state.is_running());

        state.cancel();
        assert_eq!(
            state.status_label(),
            "Cancelled. The file is still on disk."
        );
    }

    #[test]
    fn cancelling_forgets_the_session_but_keeps_the_bytes_it_managed() {
        let mut state = UploadState::starting(1_000);
        state.session("https://upload.example/abc".into());
        state.progress(300, Some(Duration::from_secs(3)));
        state.cancel();

        assert_eq!(state.phase, UploadPhase::Cancelled);
        assert!(!state.is_running());
        assert!(state.session_uri.is_none());
        assert!(state.eta.is_none());
        assert_eq!(state.resume_offset(), 300);
    }

    #[test]
    fn a_failure_keeps_the_session_and_the_bytes_already_sent() {
        let mut state = UploadState::starting(1_000);
        state.session("https://upload.example/abc".into());
        state.progress(700, None);
        state.fail("Could not reach YouTube".into());

        assert_eq!(state.phase, UploadPhase::Failed);
        assert!(!state.is_running());
        // Ticket 06 resumes this session three bytes from where it stopped.
        assert_eq!(
            state.session_uri.as_deref(),
            Some("https://upload.example/abc")
        );
        assert_eq!(state.resume_offset(), 700);
        assert_eq!(state.error.as_deref(), Some("Could not reach YouTube"));
    }

    #[test]
    fn the_eta_is_unknown_until_a_rate_is_known() {
        let mut meter = RateMeter::new();
        assert_eq!(meter.sample(0, Duration::ZERO, 10_000_000), None);
        // A snapshot that moved no bytes teaches nothing.
        assert_eq!(meter.sample(0, Duration::from_secs(1), 10_000_000), None);
    }

    #[test]
    fn the_eta_follows_the_smoothed_rate() {
        let total = 10_000_000;
        let mut meter = RateMeter::new();
        meter.sample(0, Duration::ZERO, total);

        // 2 MB in 2 s → 1 MB/s, 8 MB to go.
        let eta = meter.sample(2_000_000, Duration::from_secs(2), total);
        assert_eq!(eta.map(|eta| eta.as_secs()), Some(8));

        // Steady rate: unchanged estimate, 6 MB to go.
        let eta = meter.sample(4_000_000, Duration::from_secs(4), total);
        assert_eq!(eta.map(|eta| eta.as_secs()), Some(6));

        // A slow second: 0.5 MB/s blended 30/70 with 1 MB/s → 0.85 MB/s, so
        // 5.5 MB left reads as about 6 s, not the 11 s a raw sample would say.
        let eta = meter.sample(4_500_000, Duration::from_secs(5), total);
        assert_eq!(eta.map(|eta| eta.as_secs()), Some(6));
    }

    #[test]
    fn the_eta_reads_in_seconds_below_a_minute_and_minutes_above() {
        assert_eq!(format_eta(None), "estimating…");
        assert_eq!(format_eta(Some(Duration::from_secs(38))), "38 s left");
        assert_eq!(
            format_eta(Some(Duration::from_secs(260))),
            "4 min 20 s left"
        );
    }
}
