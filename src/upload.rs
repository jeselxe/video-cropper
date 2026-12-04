use std::path::{Path, PathBuf};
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
// Playlist picker (ticket 05)
// ---------------------------------------------------------------------------

/// Where the picker remembers the editor's last choice, so reopening the screen
/// preselects it.
pub(crate) const PLAYLIST_CHOICE_FILE: &str = "youtube-playlist-choice.json";

/// `~/Library/Application Support/Video Cropper/youtube-playlist-choice.json`.
pub(crate) fn playlist_choice_path() -> PathBuf {
    youtube::support_dir().join(PLAYLIST_CHOICE_FILE)
}

/// The editor's playlist choice.
///
/// `NoPlaylist` is a real choice, not the absence of one: picking it is sticky,
/// and it skips `playlistItems.insert` rather than filing the video somewhere
/// the editor did not ask for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum PlaylistChoice {
    #[default]
    NoPlaylist,
    Id(String),
}

impl PlaylistChoice {
    /// What the row reads. Titles for playlists, a sentence for "none".
    pub(crate) fn label(&self, picker: &PlaylistPicker) -> String {
        match self {
            PlaylistChoice::NoPlaylist => "No playlist".to_string(),
            PlaylistChoice::Id(id) => picker
                .playlists
                .iter()
                .find(|playlist| &playlist.id == id)
                .map(|playlist| playlist.title.clone())
                // A remembered playlist that a Refresh removed still shows
                // something the editor can recognise, never a raw id.
                .unwrap_or_else(|| "Playlist no longer on this channel".to_string()),
        }
    }
}

/// Read the remembered choice. `None` means nothing was ever chosen (a fresh
/// install), which is distinct from a remembered **No playlist**.
pub(crate) fn read_playlist_choice(path: &Path) -> Option<PlaylistChoice> {
    let text = std::fs::read_to_string(path).ok()?;
    let json: serde_json::Value = serde_json::from_str(&text).ok()?;
    // A file without the key never recorded a choice; an explicit `null` records
    // "No playlist".
    let value = json.get("playlistId")?;
    match value.as_str().map(str::trim) {
        Some(id) if !id.is_empty() => Some(PlaylistChoice::Id(id.to_string())),
        _ => Some(PlaylistChoice::NoPlaylist),
    }
}

/// Remember the choice. A failure costs one preselection next launch, so it
/// never fails the screen.
pub(crate) fn write_playlist_choice(path: &Path, choice: Option<&PlaylistChoice>) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let body = match choice {
        Some(PlaylistChoice::Id(id)) => serde_json::json!({ "playlistId": id }),
        Some(PlaylistChoice::NoPlaylist) | None => serde_json::json!({ "playlistId": null }),
    };
    let _ = std::fs::write(path, body.to_string());
}

/// How the picker's list stands, so the panel can say "loading", show titles, or
/// show the reason the last Refresh failed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum PlaylistStatus {
    /// Nothing has been loaded yet.
    #[default]
    Idle,
    Loading,
    /// The titles are on screen; `error` is set when the network failed and the
    /// cache answered instead.
    Ready {
        error: Option<String>,
    },
    /// Nothing to show, and why.
    Failed {
        message: String,
    },
}

/// The playlist part of the upload screen: the options, the choice, and the
/// state of the last load. Plain data, so the selection rules are testable
/// without a window.
#[derive(Clone, Debug, Default)]
pub(crate) struct PlaylistPicker {
    pub(crate) playlists: Vec<youtube::Playlist>,
    pub(crate) choice: PlaylistChoice,
    pub(crate) status: PlaylistStatus,
    /// Whether the editor (or a remembered choice) has decided. A load never
    /// overrides a decision, which is what makes "No playlist" sticky.
    decided: bool,
    /// A remembered playlist was in no list this load returned.
    stale_choice: bool,
}

