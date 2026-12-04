use std::path::PathBuf;
use std::time::Duration;

use crate::upload::*;
use crate::youtube;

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
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            UploadPhase::Idle => "idle",
            UploadPhase::Starting => "starting",
            UploadPhase::Uploading => "uploading",
            UploadPhase::Finalizing => "finalizing",
            UploadPhase::Done => "done",
            UploadPhase::Failed => "failed",
        }
    }

    pub(crate) fn from_str(text: &str) -> Option<Self> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::upload::test_support::*;
    use crate::youtube::{FinalizeEvent, FinalizeStep};
    use std::path::{Path, PathBuf};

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

    /// A record file unique to this test binary, cleaned first so a rerun
    /// starts from nothing.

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
}
