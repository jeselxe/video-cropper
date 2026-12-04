# 05: Playlist picker and filing

**What to build:** The playlist part of the screen. Fetch the channel's playlists with `playlists.list?part=snippet&mine=true&maxResults=50` (1 unit), cache `{id, title}` in Application Support, and show them in a picker with a **Refresh** action and a **No playlist** option. On finalize, `playlistItems.insert?part=snippet` with `snippet.playlistId` and `snippet.resourceId { kind: "youtube#video", videoId }`. Adding to a playlist is not a reason to fail the whole upload: it is its own retryable step, like the thumbnail.

**Blocked by:** 02, 04

**Status:** done

- [x] The picker lists existing playlists with their titles and remembers the last choice as the default.
- [x] **No playlist** is a valid, sticky choice and skips the insert call.
- [x] A stale cached playlist that no longer exists produces a readable error and offers Refresh, not a silent failure.
- [x] A video in a playlist is never left `public` by this feature.
- [x] The playlist step is skipped when the upload was cancelled before finalize.

## Comments

Implemented on `feat/youtube-upload` (merge `4907455`), then reviewed on two axes and fixed in `c9d830b`, `6d247a9`, `90c53d9`, `3e252ca`, `c4bcc80`, `a07ea2d`.

Verification: `cargo test` 191 passing, `cargo fmt --check` clean. The behaviour is covered by offline tests at the transport seam; **no end-to-end run against a live YouTube channel was performed** (this machine has no Google credentials), so the OAuth consent, real ingest limits and thumbnail acceptance remain unverified against the service.