impl PlaylistPicker {
    /// Take a load, and preselect: the current choice when it still exists,
    /// otherwise the remembered one, otherwise "No playlist".
    ///
    /// A remembered playlist that the new list does not contain is gone, so the
    /// picker falls back to "No playlist" — and says so, because a silent swap
    /// is how a video ends up in no playlist at all.
    pub(crate) fn apply_load(
        &mut self,
        load: youtube::PlaylistLoad,
        remembered: Option<PlaylistChoice>,
    ) {
        self.playlists = load.playlists;
        let remembered = remembered.unwrap_or_default();
        self.stale_choice = false;
        if self.decided && self.contains(&self.choice) {
            // The editor's choice survives a Refresh.
        } else if self.contains(&remembered) {
            self.choice = remembered;
            self.decided = true;
        } else {
            self.stale_choice = matches!(remembered, PlaylistChoice::Id(_));
            self.choice = PlaylistChoice::NoPlaylist;
            self.decided = true;
        }
        self.status = match (&self.playlists.is_empty(), load.error) {
            (true, Some(message)) => PlaylistStatus::Failed { message },
            (_, error) => PlaylistStatus::Ready { error },
        };
    }

    fn contains(&self, choice: &PlaylistChoice) -> bool {
        match choice {
            PlaylistChoice::NoPlaylist => true,
            PlaylistChoice::Id(id) => self.playlists.iter().any(|playlist| &playlist.id == id),
        }
    }

    /// Pick a playlist, or "No playlist". Returns whether anything changed.
    pub(crate) fn choose(&mut self, choice: PlaylistChoice) -> bool {
        if self.choice == choice && self.decided {
            return false;
        }
        self.choice = choice;
        self.decided = true;
        self.stale_choice = false;
        true
    }

    /// The id `playlistItems.insert` needs; `None` skips the step.
    pub(crate) fn playlist_id(&self) -> Option<String> {
        match &self.choice {
            PlaylistChoice::NoPlaylist => None,
            PlaylistChoice::Id(id) => Some(id.clone()),
        }
    }

    /// What the row reads: a title, or "No playlist". Never an id.
    pub(crate) fn label(&self) -> String {
        self.choice.label(self)
    }

    /// The sentence under the picker: the load status, the reason the last
    /// Refresh failed, or why the choice changed.
    pub(crate) fn status_label(&self) -> String {
        let stale = "The playlist chosen last time is no longer on this channel, so \
                     \"No playlist\" is selected.";
        match &self.status {
            PlaylistStatus::Idle => "Playlists load when the screen opens.".to_string(),
            PlaylistStatus::Loading => "Loading playlists…".to_string(),
            PlaylistStatus::Ready { error: None } if self.stale_choice => stale.to_string(),
            PlaylistStatus::Ready { error: None } => {
                if self.playlists.is_empty() {
                    "This channel has no playlists yet.".to_string()
                } else {
                    format!(
                        "{} {} loaded.",
                        self.playlists.len(),
                        if self.playlists.len() == 1 {
                            "playlist"
                        } else {
                            "playlists"
                        }
                    )
                }
            }
            PlaylistStatus::Ready { error: Some(error) } => {
                format!("Showing the saved list. The last refresh failed: {error}")
            }
            PlaylistStatus::Failed { message } => {
                format!("The playlists could not be loaded: {message} Press Refresh to try again.")
            }
        }
    }

    /// Whether the line needs the error colour: a failed load, a failed refresh
    /// or a choice that is no longer on the channel.
    pub(crate) fn is_failed(&self) -> bool {
        self.stale_choice
            || matches!(
                self.status,
                PlaylistStatus::Failed { .. } | PlaylistStatus::Ready { error: Some(_) }
            )
    }
}

// ---------------------------------------------------------------------------
// Transfer state
// ---------------------------------------------------------------------------

/// Where a transfer is in its life.
///
/// `Finalizing` is where the bytes are up and the video id exists; ticket 04's
/// `videos.update`/`thumbnails.set` then walk the per-step checklist and end
/// in `Done` (or in `Failed` with one step to retry).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) enum UploadPhase {
    #[default]
    Idle,
    Starting,
    Uploading,
    Finalizing,
    /// The video exists, its details are applied and nothing else is pending.
    Done,
    Failed,
    Cancelled,
}

/// How one finalize step stands, for the per-step status lines.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum StepState {
    Pending,
    Running,
    Applied,
    Failed,
    Skipped,
}

impl StepState {
    /// The mark in front of the step label.
    pub(crate) fn mark(self) -> &'static str {
        match self {
            StepState::Pending => "·",
            StepState::Running => "…",
            StepState::Applied => "✓",
            StepState::Failed => "✕",
            StepState::Skipped => "—",
        }
    }
}

