# 04: Finalize — metadata, visibility, thumbnail

**What to build:** The step that turns a completed transfer into a correct video. Once `201` returns the video id, call `videos.update?part=snippet,status` with the **full** objects the app wants to end up with: `snippet.title`, `snippet.description`, `snippet.categoryId`, and `status.privacyStatus: "unlisted"`, `status.embeddable: true`, `status.publicStatsViewable: true`, `status.license: "youtube"` — because `videos.update` clears every omitted property and resets `embeddable`/`publicStatsViewable` to `false`. Then `thumbnails.set` with the cover JPEG when `cover_path` exists (≤ 50 MiB), then hand off to 05 for the playlist. Present it as one **Applying details…** phase with per-step status lines; a failure keeps the uploaded video and offers **Retry finalize**.

**Blocked by:** 03

**Status:** ready-for-agent

- [ ] The update body sends the complete `snippet` and `status` objects, and a test asserts the JSON shape so fields cannot be silently omitted.
- [ ] A successful finalize leaves the video `unlisted` and embeddable on a channel where embed defaults were never touched.
- [ ] The cover JPEG from `cover_path` becomes the thumbnail; the screen shows it as applied.
- [ ] A `4xx` from `thumbnails.set` is reported as a non-fatal step: the video stays, the retry is offered, the transfer is never repeated.
- [ ] Retry finalize re-runs only the failed step.
- [ ] The Done state shows the watch URL, the Studio URL and the local file path.
