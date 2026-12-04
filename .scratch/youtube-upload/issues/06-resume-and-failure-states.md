# 06: Resume across restart, failure states, keybinding

**What to build:** Durability. Persist `{ session_uri, bytes_sent, total_bytes, file_path, metadata, phase }` to `~/Library/Application Support/Video Cropper/upload.json` (atomically, after each chunk) and offer **Resume upload** on launch when an unfinished session is found. Resume probes with an empty `PUT` and `Content-Range: bytes */<total>`; `308` plus `Range: bytes=0-N` resumes at `N+1`; `404` means the session expired and the transfer restarts from zero with a clear message. Add the `⌘U` binding, the cheat-sheet row and the failure copy: no network, token revoked, quota exhausted (100 uploads/day, 100/minute), file missing, upload rejected as too large (256 GiB). Also gate the action on the channel being able to upload at all, so a rejection reads as a channel problem.

**Blocked by:** 03, 04

**Status:** ready-for-agent

- [ ] An interrupted app relaunch offers Resume and continues from the recorded offset.
- [ ] An expired session (404) restarts cleanly and says so.
- [ ] Each failure mode in the spec maps to one plain-language message and one recovery action.
- [ ] A quota rejection says the daily upload limit is 100 per project, not "quota exceeded".
- [ ] `⌘U` and the cheat-sheet row are covered by the existing keymap tests.
- [ ] The upload state file is removed on success, on cancel and on permanent failure, and never contains a token.
