# 05: Playlist picker and filing

**What to build:** The playlist part of the screen. Fetch the channel's playlists with `playlists.list?part=snippet&mine=true&maxResults=50` (1 unit), cache `{id, title}` in Application Support, and show them in a picker with a **Refresh** action and a **No playlist** option. On finalize, `playlistItems.insert?part=snippet` with `snippet.playlistId` and `snippet.resourceId { kind: "youtube#video", videoId }`. Adding to a playlist is not a reason to fail the whole upload: it is its own retryable step, like the thumbnail.

**Blocked by:** 02, 04

**Status:** ready-for-agent

- [ ] The picker lists existing playlists with their titles and remembers the last choice as the default.
- [ ] **No playlist** is a valid, sticky choice and skips the insert call.
- [ ] A stale cached playlist that no longer exists produces a readable error and offers Refresh, not a silent failure.
- [ ] A video in a playlist is never left `public` by this feature.
- [ ] The playlist step is skipped when the upload was cancelled before finalize.
