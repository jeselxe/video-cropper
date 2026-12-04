# YouTube upload

Status: done
Type: feature

## Problem Statement

The Concat tab ends at a local MP4. The editor then leaves the app, opens YouTube Studio, creates
the video, waits for the browser upload, and fills in title, description, visibility and playlist
by hand — repeating the same metadata work the app already knows (teams, score, matchday, date,
competition) and re-picking the cover JPEG the Cover tab just rendered.

None of that is editing work. It is transcription, and every field is an opportunity to publish
the wrong clip publicly or forget the playlist.

## Solution

When a concat export succeeds, the finished file becomes **uploadable from inside the app**.
The Concat panel grows a second action next to **Export sequence**: **Upload to YouTube**.

Choosing it opens an **Upload screen** that is pre-filled from state the app already holds:

- **Thumbnail** — the rendered cover in `cover_path`, shown as the thumbnail preview. If there is
  no cover yet, the screen says so and offers **Generate cover**.
- **Title** — `HOME 2-1 AWAY · J{ n} · {competition}` style, editable.
- **Description** — an editable skeleton built from home/away, score, matchday, date and
  competition.
- **Playlist** — a picker over the channel's existing playlists (no playlist creation).
- **Visibility** — **Oculto (unlisted)** by default, `private` selectable. Never `public` from
  this screen.

Pressing **Start upload** begins transferring the file immediately and does not block the screen:
the editor keeps typing the description while bytes move. The upload runs on a worker thread with
the existing progress pattern (`bg::run_streaming`), so the window keeps painting.

Because YouTube only mints the video id once the transfer completes, the metadata the editor
finishes *after* starting is applied **in one finalize step** the moment the upload returns:
`videos.update` (final title/description/visibility), then `thumbnails.set` (the cover JPEG), then
`playlistItems.insert` (the chosen playlist). Until that finalize step the video is `private`, so
nobody can ever see a half-configured upload.

The screen ends in a **Done** state with the watch URL, an **Open in Studio** button, and the local
file path, and it survives an app restart mid-upload by resuming the same resumable session.

## Decisions

1. **Resumable `videos.insert`, not RTMP.** The deliverable is a normal video on the channel, not
   a live broadcast. Resumable upload survives a dropped connection; a live push does not, and
   must run in real time (`-re`). See `docs/youtube-delivery.md`.
