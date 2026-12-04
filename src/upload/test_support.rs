//! Fixtures shared by the upload tests: a record file unique to this test
//! binary, an interrupted transfer, and a playlist/load pair.

use std::path::PathBuf;

use crate::upload::*;
use crate::youtube;

pub(crate) fn record_file(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "vc-upload-record-{}-{name}.json",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&path);
    path
}

/// Ten megabytes, four of them already on YouTube's side.

pub(crate) fn interrupted_state() -> UploadState {
    let mut state =
        UploadState::starting(10_000_000).with_path(PathBuf::from("/tmp/palencia-leon.mp4"));
    state.session("https://upload.example/session/abc".into());
    state.progress(4_000_000, None);
    state
}

pub(crate) fn playlist(id: &str, title: &str) -> youtube::Playlist {
    youtube::Playlist {
        id: id.into(),
        title: title.into(),
    }
}

pub(crate) fn loaded(
    playlists: Vec<youtube::Playlist>,
    error: Option<&str>,
) -> youtube::PlaylistLoad {
    youtube::PlaylistLoad {
        playlists,
        error: error.map(str::to_string),
    }
}

pub(crate) fn choice_file(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "vc-playlist-choice-{}-{name}.json",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&path);
    path
}

pub(crate) fn finalized() -> UploadState {
    let mut state = UploadState::starting(1_000);
    state.local_path = Some(std::path::PathBuf::from("/tmp/palencia-leon.mp4"));
    state.progress(1_000, None);
    state.finalize("vid-1".into());
    state
}
