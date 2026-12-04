# 06: Resume across restart, failure states, keybinding

**What to build:** Durability. Persist `{ session_uri, bytes_sent, total_bytes, file_path, metadata, phase }` to `~/Library/Application Support/Video Cropper/upload.json` (atomically, after each chunk) and offer **Resume upload** on launch when an unfinished session is found. Resume probes with an empty `PUT` and `Content-Range: bytes */<total>`; `308` plus `Range: bytes=0-N` resumes at `N+1`; `404` means the session expired and the transfer restarts from zero with a clear message. Add the `⌘U` binding, the cheat-sheet row and the failure copy: no network, token revoked, quota exhausted (100 uploads/day, 100/minute), file missing, upload rejected as too large (256 GiB). Also gate the action on the channel being able to upload at all, so a rejection reads as a channel problem.

**Blocked by:** 03, 04

**Status:** done

- [x] An interrupted app relaunch offers Resume and continues from the recorded offset.
- [x] An expired session (404) restarts cleanly and says so.
- [x] Each failure mode in the spec maps to one plain-language message and one recovery action.
- [x] A quota rejection says the daily upload limit is 100 per project, not "quota exceeded".
- [x] `⌘U` and the cheat-sheet row are covered by the existing keymap tests.
- [x] The upload state file is removed on success, on cancel and on permanent failure, and never contains a token.

## Comments

Implemented on `feat/youtube-upload` (merge `13598e5`), then reviewed on two axes and fixed in `c9d830b`, `6d247a9`, `90c53d9`, `3e252ca`, `c4bcc80`, `a07ea2d`.

Verification: `cargo test` 191 passing, `cargo fmt --check` clean. The behaviour is covered by offline tests at the transport seam; **no end-to-end run against a live YouTube channel was performed** (this machine has no Google credentials), so the OAuth consent, real ingest limits and thumbnail acceptance remain unverified against the service.
