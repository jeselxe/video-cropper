use std::path::{Path, PathBuf};

use crate::youtube;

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::upload::test_support::*;
    use crate::upload::*;
    use crate::youtube::{FinalizeEvent, FinalizeStep};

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
