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
    /// What the finalize call will set. **Oculto (unlisted)** unless the editor
    /// picks `private`; `public` is not representable (`youtube::Visibility`).
    pub(crate) visibility: youtube::Visibility,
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

/// `~/Library/Application Support/Video Cropper/youtube-playlist-choice.json`,
/// or `None` when there is no home folder to remember it in.
pub(crate) fn playlist_choice_path() -> Option<PathBuf> {
    youtube::support_dir().map(|dir| dir.join(PLAYLIST_CHOICE_FILE))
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
pub(crate) fn read_playlist_choice(path: Option<&Path>) -> Option<PlaylistChoice> {
    let json: serde_json::Value = youtube::read_json_cache(path)?;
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
pub(crate) fn write_playlist_choice(path: Option<&Path>, choice: Option<&PlaylistChoice>) {
    let body = match choice {
        Some(PlaylistChoice::Id(id)) => serde_json::json!({ "playlistId": id }),
        Some(PlaylistChoice::NoPlaylist) | None => serde_json::json!({ "playlistId": null }),
    };
    youtube::write_json_cache(path, &body);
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
            PlaylistStatus::Idle => "Press Refresh to load this channel's playlists.".to_string(),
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
}

impl UploadPhase {
    /// Stable name in `upload.json`. An unknown name reads as no record, so a
    /// file written by a future version is ignored instead of guessed at.
    fn as_str(self) -> &'static str {
        match self {
            UploadPhase::Idle => "idle",
            UploadPhase::Starting => "starting",
            UploadPhase::Uploading => "uploading",
            UploadPhase::Finalizing => "finalizing",
            UploadPhase::Done => "done",
            UploadPhase::Failed => "failed",
        }
    }

    fn from_str(text: &str) -> Option<Self> {
        Some(match text {
            "idle" => UploadPhase::Idle,
            "starting" => UploadPhase::Starting,
            "uploading" => UploadPhase::Uploading,
            "finalizing" => UploadPhase::Finalizing,
            "done" => UploadPhase::Done,
            "failed" => UploadPhase::Failed,
            _ => return None,
        })
    }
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
    /// The message and the one action of the last failure. There is no way into
    /// `Failed` that does not set it, so a failure always carries both, and a
    /// state restored from the record carries one too (nothing is on the wire
    /// there, and the action is the same one).
    pub(crate) failure: Option<UploadFailure>,
    /// The resumable session URI. Ticket 06 persists it (and [`Self::resume_offset`])
    /// so a restart can continue the same session instead of restarting.
    pub(crate) session_uri: Option<String>,
    /// The finished file, shown in the Done state.
    pub(crate) local_path: Option<PathBuf>,
    /// The `categoryId` the insert used; `videos.update` has to repeat it.
    pub(crate) category_id: Option<String>,
    /// The visibility `videos.update` applies. Never `public`: the type cannot
    /// say it.
    pub(crate) visibility: youtube::Visibility,
    /// The playlist this attempt files into; `None` skips that step. Kept on the
    /// state so a relaunch can finish a half-applied video.
    pub(crate) playlist_id: Option<String>,
    /// The finalize checklist, in [`youtube::FINALIZE_ORDER`] order.
    pub(crate) steps: Vec<FinalizeStepState>,
    /// The step whose retry the screen offers; `None` when nothing failed.
    pub(crate) failed_step: Option<youtube::FinalizeStep>,
    /// A one-off explanation of something the worker had to work around: an
    /// expired session that restarted the transfer, or a cancel that left the
    /// file where it is.
    pub(crate) notice: Option<String>,
    /// True only for a state rebuilt from the record: it describes what was
    /// happening when the app quit, but no worker is on the wire. A
    /// `Finalizing` state with this set therefore offers Retry finalize instead
    /// of pretending to be busy.
    pub(crate) interrupted: bool,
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

    /// Attach the file the transfer is reading, so the screen and the state
    /// file both know which export is travelling.
    pub(crate) fn with_path(mut self, path: PathBuf) -> Self {
        self.local_path = Some(path);
        self
    }

    /// Record the editor's choices for this attempt, so the finalize calls and
    /// the record that survives a quit cannot disagree about them.
    pub(crate) fn with_choices(
        mut self,
        visibility: youtube::Visibility,
        playlist_id: Option<String>,
    ) -> Self {
        self.visibility = visibility;
        self.playlist_id = playlist_id;
        self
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
        self.failure = None;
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

    /// Finalizing → Done: the video exists with its details applied.
    pub(crate) fn done(&mut self) {
        self.phase = UploadPhase::Done;
        self.failed_step = None;
        self.failure = None;
        self.eta = None;
        self.notice = None;
        self.interrupted = false;
    }

    /// → Failed at one finalize step. The video stays and the bytes stay sent:
    /// the one action is a retry of this step only.
    pub(crate) fn finalize_failed(&mut self, step: youtube::FinalizeStep, message: String) {
        self.phase = UploadPhase::Failed;
        self.failed_step = Some(step);
        self.failure = Some(UploadFailure::new(message, Recovery::RetryFinalize));
        self.eta = None;
        self.interrupted = false;
    }

    /// Failed → Finalizing for a retry. What YouTube already accepted stays
    /// applied, so the worker never re-sends it.
    pub(crate) fn retrying(&mut self) {
        self.phase = UploadPhase::Finalizing;
        self.failed_step = None;
        self.failure = None;
        self.interrupted = false;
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

    /// Whether a Retry makes sense: a video exists and nothing is on the wire,
    /// so only a cheap call has to be repeated — never the transfer. That is a
    /// failure at (or after) finalize, and a record restored mid-finalize.
    pub(crate) fn can_retry_finalize(&self) -> bool {
        matches!(self.phase, UploadPhase::Failed | UploadPhase::Finalizing)
            && self.video_id.is_some()
            && !self.is_running()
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

    /// The failure message, if the last thing that happened was a failure.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn error(&self) -> Option<&str> {
        self.failure
            .as_ref()
            .map(|failure| failure.message.as_str())
    }

    /// The one action the failure offers.
    pub(crate) fn recovery(&self) -> Option<Recovery> {
        self.failure.as_ref().map(|failure| failure.recovery)
    }

    /// → Failed with a mapped message and the one action that helps. This is the
    /// only way in, so `Failed` always carries its payload.
    pub(crate) fn fail_with(&mut self, failure: UploadFailure) {
        self.phase = UploadPhase::Failed;
        self.failure = Some(failure);
        self.eta = None;
        self.interrupted = false;
    }

    /// The recorded session expired (`404`): YouTube kept nothing, so the
    /// numbers go back to zero and the screen says why the bar restarted.
    pub(crate) fn restarted(&mut self) {
        self.bytes_sent = 0;
        self.eta = None;
        self.session_uri = None;
        self.notice = Some(
            "YouTube had already forgotten the interrupted upload, so it restarted from \
             the beginning."
                .into(),
        );
    }

    /// → Idle with no orphaned session (ticket 03): the local file stays, the
    /// session is forgotten and Start is available again. The one line the
    /// screen keeps is the note that the file was not touched.
    ///
    /// Only ever called during the transfer: once the video exists, cancelling
    /// would throw away an uploaded file, so the screen does not offer it.
    pub(crate) fn cancel(&mut self) {
        self.phase = UploadPhase::Idle;
        self.bytes_sent = 0;
        self.eta = None;
        self.session_uri = None;
        self.failure = None;
        self.failed_step = None;
        self.steps.clear();
        self.notice = Some("Cancelled — the file is still on disk.".into());
        self.interrupted = false;
    }

    /// Whether a transfer is still in flight (Start is disabled, Cancel is shown).
    pub(crate) fn is_running(&self) -> bool {
        !self.interrupted
            && matches!(
                self.phase,
                UploadPhase::Starting | UploadPhase::Uploading | UploadPhase::Finalizing
            )
    }

    /// Whether the recorded session can be picked up: bytes still owed, a
    /// session URI to probe, a file to read and no video yet (a finished
    /// transfer has nothing left to resume). A `404` at probe time restarts it,
    /// so an old record is still resumable — it just costs the bytes again.
    pub(crate) fn can_resume(&self) -> bool {
        !self.is_running()
            && self.phase != UploadPhase::Done
            && self.session_uri.is_some()
            && self.video_id.is_none()
            && self.local_path.is_some()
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

    /// Rebuild the screen state from the record an earlier run left behind.
    ///
    /// Two shapes, both stopped rather than running:
    /// - bytes still owed → `Failed` with the resume action, as before;
    /// - bytes all up → `Finalizing` with the checklist the record kept, so
    ///   Retry finalize finishes the remaining steps instead of the video being
    ///   lost with the process that was applying them.
    pub(crate) fn from_record(record: &UploadRecord) -> Self {
        if record.video_id.is_some() {
            return Self {
                phase: UploadPhase::Finalizing,
                bytes_sent: record.total_bytes,
                bytes_total: record.total_bytes,
                video_id: record.video_id.clone(),
                failure: Some(UploadFailure::new(
                    interrupted_finalize_message(),
                    Recovery::RetryFinalize,
                )),
                session_uri: record.session_uri.clone(),
                local_path: Some(record.file_path.clone()),
                category_id: record.category_id.clone(),
                visibility: record.visibility,
                playlist_id: record.playlist_id.clone(),
                steps: record.steps(),
                interrupted: true,
                ..Default::default()
            };
        }
        Self {
            phase: UploadPhase::Failed,
            bytes_sent: record.bytes_sent,
            bytes_total: record.total_bytes,
            session_uri: record.session_uri.clone(),
            video_id: None,
            failure: Some(UploadFailure::new(
                interrupted_message(record),
                Recovery::TryAgain,
            )),
            local_path: Some(record.file_path.clone()),
            category_id: record.category_id.clone(),
            visibility: record.visibility,
            playlist_id: record.playlist_id.clone(),
            interrupted: true,
            ..Default::default()
        }
    }

    /// One line for the footer, so an interrupted upload is discoverable
    /// without opening the screen first.
    pub(crate) fn resume_hint(&self) -> String {
        format!(
            "Upload interrupted at {:.0}% · ⌘U to resume",
            self.percentage() * 100.0
        )
    }

    /// One line under the bar: the failure if there is one, otherwise the phase
    /// and, for a transfer, the numbers.
    pub(crate) fn status_label(&self) -> String {
        if let Some(failure) = &self.failure {
            return failure.message.clone();
        }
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
            UploadPhase::Failed => "The upload failed.".into(),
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

// ---------------------------------------------------------------------------
// Failure copy and recovery (ticket 06)
// ---------------------------------------------------------------------------

/// The one action a failure offers. Every case in the ticket maps to exactly
/// one of these, so the screen never shows a dead end or two competing fixes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Recovery {
    /// Network drop or a refusal worth repeating: pick the session up again.
    TryAgain,
    /// The bytes are up and the video exists: only the cheap finalize calls are
    /// left, so the retry re-runs the steps YouTube has not accepted.
    RetryFinalize,
    /// Google no longer accepts the sign-in.
    SignInAgain,
    /// The daily upload limit: only time helps.
    WaitForReset,
    /// The file is gone or unusable: export it again.
    ExportAgain,
    /// YouTube will not take a file this size: export a shorter one.
    ShorterFile,
    /// The channel itself cannot upload: fix it in Studio.
    FixChannel,
}

impl Recovery {
    /// The single button that follows the message. `resumable` picks the
    /// transfer wording: a session that survived a drop says Resume, a failure
    /// that never got a session says Try again.
    pub(crate) fn label(self, resumable: bool) -> &'static str {
        match self {
            Recovery::TryAgain if resumable => "Resume upload",
            Recovery::TryAgain => "Try the upload again",
            Recovery::RetryFinalize => "Retry finalize",
            Recovery::SignInAgain => "Sign in again",
            Recovery::WaitForReset => "Try again after the reset",
            Recovery::ExportAgain => "Export the sequence again",
            Recovery::ShorterFile => "Export a shorter sequence",
            Recovery::FixChannel => "Check the channel in Studio",
        }
    }

    /// Whether the state file is worth keeping: a network drop or an expired
    /// token leaves a session to resume, everything else does not.
    pub(crate) fn is_permanent(self) -> bool {
        matches!(
            self,
            Recovery::WaitForReset
                | Recovery::ExportAgain
                | Recovery::ShorterFile
                | Recovery::FixChannel
        )
    }
}

/// One failure, in plain language, with the one thing to do about it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct UploadFailure {
    pub(crate) message: String,
    pub(crate) recovery: Recovery,
}

impl UploadFailure {
    pub(crate) fn new(message: impl Into<String>, recovery: Recovery) -> Self {
        Self {
            message: message.into(),
            recovery,
        }
    }
}

/// The message for "the app could not reach Google", used by the network case
/// and by anything a socket failure surfaces as.
const NETWORK_MESSAGE: &str =
    "Could not reach YouTube. The connection dropped; the bytes YouTube already has are \
     kept, so resuming continues from where it stopped.";

/// The message for "Google will not take this sign-in any more".
const SIGN_IN_MESSAGE: &str =
    "Google no longer accepts the YouTube sign-in. Sign in again, then resume the upload.";

/// A quota refusal has to name the real limit: "quota exceeded" tells the
/// editor nothing about when the upload will work again.
const QUOTA_MESSAGE: &str =
    "The upload limit for this Cloud project is used up: Google counts 100 video uploads per \
     day, and 100 requests per minute. Trying again after midnight Pacific time works \
     because the daily count resets.";

/// Map a failed call to the one message and one action the ticket asks for.
/// Deliberately no status codes in the copy: "403" is not something an editor
/// can act on.
pub(crate) fn failure_for(error: &youtube::YoutubeError) -> UploadFailure {
    match error {
        youtube::YoutubeError::Network(_) => {
            UploadFailure::new(NETWORK_MESSAGE, Recovery::TryAgain)
        }
        // Its own variant, not a substring of the sign-in copy: matching on
        // wording is how a renamed sentence silently becomes the wrong failure.
        youtube::YoutubeError::NotSignedIn => UploadFailure::new(
            "Not signed in to YouTube. Sign in, then start the upload again.",
            Recovery::SignInAgain,
        ),
        youtube::YoutubeError::Auth(_) | youtube::YoutubeError::Keychain(_) => {
            UploadFailure::new(SIGN_IN_MESSAGE, Recovery::SignInAgain)
        }
        youtube::YoutubeError::Config(message) => {
            UploadFailure::new(message.clone(), Recovery::SignInAgain)
        }
        youtube::YoutubeError::Channel(message) => {
            UploadFailure::new(message.clone(), Recovery::FixChannel)
        }
        // A playlist step is a finalize failure, so the action is the cheap
        // retry, never a second transfer.
        youtube::YoutubeError::PlaylistStep(message) => {
            UploadFailure::new(message.clone(), Recovery::RetryFinalize)
        }
        youtube::YoutubeError::Cancelled => UploadFailure::new(
            "The upload was cancelled. The file is still on disk.",
            Recovery::TryAgain,
        ),
        youtube::YoutubeError::Api {
            status,
            message,
            reason,
        } => {
            let reason = reason.as_deref().unwrap_or_default();
            if *status == 401 || is_revoked_token(reason) {
                UploadFailure::new(SIGN_IN_MESSAGE, Recovery::SignInAgain)
            } else if is_quota(reason) {
                UploadFailure::new(QUOTA_MESSAGE, Recovery::WaitForReset)
            } else if is_channel_refusal(reason) {
                UploadFailure::new(
                    youtube::channel_not_eligible().message(),
                    Recovery::FixChannel,
                )
            } else if *status == 413 {
                UploadFailure::new(
                    "YouTube rejected the file as too large for one upload (the ceiling is \
                     256 GiB). Export a shorter sequence.",
                    Recovery::ShorterFile,
                )
            } else {
                UploadFailure::new(
                    format!("YouTube refused the upload: {message}"),
                    Recovery::TryAgain,
                )
            }
        }
    }
}

fn is_revoked_token(reason: &str) -> bool {
    matches!(reason, "authError" | "invalid_grant" | "invalid_token")
}

fn is_quota(reason: &str) -> bool {
    matches!(
        reason,
        "quotaExceeded"
            | "dailyLimitExceeded"
            | "userRateLimitExceeded"
            | "rateLimitExceeded"
            | "uploadLimitExceeded"
    )
}

fn is_channel_refusal(reason: &str) -> bool {
    matches!(
        reason,
        "youtubeSignupRequired"
            | "channelClosed"
            | "channelNotEligible"
            | "uploadNotEligible"
            | "notEligible"
    )
}

/// The file the record points at is gone (deleted, or moved between runs).
pub(crate) fn file_missing_failure(path: &Path) -> UploadFailure {
    UploadFailure::new(
        format!(
            "{} is no longer on disk, so the upload cannot continue. Export the sequence \
             again.",
            path.display()
        ),
        Recovery::ExportAgain,
    )
}

/// An empty file is not an upload either, and the fix is the same export run.
pub(crate) fn empty_file_failure(path: &Path) -> UploadFailure {
    UploadFailure::new(
        format!(
            "{} is empty, so there is nothing to upload. Export the sequence again.",
            path.display()
        ),
        Recovery::ExportAgain,
    )
}

/// YouTube's ceiling for one upload: 256 GiB, checked before a byte moves.
pub(crate) fn too_large_failure(total: u64) -> UploadFailure {
    UploadFailure::new(
        format!(
            "The file is {}, over the 256 GiB YouTube accepts for one upload. Export a \
             shorter sequence.",
            format_size(total)
        ),
        Recovery::ShorterFile,
    )
}

// ---------------------------------------------------------------------------
// The state file (ticket 06)
// ---------------------------------------------------------------------------

/// Name of the state file under Application Support.
pub(crate) const RECORD_FILE: &str = "upload.json";

/// `~/Library/Application Support/Video Cropper/upload.json`, or `None` when
/// there is no home folder to write it in.
pub(crate) fn record_path() -> Option<PathBuf> {
    youtube::support_dir().map(|dir| dir.join(RECORD_FILE))
}

/// The part of an upload that survives a quit.
///
/// Holds exactly what a resume or a finalize retry needs — the session, the
/// bytes, the file, the phase, and once the video exists its id plus the work
/// YouTube already accepted — and nothing credential-shaped: the bearer token
/// lives in memory and the refresh token in the Keychain, so this file is safe
/// to leave on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct UploadRecord {
    /// `None` once the bytes are up and only the finalize calls are left: the
    /// session has nothing more to carry.
    pub(crate) session_uri: Option<String>,
    pub(crate) bytes_sent: u64,
    pub(crate) total_bytes: u64,
    pub(crate) file_path: PathBuf,
    pub(crate) phase: UploadPhase,
    pub(crate) video_id: Option<String>,
    /// The `categoryId` the insert used, so `videos.update` repeats it.
    pub(crate) category_id: Option<String>,
    /// The visibility the editor chose, applied by `videos.update`.
    pub(crate) visibility: youtube::Visibility,
    /// The playlist the video is being filed into; `None` skips that step.
    pub(crate) playlist_id: Option<String>,
    /// The finalize steps YouTube already accepted, so a relaunch never
    /// re-sends one.
    pub(crate) applied_steps: Vec<youtube::FinalizeStep>,
}

impl UploadRecord {
    /// The record for an attempt that could be picked up again, or `None` when
    /// there is nothing to continue: nothing was ever on the wire, or the work
    /// is finished.
    pub(crate) fn from_state(state: &UploadState) -> Option<Self> {
        let file_path = state.local_path.clone()?;
        let transferable = matches!(
            state.phase,
            UploadPhase::Starting | UploadPhase::Uploading | UploadPhase::Failed
        ) && state.video_id.is_none()
            && state.session_uri.is_some();
        // The bytes are up: the video exists, so what is left is the cheap
        // finalize work, which a quit must not throw away (spec user story 9).
        let finalizing = matches!(state.phase, UploadPhase::Finalizing | UploadPhase::Failed)
            && state.video_id.is_some();
        if !transferable && !finalizing {
            return None;
        }
        Some(Self {
            session_uri: state.session_uri.clone(),
            bytes_sent: state.bytes_sent,
            total_bytes: state.bytes_total,
            file_path,
            phase: state.phase,
            video_id: state.video_id.clone(),
            category_id: state.category_id.clone(),
            visibility: state.visibility,
            playlist_id: state.playlist_id.clone(),
            applied_steps: state.applied_steps(),
        })
    }

    /// The documented keys, no more: a token has nowhere to hide in this shape.
    pub(crate) fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "session_uri": self.session_uri,
            "bytes_sent": self.bytes_sent,
            "total_bytes": self.total_bytes,
            "file_path": self.file_path.display().to_string(),
            "phase": self.phase.as_str(),
            "video_id": self.video_id,
            "category_id": self.category_id,
            "visibility": self.visibility.privacy_status(),
            "playlist_id": self.playlist_id,
            "applied_steps": self
                .applied_steps
                .iter()
                .map(|step| step.as_str())
                .collect::<Vec<_>>(),
        })
    }

    /// Read a record back. A missing or unusable field means no record: the
    /// worst case is one fresh upload, never a resumed session pointed at the
    /// wrong file. The fields added for the finalize retry are optional, so a
    /// record written by an older build still resumes.
    pub(crate) fn from_json(json: &serde_json::Value) -> Option<Self> {
        let session_uri = json
            .get("session_uri")
            .and_then(|value| value.as_str())
            .map(str::trim)
            .filter(|uri| !uri.is_empty())
            .map(str::to_string);
        Some(Self {
            session_uri,
            bytes_sent: json.get("bytes_sent")?.as_u64()?,
            total_bytes: json.get("total_bytes")?.as_u64()?,
            file_path: PathBuf::from(json.get("file_path")?.as_str()?),
            phase: UploadPhase::from_str(json.get("phase")?.as_str()?)?,
            video_id: json
                .get("video_id")
                .and_then(|value| value.as_str())
                .map(str::to_string),
            category_id: json
                .get("category_id")
                .and_then(|value| value.as_str())
                .map(str::to_string),
            visibility: json
                .get("visibility")
                .and_then(|value| value.as_str())
                .and_then(youtube::Visibility::from_str)
                .unwrap_or_default(),
            playlist_id: json
                .get("playlist_id")
                .and_then(|value| value.as_str())
                .map(str::to_string),
            applied_steps: json
                .get("applied_steps")
                .and_then(|value| value.as_array())
                .map(|steps| {
                    steps
                        .iter()
                        .filter_map(|step| step.as_str())
                        .filter_map(youtube::FinalizeStep::from_str)
                        .collect()
                })
                .unwrap_or_default(),
        })
    }

    /// The finalize checklist this record left behind, in run order.
    pub(crate) fn steps(&self) -> Vec<FinalizeStepState> {
        youtube::FINALIZE_ORDER
            .iter()
            .map(|step| FinalizeStepState {
                step: *step,
                state: if self.applied_steps.contains(step) {
                    StepState::Applied
                } else {
                    StepState::Pending
                },
            })
            .collect()
    }

    /// Whether this record describes an attempt worth offering to continue.
    pub(crate) fn is_resumable(&self) -> bool {
        if self.total_bytes == 0 {
            return false;
        }
        match self.video_id {
            // Bytes still owed: a live session to probe.
            None => self.session_uri.is_some(),
            // Video created, details half applied: Retry finalize finishes them.
            Some(_) => matches!(self.phase, UploadPhase::Finalizing | UploadPhase::Failed),
        }
    }
}

