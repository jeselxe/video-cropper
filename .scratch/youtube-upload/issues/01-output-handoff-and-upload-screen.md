# 01: Keep the concat output and open an upload screen

**What to build:** `start_concat_export` currently moves the output path into the worker and forgets it. Keep it on `CropPreview` as `concat_output: Option<PathBuf>` and set it when the concat reports success. Add an **Upload to YouTube** action to the Concat Export panel, enabled only when `concat_output` is `Some` and no upload is running. Clicking it (or `⌘U`) opens an upload overlay with the file name, size, the cover thumbnail from `cover_path`, a title field, a description field, a playlist slot (empty for now) and a disabled **Start upload** button. `Esc` closes it. The overlay follows the existing block layout and design tokens.

**Blocked by:** —

**Status:** done

- [x] `concat_output` survives the export and is cleared when the sequence changes (add/move/remove clip).
- [x] The Concat panel shows **Upload to YouTube** only when there is a finished export.
- [x] `⌘U` opens the upload screen on Concat and the cheat sheet row exists (the keymap test passes).
- [x] The screen shows the concat file name, its size in MB/GB and the cover thumbnail when `cover_path` is set.
- [x] Opening the screen does not touch the network and does not require credentials.
- [x] Title and description fields accept typing, and the description supports multiple lines.
- [x] **Start upload** is visibly disabled until 02 and 03 land.

## Comments

Implemented on `feat/youtube-upload` (merge `fad279f`), then reviewed on two axes and fixed in `c9d830b`, `6d247a9`, `90c53d9`, `3e252ca`, `c4bcc80`, `a07ea2d`.

Verification: `cargo test` 191 passing, `cargo fmt --check` clean. The behaviour is covered by offline tests at the transport seam; **no end-to-end run against a live YouTube channel was performed** (this machine has no Google credentials), so the OAuth consent, real ingest limits and thumbnail acceptance remain unverified against the service.
