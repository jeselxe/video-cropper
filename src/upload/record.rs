use std::path::{Path, PathBuf};

use crate::upload::*;
use crate::youtube;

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::upload::test_support::*;
    use crate::youtube::{FinalizeEvent, FinalizeStep};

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
}