2. **`private` at insert, `unlisted` at finalize.** Omitting `status.privacyStatus` defaults to
   `public` ([videos.insert](https://developers.google.com/youtube/v3/docs/videos/insert)), so the
   insert body always sets it explicitly, and the safe value is the one that hides an in-flight,
   half-described video.
3. **Edits made during the transfer are applied once, at the end.** The insert body is sent before
   the bytes (`POST ...?uploadType=resumable` with the `video` resource,
   [resumable upload protocol](https://developers.google.com/youtube/data/guides/using_resumable_upload_protocol)),
   so anything typed afterwards has to travel in a later call. One `videos.update` at finalize is
   simpler and cheaper than streaming metadata updates.
4. **Scope `youtube.force-ssl`.** It is the one scope accepted by all four calls; `youtube.upload`
   covers `videos.insert` and `thumbnails.set` but **not** `videos.update` or
   `playlistItems.insert` ([insert](https://developers.google.com/youtube/v3/docs/videos/insert),
   [thumbnails.set](https://developers.google.com/youtube/v3/docs/thumbnails/set),
   [videos.update](https://developers.google.com/youtube/v3/docs/videos/update),
   [playlistItems.insert](https://developers.google.com/youtube/v3/docs/playlistItems/insert)).
5. **OAuth client in Google's "Personal" mode.** Personal-mode projects are limited to the single
   Google Account that created them, require no app verification, are not subject to the 100-user
   cap, and — unlike an External project in **Testing** — are not subject to the seven-day refresh
   token expiry ([Manage app audience](https://support.google.com/cloud/answer/15549945)). An
   External/Testing client would force re-consent every week, which for a local tool is a bug.
6. **Refresh token in the macOS Keychain**, session state in Application Support. Nothing
   credential-shaped goes in `docs/`, the repo, or the app bundle.

## Traps this spec is deliberately paying for

- **`videos.update` clears what you omit.** `part=snippet` requires *both* `snippet.title` and
  `snippet.categoryId`; `status.embeddable` and `status.publicStatsViewable` reset to `false` when
  the `status` part is sent without them ([videos.update](https://developers.google.com/youtube/v3/docs/videos/update)).
  The finalize call therefore sends the full `snippet` and `status` objects it wants to end up
  with, not a diff. Otherwise every uploaded clip is non-embeddable.
- **The video id does not exist before `201 Created`.** Thumbnail and playlist work is strictly
  post-transfer ([Step 4](https://developers.google.com/youtube/data/guides/using_resumable_upload_protocol)).
- **Resume needs `Content-Range`.** Probe with an empty `PUT` and `Content-Range: bytes */<total>`;
  `308` returns `Range: bytes=0-N`, resume at `N+1`; `404` means the session expired and the
  transfer restarts. Chunk sizes must be multiples of 256 KB.
- **`notifySubscribers`** is a query parameter, not a body field. Send `false`; the video is
  unlisted, so a subscriber ping is not wanted and could fire on the visibility change.

## User Stories

1. As a sports editor, I want the app to offer to upload the sequence the moment the concat
   finishes, so that I do not have to find the file and open a browser.
2. As a sports editor, I want the title, description, thumbnail and playlist pre-filled from the
   cover I already generated, so that I only correct what is wrong.
3. As a sports editor, I want to start the upload and keep editing the description while it
   transfers, so that configuration time is not wasted waiting.
4. As a sports editor, I want the video to stay hidden until the metadata and thumbnail are
   applied, so that no viewer ever sees an unfinished entry.
5. As a sports editor, I want the upload marked **Oculto** and filed into an existing playlist, so
   that publishing it is a deliberate later action.
6. As a sports editor, I want to see bytes transferred and an ETA, so that I can decide whether to
   keep working or leave the machine.
7. As a sports editor, I want a dropped connection to resume where it stopped, so that a 90-minute
   upload is not lost.
8. As a sports editor, I want the finished screen to give me the watch URL and a Studio link, so
   that I can finish publishing from where I am.
9. As a sports editor, I want an upload that fails at finalize (thumbnail too large, playlist
   permission) to keep the uploaded video and offer **Retry finalize**, so that I do not re-send
   gigabytes.
10. As a sports editor, I want a failed upload to tell me what failed in plain language, so that I
    know whether the file, the network, the token or the channel is at fault.

## Interface

- `src/youtube.rs` — API client: OAuth (Personal-mode loopback flow, PKCE), token cache in
  Keychain, resumable session init/probe/upload, `videos.update`, `thumbnails.set`,
  `playlists.list`, `playlistItems.insert`. No GPUI types; testable against a recorded response.
- `src/upload.rs` — the screen: field state, prefill from cover fields, worker wiring through
  `bg::run_streaming`, `UploadState { phase, bytes_sent, bytes_total, video_id, error, … }`.
- `src/app.rs` — `concat_output: Option<PathBuf>` (currently the export path is moved into the
  worker and dropped), `upload: Option<UploadState>`, `youtube_auth: Option<AuthState>`,
  `show_upload: bool`.
- `src/concat.rs` — keep the output path on success; `Upload to YouTube` action in the right-hand
  Export panel, enabled only when `concat_output` exists and no upload is running.
- `src/keys.rs` — `⌘U` opens the upload screen on Concat; add the cheat-sheet row (the binding test
  guards that every row is bound).
- `src/model.rs` — additive state only; `ExportState` stays file-shaped.

## Non-goals

- RTMP / live broadcasting (documented as Option A in `docs/youtube-delivery.md`, not built).
- Scheduling or `publishAt`, public visibility, Shorts.
- Creating or reordering playlists, editing an already-uploaded video's metadata.
- Uploading anything other than the most recent concat export (no batch queue).
- Bundling OAuth credentials: the client id/secret live in the user's config, not in the bundle.

## Open questions

- Whether a visibility change from `private` to `unlisted` sends a subscriber notification despite
  `notifySubscribers=false`. Not stated in the API reference; verify against a real upload before
  promising silence.
- Whether `thumbnails.set` succeeds while the freshly uploaded video is still processing for
  non-Shorts videos. The reference only warns about Shorts
  ([thumbnails.set](https://developers.google.com/youtube/v3/docs/thumbnails/set)); treat a `4xx`
  here as retryable and keep the video.
- Which `categoryId` to use. Resolve **Sports** once via `videoCategories.list` (1 unit) and cache
  it rather than hard-coding a numeric id.

## Slices

`issues/01-output-handoff-and-upload-screen.md`, `issues/02-oauth-personal-mode.md`,
`issues/03-resumable-transfer.md`, `issues/04-finalize-metadata-and-thumbnail.md`,
`issues/05-playlist-picker.md`, `issues/06-resume-and-failure-states.md`.

## Delivery

All six tickets landed on `feat/youtube-upload` and were reviewed on the standards and spec axes; findings are fixed in the follow-up commits (`fix(upload)`, `refactor(youtube)`, `refactor(upload)`, `docs`). `cargo test`: 191 passing.
