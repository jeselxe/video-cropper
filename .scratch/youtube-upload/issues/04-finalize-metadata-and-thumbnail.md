# 04: Finalize — metadata, visibility, thumbnail

**What to build:** The step that turns a completed transfer into a correct video. Once `201` returns the video id, call `videos.update?part=snippet,status` with the **full** objects the app wants to end up with: `snippet.title`, `snippet.description`, `snippet.categoryId`, and `status.privacyStatus: "unlisted"`, `status.embeddable: true`, `status.publicStatsViewable: true`, `status.license: "youtube"` — because `videos.update` clears every omitted property and resets `embeddable`/`publicStatsViewable` to `false`. Then `thumbnails.set` with the cover JPEG when `cover_path` exists (≤ 50 MiB), then hand off to 05 for the playlist. Present it as one **Applying details…** phase with per-step status lines; a failure keeps the uploaded video and offers **Retry finalize**.

**Blocked by:** 03

**Status:** done

- [x] The update body sends the complete `snippet` and `status` objects, and a test asserts the JSON shape so fields cannot be silently omitted.
- [x] A successful finalize leaves the video `unlisted` and embeddable on a channel where embed defaults were never touched.
- [x] The cover JPEG from `cover_path` becomes the thumbnail; the screen shows it as applied.
- [x] A `4xx` from `thumbnails.set` is reported as a non-fatal step: the video stays, the retry is offered, the transfer is never repeated.
- [x] Retry finalize re-runs only the failed step.
- [x] The Done state shows the watch URL, the Studio URL and the local file path.

## Comments

Implemented on `feat/youtube-upload` (merge `70f852e`), then reviewed on two axes and fixed in `c9d830b`, `6d247a9`, `90c53d9`, `3e252ca`, `c4bcc80`, `a07ea2d`.

Verification: `cargo test` 191 passing, `cargo fmt --check` clean. The behaviour is covered by offline tests at the transport seam; **no end-to-end run against a live YouTube channel was performed** (this machine has no Google credentials), so the OAuth consent, real ingest limits and thumbnail acceptance remain unverified against the service.