/// One line of the finalize checklist: which step, and where it stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FinalizeStepState {
    pub(crate) step: youtube::FinalizeStep,
    pub(crate) state: StepState,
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
    /// The finished file, shown in the Done state.
    pub(crate) local_path: Option<PathBuf>,
    /// The `categoryId` the insert used; `videos.update` has to repeat it.
    pub(crate) category_id: Option<String>,
    /// The finalize checklist, in [`youtube::FINALIZE_ORDER`] order.
    pub(crate) steps: Vec<FinalizeStepState>,
    /// The step whose retry the screen offers; `None` when nothing failed.
    pub(crate) failed_step: Option<youtube::FinalizeStep>,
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
    /// The checklist starts all-pending, in the order the steps run.
    pub(crate) fn finalize(&mut self, video_id: String) {
        self.phase = UploadPhase::Finalizing;
        self.video_id = Some(video_id);
        self.bytes_sent = self.bytes_total;
        self.eta = None;
        self.error = None;
        self.steps = youtube::FINALIZE_ORDER
            .iter()
            .map(|step| FinalizeStepState {
                step: *step,
                state: StepState::Pending,
            })
            .collect();
    }

    /// Apply one finalize event to the checklist. The phase is left alone: the
    /// worker decides the outcome with [`Self::done`] or
    /// [`Self::finalize_failed`].
    pub(crate) fn finalize_event(&mut self, event: &youtube::FinalizeEvent) {
        let (step, state) = match event {
            youtube::FinalizeEvent::Started(step) => (*step, StepState::Running),
            youtube::FinalizeEvent::Applied(step) => (*step, StepState::Applied),
            youtube::FinalizeEvent::Failed { step, .. } => (*step, StepState::Failed),
            youtube::FinalizeEvent::Skipped(step) => (*step, StepState::Skipped),
        };
        match self.steps.iter_mut().find(|entry| entry.step == step) {
            Some(entry) => entry.state = state,
            None => self.steps.push(FinalizeStepState { step, state }),
        }
    }

    /// Finalizing → Done: the video is unlisted with its details applied.
    pub(crate) fn done(&mut self) {
        self.phase = UploadPhase::Done;
        self.failed_step = None;
        self.error = None;
        self.eta = None;
    }

    /// → Failed at one finalize step. The video stays and the bytes stay sent:
    /// a retry re-runs this step only.
    pub(crate) fn finalize_failed(&mut self, step: youtube::FinalizeStep, message: String) {
        self.phase = UploadPhase::Failed;
        self.failed_step = Some(step);
        self.error = Some(message);
        self.eta = None;
    }

    /// Failed → Finalizing for a retry. What YouTube already accepted stays
    /// applied, so the worker never re-sends it.
    pub(crate) fn retrying(&mut self) {
        self.phase = UploadPhase::Finalizing;
        self.failed_step = None;
        self.error = None;
        for entry in &mut self.steps {
            if entry.state == StepState::Failed {
                entry.state = StepState::Pending;
            }
        }
    }

    /// Steps YouTube already accepted; a retry skips exactly these.
    pub(crate) fn applied_steps(&self) -> Vec<youtube::FinalizeStep> {
        self.steps
            .iter()
            .filter(|entry| entry.state == StepState::Applied)
            .map(|entry| entry.step)
            .collect()
    }

    /// The step a retry would run first.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn retry_step(&self) -> Option<youtube::FinalizeStep> {
        let applied = self.applied_steps();
        youtube::FINALIZE_ORDER
            .iter()
            .copied()
            .find(|step| !applied.contains(step))
    }

    /// Whether a Retry makes sense: a failure after the bytes landed, so the
    /// video exists and only a cheap call has to be repeated.
    pub(crate) fn can_retry_finalize(&self) -> bool {
        self.phase == UploadPhase::Failed && self.video_id.is_some()
    }

    /// The public watch page, once the video exists.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn watch_url(&self) -> Option<String> {
        self.video_id.as_deref().map(youtube::watch_url)
    }

    /// The Studio page, once the video exists.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn studio_url(&self) -> Option<String> {
        self.video_id.as_deref().map(youtube::studio_url)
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
            UploadPhase::Done => "Uploaded. The video is unlisted with its details applied.".into(),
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
        // Cached titles first: opening the screen never waits on the network.
        self.load_playlists(cx, false);
    }

    /// Load the picker's options. `refresh` is the editor's Refresh action, which
    /// always goes to the network; otherwise the Application Support cache answers
    /// and the one call only happens on a fresh install.
    pub(crate) fn load_playlists(&mut self, cx: &mut Context<Self>, refresh: bool) {
        if matches!(self.playlists.status, PlaylistStatus::Loading) {
            return;
        }
        if !refresh && !self.playlists.playlists.is_empty() {
            // Already on screen from this session; nothing to re-fetch.
            return;
        }
        self.playlists.status = PlaylistStatus::Loading;
        let auth = self.youtube.clone();
        let cache = youtube::playlist_cache_path();
        bg::run(
            cx,
            move || {
                let mut session = youtube::lock(&auth);
                youtube::load_playlists(&mut session, &cache, refresh)
            },
            |this, load, _cx| {
                let remembered = read_playlist_choice(&playlist_choice_path());
                this.playlists.apply_load(load, remembered);
            },
        );
        cx.notify();
    }

    /// Remember the editor's pick, including **No playlist**, which is sticky:
    /// the picker keeps saying "No playlist" and the insert step is skipped.
    pub(crate) fn choose_playlist(&mut self, choice: PlaylistChoice) {
        if self.playlists.choose(choice.clone()) {
            write_playlist_choice(&playlist_choice_path(), Some(&choice));
        }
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
        // The cover is what becomes the thumbnail; `None` simply skips that
        // step instead of inventing an image.
        let cover = self.cover_path.clone();
        let local_path = path.clone();
        // The picker's choice travels with the worker: `None` skips
        // `playlistItems.insert` entirely ("No playlist" is a real choice).
        let playlist_id = self.playlists.playlist_id();
        let auth = self.youtube.clone();
        self.upload = Some(UploadState::starting(total));

        bg::run_streaming(
            cx,
            move |report| {
                let mut state = UploadState::starting(total);
                state.local_path = Some(local_path);
                report(state.clone());
                let mut meter = RateMeter::new();
                let started = Instant::now();

                // One unit, once per install: cached under Application
                // Support, and a failure falls back to Sports. Resolved before
                // the transfer so `videos.update` can repeat the same id.
                let category_id = {
                    let mut session = youtube::lock(&auth);
                    youtube::resolve_category_id(&mut session, &youtube::category_cache_path())
                };
                let metadata = youtube::UploadMetadata {
                    title,
                    description,
                    category_id,
                };
                state.category_id = Some(metadata.category_id.clone());

                let result = {
                    let mut session = youtube::lock(&auth);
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
                    Ok(outcome) => {
                        // The bytes are up: from here on nothing can cost the
                        // transfer, only a retry of one cheap call.
                        state.finalize(outcome.video_id.clone());
                        report(state.clone());
                        let plan = youtube::FinalizePlan {
                            applied: Vec::new(),
                            playlist_id: playlist_id.clone(),
                        };
                        let mut on_step = |event: youtube::FinalizeEvent| {
                            state.finalize_event(&event);
                            report(state.clone());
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
                    Err(error) => state.fail(error.message()),
                }
                report(state);
            },
            |this, state, _cx| this.upload = Some(state),
        );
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
        let metadata = youtube::UploadMetadata {
            title: self.upload_form.title.trim().to_string(),
            description: self.upload_form.description.clone(),
            category_id: state
                .category_id
                .clone()
                .unwrap_or_else(|| youtube::DEFAULT_CATEGORY_ID.to_string()),
        };
        let plan = youtube::FinalizePlan {
            applied: state.applied_steps(),
            playlist_id: self.playlists.playlist_id(),
        };
        let cover = self.cover_path.clone();
        let auth = self.youtube.clone();

        bg::run_streaming(
            cx,
            move |report| {
                let mut state = state;
                state.retrying();
                report(state.clone());
                let mut on_step = |event: youtube::FinalizeEvent| {
                    state.finalize_event(&event);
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
        // Start needs a finished file, a working YouTube connection and no
        // transfer already in flight. Once the video is up and its details are
        // applied there is nothing left to start.
        let ready = self.concat_output.is_some()
            && matches!(auth_state, Some(AuthState::Connected { .. }))
            && !running
            && !done;
        if let Some(state) = upload_state.as_ref() {
            card = card.child(transfer_panel(state));
            if done {
                card = card.child(done_panel(state));
            }
            if state.can_retry_finalize() {
                card = card.child(widgets::button_cx(
                    cx,
                    "Retry finalize",
                    "upload-retry-finalize",
                    |this, _event, cx| this.retry_finalize(cx),
                ));
            }
            if let Some(studio) = state.studio_url() {
                card = card.child(widgets::button_cx(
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
                    |this, _event, cx| this.load_playlists(cx, true),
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
        .child(widgets::stat_row("Visibility", "Oculto (unlisted)".into()))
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
            this.choose_playlist(choice.clone());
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
        .child(widgets::stat_row("Visibility", "Oculto (unlisted)".into()));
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

    // ---- finalize checklist (ticket 04) ----------------------------------

    use crate::youtube::{FinalizeEvent, FinalizeStep};

    fn finalized() -> UploadState {
        let mut state = UploadState::starting(1_000);
        state.local_path = Some(std::path::PathBuf::from("/tmp/palencia-leon.mp4"));
        state.progress(1_000, None);
        state.finalize("vid-1".into());
        state
    }

    #[test]
    fn finalize_walks_the_checklist_in_order_and_ends_in_done() {
        let mut state = finalized();
        assert_eq!(state.phase, UploadPhase::Finalizing);
        assert_eq!(
            state
                .steps
                .iter()
                .map(|entry| entry.step)
                .collect::<Vec<_>>(),
            vec![
                FinalizeStep::Metadata,
                FinalizeStep::Thumbnail,
                FinalizeStep::Playlist
            ]
        );
        assert!(state.is_running());

        state.finalize_event(&FinalizeEvent::Started(FinalizeStep::Metadata));
        assert_eq!(state.steps[0].state, StepState::Running);
        state.finalize_event(&FinalizeEvent::Applied(FinalizeStep::Metadata));
        state.finalize_event(&FinalizeEvent::Started(FinalizeStep::Thumbnail));
        state.finalize_event(&FinalizeEvent::Applied(FinalizeStep::Thumbnail));
        state.finalize_event(&FinalizeEvent::Skipped(FinalizeStep::Playlist));
        state.done();

        assert_eq!(state.phase, UploadPhase::Done);
        assert!(!state.is_running());
        assert_eq!(
            state
                .steps
                .iter()
                .map(|entry| entry.state)
                .collect::<Vec<_>>(),
            vec![StepState::Applied, StepState::Applied, StepState::Skipped]
        );
        // The Done state is self-describing: watch URL, Studio URL, local file.
        assert_eq!(state.watch_url().as_deref(), Some("https://youtu.be/vid-1"));
        assert_eq!(
            state.studio_url().as_deref(),
            Some("https://studio.youtube.com/video/vid-1/edit")
        );
        assert_eq!(
            state.local_path.as_deref(),
            Some(std::path::Path::new("/tmp/palencia-leon.mp4"))
        );
        assert!(state.error.is_none());
    }

    #[test]
    fn a_failed_step_keeps_the_video_and_names_the_retry() {
        let mut state = finalized();
        state.finalize_event(&FinalizeEvent::Applied(FinalizeStep::Metadata));
        state.finalize_event(&FinalizeEvent::Started(FinalizeStep::Thumbnail));
        state.finalize_event(&FinalizeEvent::Failed {
            step: FinalizeStep::Thumbnail,
            message: "YouTube refused the call (403): forbidden".into(),
        });
        state.finalize_failed(
            FinalizeStep::Thumbnail,
            "YouTube refused the call (403): forbidden".into(),
        );

        assert_eq!(state.phase, UploadPhase::Failed);
        assert!(!state.is_running());
        // The video exists and the bytes are still counted: a retry is cheap
        // and the transfer is never repeated.
        assert!(state.can_retry_finalize());
        assert_eq!(state.video_id.as_deref(), Some("vid-1"));
        assert_eq!(state.bytes_sent, state.bytes_total);
        assert_eq!(state.retry_step(), Some(FinalizeStep::Thumbnail));
        assert_eq!(state.applied_steps(), vec![FinalizeStep::Metadata]);
        assert!(state.error.as_deref().unwrap().contains("403"));
        assert_eq!(state.steps[1].state, StepState::Failed);
    }

    #[test]
    fn retrying_resumes_at_the_failed_step_without_resending_what_applied() {
        let mut state = finalized();
        state.finalize_event(&FinalizeEvent::Applied(FinalizeStep::Metadata));
        state.finalize_failed(FinalizeStep::Thumbnail, "403".into());
        state.finalize_event(&FinalizeEvent::Failed {
            step: FinalizeStep::Thumbnail,
            message: "403".into(),
        });

        state.retrying();
        assert_eq!(state.phase, UploadPhase::Finalizing);
        assert!(state.is_running());
        assert!(state.failed_step.is_none());
        assert!(state.error.is_none());
        // What YouTube accepted stays applied, so the worker skips it.
        assert_eq!(state.applied_steps(), vec![FinalizeStep::Metadata]);
        assert_eq!(state.retry_step(), Some(FinalizeStep::Thumbnail));
        assert_eq!(state.steps[0].state, StepState::Applied);
        assert_eq!(state.steps[1].state, StepState::Pending);
    }

    #[test]
    fn a_transfer_failure_offers_no_finalize_retry() {
        let mut state = UploadState::starting(1_000);
        state.progress(400, None);
        state.fail("Could not reach YouTube".into());
        assert!(!state.can_retry_finalize());
        assert!(state.watch_url().is_none());
        assert!(state.studio_url().is_none());
    }

    // ---- playlist picker (ticket 05) --------------------------------------

    fn playlist(id: &str, title: &str) -> youtube::Playlist {
        youtube::Playlist {
            id: id.into(),
            title: title.into(),
        }
    }

    fn loaded(playlists: Vec<youtube::Playlist>, error: Option<&str>) -> youtube::PlaylistLoad {
        youtube::PlaylistLoad {
            playlists,
            error: error.map(str::to_string),
        }
    }

    fn choice_file(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "vc-playlist-choice-{}-{name}.json",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        path
    }

    #[test]
    fn the_remembered_playlist_is_preselected_by_its_title() {
        let mut picker = PlaylistPicker::default();
        picker.apply_load(
            loaded(
                vec![playlist("PL1", "Primer equipo"), playlist("PL2", "Juvenil")],
                None,
            ),
            Some(PlaylistChoice::Id("PL2".into())),
        );

        assert_eq!(picker.playlist_id().as_deref(), Some("PL2"));
        // The screen shows the title, never the id.
        assert_eq!(picker.label(), "Juvenil");
        assert!(!picker.label().contains("PL2"));
        assert_eq!(picker.status_label(), "2 playlists loaded.");
    }

    #[test]
    fn no_playlist_is_the_default_and_a_sticky_choice() {
        let mut picker = PlaylistPicker::default();
        assert_eq!(picker.playlist_id(), None);
        assert_eq!(picker.label(), "No playlist");

        picker.apply_load(
            loaded(vec![playlist("PL1", "Primer equipo")], None),
            Some(PlaylistChoice::Id("PL1".into())),
        );
        assert_eq!(picker.playlist_id().as_deref(), Some("PL1"));

        // Picking "No playlist" wins over the remembered playlist, and a later
        // load (a Refresh) does not undo it.
        assert!(picker.choose(PlaylistChoice::NoPlaylist));
        assert_eq!(picker.playlist_id(), None);
        assert_eq!(picker.label(), "No playlist");
        picker.apply_load(
            loaded(vec![playlist("PL1", "Primer equipo")], None),
            Some(PlaylistChoice::Id("PL1".into())),
        );
        assert_eq!(picker.playlist_id(), None, "No playlist is sticky");
        // Re-picking the same choice is not a change.
        assert!(!picker.choose(PlaylistChoice::NoPlaylist));
    }

    #[test]
    fn a_remembered_playlist_that_is_gone_falls_back_readably() {
        let mut picker = PlaylistPicker::default();
        picker.apply_load(
            loaded(vec![playlist("PL1", "Primer equipo")], None),
            Some(PlaylistChoice::Id("PLgone".into())),
        );

        assert_eq!(picker.playlist_id(), None);
        assert_eq!(picker.label(), "No playlist");
        // Not a silent swap: the line says why the choice changed.
        assert_eq!(
            picker.status_label(),
            "The playlist chosen last time is no longer on this channel, so \"No playlist\" \
             is selected."
        );
        assert!(picker.is_failed());
    }

    #[test]
    fn a_refresh_that_failed_keeps_the_titles_and_says_so() {
        let mut picker = PlaylistPicker::default();
        picker.apply_load(
            loaded(
                vec![playlist("PL1", "Primer equipo")],
                Some("Could not reach YouTube: offline"),
            ),
            None,
        );

        assert_eq!(picker.playlist_id(), None);
        assert_eq!(picker.playlists.len(), 1);
        assert!(picker.is_failed());
        assert!(picker.status_label().contains("offline"));

        // Nothing at all: the empty state names the failure and the fix.
        let mut empty = PlaylistPicker::default();
        empty.apply_load(loaded(vec![], Some("quota exceeded")), None);
        assert!(empty.status_label().contains("quota exceeded"));
        assert!(empty.status_label().contains("Refresh"));
    }

    #[test]
    fn the_last_choice_is_remembered_including_no_playlist() {
        let path = choice_file("round-trip");
        assert_eq!(
            read_playlist_choice(&path),
            None,
            "a fresh install has none"
        );

        write_playlist_choice(&path, Some(&PlaylistChoice::Id("PL9".into())));
        assert_eq!(
            read_playlist_choice(&path),
            Some(PlaylistChoice::Id("PL9".into()))
        );

        write_playlist_choice(&path, Some(&PlaylistChoice::NoPlaylist));
        assert_eq!(
            read_playlist_choice(&path),
            Some(PlaylistChoice::NoPlaylist),
            "an explicit \"No playlist\" is memory, not an empty file"
        );

        std::fs::write(&path, "not json").unwrap();
        assert_eq!(read_playlist_choice(&path), None);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn the_playlist_step_is_last_and_skipped_without_a_choice() {
        assert_eq!(
            youtube::FINALIZE_ORDER.last(),
            Some(&FinalizeStep::Playlist),
            "the playlist is filed after the thumbnail"
        );

        let mut state = finalized();
        assert_eq!(
            state
                .steps
                .iter()
                .map(|entry| entry.step)
                .collect::<Vec<_>>(),
            youtube::FINALIZE_ORDER.to_vec()
        );

        // No playlist chosen: the step is skipped, not failed.
        state.finalize_event(&FinalizeEvent::Skipped(FinalizeStep::Playlist));
        assert_eq!(state.steps[2].state, StepState::Skipped);
        assert!(state.failed_step.is_none());
        assert!(!state.can_retry_finalize());
    }

    #[test]
    fn a_stale_playlist_keeps_the_video_and_offers_the_retry() {
        let mut state = finalized();
        state.finalize_event(&FinalizeEvent::Applied(FinalizeStep::Metadata));
        state.finalize_event(&FinalizeEvent::Applied(FinalizeStep::Thumbnail));
        let message = "That playlist is no longer on this channel, so the video was not filed \
                       into it. The upload itself worked — press Refresh in the playlist picker, \
                       choose another playlist and use Retry finalize. [404]"
            .to_string();
        state.finalize_event(&FinalizeEvent::Failed {
            step: FinalizeStep::Playlist,
            message: message.clone(),
        });
        state.finalize_failed(FinalizeStep::Playlist, message.clone());

        assert_eq!(state.phase, UploadPhase::Failed);
        // The bytes and the video are untouched: the retry is one cheap call.
        assert_eq!(state.bytes_sent, state.bytes_total);
        assert_eq!(state.video_id.as_deref(), Some("vid-1"));
        assert_eq!(state.retry_step(), Some(FinalizeStep::Playlist));
        assert_eq!(
            state.applied_steps(),
            vec![FinalizeStep::Metadata, FinalizeStep::Thumbnail]
        );
        let shown = state.error.as_deref().unwrap_or_default();
        assert!(shown.contains("Refresh"), "{shown}");
    }
}