/// Write the record atomically: a temp file beside it, then a rename, so a
/// crash mid-write never leaves half a JSON file to parse on the next launch.
pub(crate) fn save_record(path: &Path, record: &UploadRecord) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut temp = path.as_os_str().to_os_string();
    temp.push(".tmp");
    let temp = PathBuf::from(temp);
    std::fs::write(&temp, record.to_json().to_string())?;
    std::fs::rename(&temp, path)
}

/// The last record, if there is one worth continuing.
pub(crate) fn load_record(path: &Path) -> Option<UploadRecord> {
    let text = std::fs::read_to_string(path).ok()?;
    let json: serde_json::Value = serde_json::from_str(&text).ok()?;
    UploadRecord::from_json(&json).filter(UploadRecord::is_resumable)
}

/// Remove the record. Success, cancel and a permanent failure all end here, so
/// the next launch never offers to continue an upload that cannot be continued.
pub(crate) fn clear_record(path: &Path) {
    let _ = std::fs::remove_file(path);
    let mut temp = path.as_os_str().to_os_string();
    temp.push(".tmp");
    let _ = std::fs::remove_file(PathBuf::from(temp));
}

/// Whether the state file outlives this state. A dropped connection keeps it (a
/// network drop and a revoked token are both recoverable by resuming), as does
/// a video whose details still need applying; success, cancel and the permanent
/// failures remove it.
pub(crate) fn record_survives(state: &UploadState) -> bool {
    match state.phase {
        UploadPhase::Done | UploadPhase::Idle => false,
        UploadPhase::Failed => {
            let retryable = state.recovery().map(|r| !r.is_permanent()).unwrap_or(false);
            retryable && (state.video_id.is_some() || state.session_uri.is_some())
        }
        _ => UploadRecord::from_state(state).is_some(),
    }
}

/// Keep the state file in step with the state after every progress report.
/// `None` means this machine has no Application Support folder, so nothing is
/// written at all rather than somewhere relative.
pub(crate) fn persist(path: Option<&Path>, state: &UploadState) {
    let Some(path) = path else {
        return;
    };
    if record_survives(state) {
        if let Some(record) = UploadRecord::from_state(state) {
            // A failed write costs a resume, never an upload: the transfer on
            // the wire is unaffected, so the error is deliberately dropped.
            let _ = save_record(path, &record);
        }
    } else {
        clear_record(path);
    }
}

/// What a restored transfer record says in the transfer block.
pub(crate) fn interrupted_message(record: &UploadRecord) -> String {
    format!(
        "The upload stopped at {} of {}. Resume continues from there.",
        format_size(record.bytes_sent),
        format_size(record.total_bytes)
    )
}

/// What a restored finalize record says: the bytes are all up, so the only work
/// left is the cheap calls YouTube has not accepted yet.
pub(crate) fn interrupted_finalize_message() -> String {
    "The video was uploaded, but the app closed before all of its details were applied. \
     Retry finalize finishes the remaining steps."
        .into()
}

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
        card = card.child(
            widgets::panel()
                .flex()
                .gap_2()
                .items_center()
                .child(thumbnail(self.cover_path.as_ref()))
                .child(details),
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
            card = card.child(transfer_panel(state));
            if done {
                card = card.child(done_panel(state));
            }
            // One message, one recovery action: every failure carries the only
            // fix that helps (a finalize failure carries Retry finalize, a
            // restored mid-finalize record carries it too), and a resumable
            // session without a failure still offers Resume.
            if let Some(recovery) = state.recovery() {
                let label = recovery.label(resumable);
                card = card.child(widgets::button_cx(
                    cx,
                    label,
                    "upload-recovery",
                    move |this, _event, cx| {
                        this.apply_recovery(recovery, cx);
                        cx.notify();
                    },
                ));
            } else if resumable {
                card = card.child(widgets::button_cx(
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
            .child(div().text_xs().text_color(rgb(MUTED)).child(if ready {
                "The transfer starts right away; keep editing while it runs."
            } else if running {
                "Edits are applied once the transfer finishes."
            } else {
                "Sign in to YouTube and export the sequence to start an upload."
            }));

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
        assert_eq!(cancelled.phase, UploadPhase::Idle);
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

        state.fail_with(UploadFailure::new("quota exceeded", Recovery::WaitForReset));
        assert_eq!(state.status_label(), "quota exceeded");
        assert!(!state.is_running());

        // Cancel lands in Idle: Start is available again and the only trace is
        // the note that the file was left alone.
        state.cancel();
        assert_eq!(state.phase, UploadPhase::Idle);
        assert!(!state.is_running());
        assert_eq!(state.status_label(), "Ready when you are.");
        assert_eq!(
            state.notice.as_deref(),
            Some("Cancelled — the file is still on disk.")
        );
        assert!(state.recovery().is_none());
    }

    #[test]
    fn cancelling_lands_in_idle_with_no_orphaned_session() {
        let mut state = UploadState::starting(1_000).with_path(PathBuf::from("/tmp/a.mp4"));
        state.session("https://upload.example/abc".into());
        state.progress(300, Some(Duration::from_secs(3)));
        state.cancel();

        // Ticket 03: the screen returns to Idle, with nothing left to resume.
        assert_eq!(state.phase, UploadPhase::Idle);
        assert!(!state.is_running());
        assert!(state.session_uri.is_none());
        assert!(state.eta.is_none());
        assert!(!state.can_resume());
        assert_eq!(state.resume_offset(), 0);
        // The file is untouched, and the screen says so.
        assert_eq!(state.local_path.as_deref(), Some(Path::new("/tmp/a.mp4")));
        assert!(state
            .notice
            .as_deref()
            .unwrap_or_default()
            .contains("still on disk"));
        // Idle is not resumable, so the record goes with it.
        assert!(!record_survives(&state));
    }

    #[test]
    fn a_failure_keeps_the_session_and_the_bytes_already_sent() {
        let mut state = UploadState::starting(1_000);
        state.session("https://upload.example/abc".into());
        state.progress(700, None);
        state.fail_with(UploadFailure::new(
            "Could not reach YouTube",
            Recovery::TryAgain,
        ));

        assert_eq!(state.phase, UploadPhase::Failed);
        assert!(!state.is_running());
        // Ticket 06 resumes this session three bytes from where it stopped.
        assert_eq!(
            state.session_uri.as_deref(),
            Some("https://upload.example/abc")
        );
        assert_eq!(state.resume_offset(), 700);
        assert_eq!(state.error(), Some("Could not reach YouTube"));
        // A failure never exists without its one action.
        assert_eq!(state.recovery(), Some(Recovery::TryAgain));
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
        assert!(state.error().is_none());
        assert!(state.recovery().is_none());
    }

    #[test]
    fn a_failed_step_keeps_the_video_and_names_the_retry() {
        let mut state = finalized();
        state.finalize_event(&FinalizeEvent::Applied(FinalizeStep::Metadata));
        state.finalize_event(&FinalizeEvent::Started(FinalizeStep::Thumbnail));
        let refused = "The uploader is not allowed to upload custom thumbnails.";
        state.finalize_event(&FinalizeEvent::Failed {
            step: FinalizeStep::Thumbnail,
            message: refused.into(),
        });
        state.finalize_failed(FinalizeStep::Thumbnail, refused.into());

        assert_eq!(state.phase, UploadPhase::Failed);
        assert!(!state.is_running());
        // The video exists and the bytes are still counted: a retry is cheap
        // and the transfer is never repeated.
        assert!(state.can_retry_finalize());
        assert_eq!(state.video_id.as_deref(), Some("vid-1"));
        assert_eq!(state.bytes_sent, state.bytes_total);
        assert_eq!(state.retry_step(), Some(FinalizeStep::Thumbnail));
        assert_eq!(state.applied_steps(), vec![FinalizeStep::Metadata]);
        assert_eq!(state.error(), Some(refused));
        // The retry, not a second transfer, is the one action on offer.
        assert_eq!(state.recovery(), Some(Recovery::RetryFinalize));
        assert_eq!(state.steps[1].state, StepState::Failed);
    }

    #[test]
    fn retrying_resumes_at_the_failed_step_without_resending_what_applied() {
        let mut state = finalized();
        state.finalize_event(&FinalizeEvent::Applied(FinalizeStep::Metadata));
        state.finalize_failed(FinalizeStep::Thumbnail, "forbidden".into());
        state.finalize_event(&FinalizeEvent::Failed {
            step: FinalizeStep::Thumbnail,
            message: "forbidden".into(),
        });

        state.retrying();
        assert_eq!(state.phase, UploadPhase::Finalizing);
        assert!(state.is_running());
        assert!(state.failed_step.is_none());
        assert!(state.error().is_none());
        // What YouTube accepted stays applied, so the worker skips it.
        assert_eq!(state.applied_steps(), vec![FinalizeStep::Metadata]);
        assert_eq!(state.retry_step(), Some(FinalizeStep::Thumbnail));
        assert_eq!(state.steps[0].state, StepState::Applied);
        assert_eq!(state.steps[1].state, StepState::Pending);
    }

    // ---- durability and failure copy (ticket 06) -------------------------

    /// A record file unique to this test binary, cleaned first so a rerun
    /// starts from nothing.
    fn record_file(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "vc-upload-record-{}-{name}.json",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        path
    }

    /// Ten megabytes, four of them already on YouTube's side.
    fn interrupted_state() -> UploadState {
        let mut state =
            UploadState::starting(10_000_000).with_path(PathBuf::from("/tmp/palencia-leon.mp4"));
        state.session("https://upload.example/session/abc".into());
        state.progress(4_000_000, None);
        state
    }

    #[test]
    fn a_record_round_trips_through_an_atomic_write() {
        let path = record_file("round-trip");
        let record = UploadRecord::from_state(&interrupted_state()).expect("a live session saves");
        save_record(&path, &record).unwrap();

        // Written beside the target and renamed: nothing half-written is left.
        let temp = PathBuf::from(format!("{}.tmp", path.display()));
        assert!(!temp.exists(), "the temp file must be renamed away");

        let loaded = load_record(&path).expect("the record reads back");
        assert_eq!(loaded, record);
        assert_eq!(
            loaded.session_uri.as_deref(),
            Some("https://upload.example/session/abc")
        );
        assert_eq!(loaded.bytes_sent, 4_000_000);
        assert_eq!(loaded.total_bytes, 10_000_000);
        assert_eq!(loaded.file_path, PathBuf::from("/tmp/palencia-leon.mp4"));
        assert_eq!(loaded.phase, UploadPhase::Uploading);
        clear_record(&path);
    }

    #[test]
    fn a_half_written_or_unknown_record_is_ignored_instead_of_resumed() {
        let path = record_file("half");
        std::fs::write(&path, "{\"session_uri\": \"https://upl").unwrap();
        assert!(load_record(&path).is_none());

        // A phase this build does not know is not guessed at.
        std::fs::write(
            &path,
            r#"{"session_uri":"https://upload.example/a","bytes_sent":1,"total_bytes":2,"file_path":"/tmp/a.mp4","phase":"teleporting","video_id":null}"#,
        )
        .unwrap();
        assert!(load_record(&path).is_none());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn the_state_file_can_never_hold_a_token() {
        let path = record_file("no-token");
        persist(Some(&path), &interrupted_state());

        let text = std::fs::read_to_string(&path).unwrap();
        let lower = text.to_lowercase();
        for secret in [
            "token",
            "bearer",
            "authorization",
            "refresh",
            "secret",
            "ya29",
        ] {
            assert!(!lower.contains(secret), "{secret} leaked into {text}");
        }

        // The shape is exactly the documented keys, so a token has nowhere to
        // hide even if a caller tried to pass one.
        let json: serde_json::Value = serde_json::from_str(&text).unwrap();
        let mut keys: Vec<String> = json
            .as_object()
            .unwrap()
            .keys()
            .map(|key| key.clone())
            .collect();
        keys.sort();
        assert_eq!(
            keys,
            vec![
                "applied_steps".to_string(),
                "bytes_sent".to_string(),
                "category_id".to_string(),
                "file_path".to_string(),
                "phase".to_string(),
                "playlist_id".to_string(),
                "session_uri".to_string(),
                "total_bytes".to_string(),
                "video_id".to_string(),
                "visibility".to_string(),
            ]
        );

        // A credential-shaped key in a handwritten file is ignored on read.
        let mut handwritten = json.clone();
        handwritten["access_token"] = serde_json::Value::String("ya29.secret".into());
        let reread = UploadRecord::from_json(&handwritten).unwrap();
        assert_eq!(reread, UploadRecord::from_json(&json).unwrap());
        clear_record(&path);
    }

    #[test]
    fn the_state_file_goes_on_success_cancel_and_permanent_failure() {
        let path = record_file("removal");
        persist(Some(&path), &interrupted_state());
        assert!(path.exists(), "a live transfer is worth resuming");

        let mut done = interrupted_state();
        done.done();
        assert!(!record_survives(&done));
        persist(Some(&path), &done);
        assert!(!path.exists());

        let mut cancelled = interrupted_state();
        cancelled.cancel();
        assert!(!record_survives(&cancelled));

        // A dropped connection keeps the file: that is the resumable case.
        let mut dropped = interrupted_state();
        dropped.fail_with(failure_for(&youtube::YoutubeError::Network(
            "offline".into(),
        )));
        assert!(record_survives(&dropped));
        persist(Some(&path), &dropped);
        assert!(path.exists());

        // A used-up quota does not: there is nothing left to resume.
        let mut quota = interrupted_state();
        quota.fail_with(failure_for(&youtube::YoutubeError::Api {
            status: 403,
            message: "quota".into(),
            reason: Some("quotaExceeded".into()),
        }));
        assert!(!record_survives(&quota));
        persist(Some(&path), &quota);
        assert!(!path.exists());
    }

    #[test]
    fn a_restored_record_offers_a_resume_from_the_recorded_byte() {
        let record = UploadRecord::from_state(&interrupted_state()).unwrap();
        let state = UploadState::from_record(&record);

        assert_eq!(state.phase, UploadPhase::Failed);
        assert!(!state.is_running());
        assert!(state.can_resume());
        assert_eq!(state.resume_offset(), 4_000_000);
        assert_eq!(state.bytes_total, 10_000_000);
        assert_eq!(state.recovery(), Some(Recovery::TryAgain));
        assert_eq!(
            state.error(),
            Some("The upload stopped at 4.0 MB of 10.0 MB. Resume continues from there.")
        );
        assert_eq!(
            state.resume_hint(),
            "Upload interrupted at 40% · ⌘U to resume"
        );
    }

    #[test]
    fn a_finished_or_sessionless_transfer_offers_no_resume() {
        // The video exists: there is no transfer left to resume, but the record
        // must survive so Retry finalize can finish the details after a quit.
        let mut finished = interrupted_state();
        finished.finalize("vid-1".into());
        let record = UploadRecord::from_state(&finished).expect("a finalize is worth keeping");
        assert_eq!(record.video_id.as_deref(), Some("vid-1"));
        assert!(record.is_resumable());
        assert!(!finished.can_resume());
        // Once YouTube has accepted everything there is nothing to keep.
        finished.done();
        assert!(UploadRecord::from_state(&finished).is_none());

        // Nothing was ever on the wire.
        let fresh = UploadState::starting(10);
        assert!(UploadRecord::from_state(&fresh).is_none());
        assert!(!fresh.can_resume());
    }

    #[test]
    fn a_quit_during_finalize_comes_back_to_retry_finalize() {
        let path = record_file("finalize");
        // The bytes are up and one step has been applied when the app quits.
        let mut state =
            interrupted_state().with_choices(youtube::Visibility::Private, Some("PL1".into()));
        state.category_id = Some("17".into());
        state.finalize("vid-1".into());
        state.finalize_event(&FinalizeEvent::Applied(FinalizeStep::Metadata));
        state.finalize_event(&FinalizeEvent::Started(FinalizeStep::Thumbnail));

        persist(Some(&path), &state);
        let record = load_record(&path).expect("a half-applied video is worth keeping");
        assert_eq!(record.video_id.as_deref(), Some("vid-1"));
        assert_eq!(record.applied_steps, vec![FinalizeStep::Metadata]);
        assert_eq!(record.visibility, youtube::Visibility::Private);
        assert_eq!(record.playlist_id.as_deref(), Some("PL1"));
        assert_eq!(record.category_id.as_deref(), Some("17"));

        let restored = UploadState::from_record(&record);
        assert_eq!(restored.phase, UploadPhase::Finalizing);
        // Nothing is on the wire after a relaunch: the screen must offer the
        // cheap retry, not a Cancel button over a dead worker.
        assert!(!restored.is_running());
        assert!(restored.can_retry_finalize());
        assert_eq!(restored.recovery(), Some(Recovery::RetryFinalize));
        // Only the steps YouTube has not accepted are left.
        assert_eq!(restored.applied_steps(), vec![FinalizeStep::Metadata]);
        assert_eq!(restored.retry_step(), Some(FinalizeStep::Thumbnail));
        // The editor's choices came back with it.
        assert_eq!(restored.visibility, youtube::Visibility::Private);
        assert_eq!(restored.playlist_id.as_deref(), Some("PL1"));
        assert_eq!(restored.category_id.as_deref(), Some("17"));
        assert_eq!(
            restored.watch_url().as_deref(),
            Some("https://youtu.be/vid-1")
        );
        assert!(
            restored.status_label().contains("Retry finalize"),
            "{}",
            restored.status_label()
        );
        // There is no transfer left to resume, only details to finish.
        assert!(!restored.can_resume());

        // Same after a failed step: the video and its record survive the quit.
        let mut failed = state;
        failed.finalize_failed(FinalizeStep::Thumbnail, "forbidden".into());
        persist(Some(&path), &failed);
        let again = load_record(&path).expect("a failed finalize is worth keeping");
        assert_eq!(again.video_id.as_deref(), Some("vid-1"));
        assert_eq!(
            UploadState::from_record(&again).retry_step(),
            Some(FinalizeStep::Thumbnail)
        );
        clear_record(&path);
    }

    #[test]
    fn an_expired_session_restarts_the_numbers_and_says_so() {
        let mut state = interrupted_state();
        state.restarted();

        assert_eq!(state.bytes_sent, 0);
        assert!(state.session_uri.is_none());
        assert!(state
            .notice
            .as_deref()
            .unwrap_or_default()
            .contains("restarted from the beginning"));
    }

    #[test]
    fn every_failure_has_one_plain_message_and_one_action() {
        let offline = failure_for(&youtube::YoutubeError::Network("dns".into()));
        assert_eq!(offline.recovery, Recovery::TryAgain);
        assert!(
            offline.message.starts_with("Could not reach YouTube"),
            "{}",
            offline.message
        );

        let revoked = failure_for(&youtube::YoutubeError::Api {
            status: 401,
            message: "Invalid Credentials".into(),
            reason: Some("authError".into()),
        });
        assert_eq!(revoked.recovery, Recovery::SignInAgain);
        assert!(
            revoked.message.contains("no longer accepts"),
            "{}",
            revoked.message
        );

        // Never signed in is not the same problem as a revoked token, even
        // though the fix is the same button. It has its own variant, so the
        // mapping never depends on the wording of a message.
        let signed_out = failure_for(&youtube::YoutubeError::NotSignedIn);
        assert_eq!(signed_out.recovery, Recovery::SignInAgain);
        assert!(
            signed_out.message.starts_with("Not signed in"),
            "{}",
            signed_out.message
        );

        // Quota has to name the real limit, not repeat Google's wording.
        let quota = failure_for(&youtube::YoutubeError::Api {
            status: 403,
            message: "The request cannot be completed because you have exceeded your quota.".into(),
            reason: Some("quotaExceeded".into()),
        });
        assert_eq!(quota.recovery, Recovery::WaitForReset);
        assert!(
            quota.message.contains("100 video uploads per day"),
            "{}",
            quota.message
        );
        assert!(!quota.message.to_lowercase().contains("quota exceeded"));
        assert!(!quota.message.contains("403"), "{}", quota.message);

        let missing = file_missing_failure(Path::new("/tmp/gone.mp4"));
        assert_eq!(missing.recovery, Recovery::ExportAgain);
        assert!(
            missing.message.contains("no longer on disk"),
            "{}",
            missing.message
        );

        let large = too_large_failure(300 * 1024 * 1024 * 1024);
        assert_eq!(large.recovery, Recovery::ShorterFile);
        assert!(large.message.contains("256 GiB"), "{}", large.message);

        let channel = failure_for(&youtube::channel_not_eligible());
        assert_eq!(channel.recovery, Recovery::FixChannel);
        assert!(
            channel.message.contains("cannot take uploads"),
            "{}",
            channel.message
        );
        assert!(!channel.message.contains("403"), "{}", channel.message);

        // A stale playlist is a step failure, not a network one: the sentence
        // written for it survives the mapping instead of becoming "could not
        // reach YouTube".
        let stale = failure_for(&youtube::YoutubeError::PlaylistStep(
            "That playlist is no longer on this channel.".into(),
        ));
        assert_eq!(stale.recovery, Recovery::RetryFinalize);
        assert_eq!(stale.message, "That playlist is no longer on this channel.");
        assert!(!stale.message.contains("reach YouTube"));

        // An unmapped refusal never leaks the status code into the copy.
        let other = failure_for(&youtube::YoutubeError::Api {
            status: 500,
            message: "backend error".into(),
            reason: None,
        });
        assert_eq!(other.recovery, Recovery::TryAgain);
        assert!(!other.message.contains("500"), "{}", other.message);
    }

    #[test]
    fn a_failure_offers_the_one_action_that_fits() {
        assert_eq!(Recovery::TryAgain.label(true), "Resume upload");
        assert_eq!(Recovery::TryAgain.label(false), "Try the upload again");
        assert_eq!(Recovery::SignInAgain.label(false), "Sign in again");
        assert_eq!(
            Recovery::WaitForReset.label(false),
            "Try again after the reset"
        );
        assert_eq!(
            Recovery::ExportAgain.label(false),
            "Export the sequence again"
        );
        assert_eq!(
            Recovery::ShorterFile.label(false),
            "Export a shorter sequence"
        );
        assert_eq!(
            Recovery::FixChannel.label(false),
            "Check the channel in Studio"
        );

        // Only the recoverable ones keep the state file.
        assert!(!Recovery::TryAgain.is_permanent());
        assert!(!Recovery::SignInAgain.is_permanent());
        for permanent in [
            Recovery::WaitForReset,
            Recovery::ExportAgain,
            Recovery::ShorterFile,
            Recovery::FixChannel,
        ] {
            assert!(permanent.is_permanent());
        }
    }

    #[test]
    fn a_transfer_failure_offers_no_finalize_retry() {
        let mut state = UploadState::starting(1_000);
        state.progress(400, None);
        state.fail_with(UploadFailure::new(
            "Could not reach YouTube",
            Recovery::TryAgain,
        ));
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
    fn an_empty_cache_asks_for_a_refresh_instead_of_fetching() {
        // Ticket 01: opening the screen does not touch the network, so the idle
        // picker says what to press rather than fetching behind the editor.
        let picker = PlaylistPicker::default();
        assert_eq!(
            picker.status_label(),
            "Press Refresh to load this channel's playlists."
        );
        assert!(!picker.is_failed());
    }

    #[test]
    fn the_last_choice_is_remembered_including_no_playlist() {
        let path = choice_file("round-trip");
        assert_eq!(
            read_playlist_choice(Some(&path)),
            None,
            "a fresh install has none"
        );

        write_playlist_choice(Some(&path), Some(&PlaylistChoice::Id("PL9".into())));
        assert_eq!(
            read_playlist_choice(Some(&path)),
            Some(PlaylistChoice::Id("PL9".into()))
        );

        write_playlist_choice(Some(&path), Some(&PlaylistChoice::NoPlaylist));
        assert_eq!(
            read_playlist_choice(Some(&path)),
            Some(PlaylistChoice::NoPlaylist),
            "an explicit \"No playlist\" is memory, not an empty file"
        );

        std::fs::write(&path, "not json").unwrap();
        assert_eq!(read_playlist_choice(Some(&path)), None);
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
                       choose another playlist and use Retry finalize."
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
        let shown = state.error().unwrap_or_default();
        assert!(shown.contains("Refresh"), "{shown}");
    }
}
