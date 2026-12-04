# Video Cropper

A native desktop clip-preparation tool for sports editors, built with **GPUI**
(the Zed UI framework). It drives local `ffmpeg` / `ffprobe` / `ffplay`
processes for cropping, trimming, concatenating clips and generating match
covers — no bundled encoder and no server.

The app is macOS-first. The previous Tauri + React implementation has been
removed; this Rust application is now the product.

## Running

```sh
cargo run
```

Requirements:

- `ffmpeg`, `ffprobe` and `ffplay` on `PATH`
- **Cover tab only:** `pipenv` plus the renderer in `cover-generator/`
  (it installs Pillow into its own venv on first use)
- **Upload only:** your own Google OAuth client JSON at
  `~/Library/Application Support/Video Cropper/youtube-client.json` (see
  [YouTube upload](#youtube-upload))

## Packaging a macOS app

`scripts/bundle-mac.sh` builds `Video Cropper.app` with
[`cargo-bundle`](https://github.com/burtonageo/cargo-bundle) (>= 0.12, same tool
Zed uses for `Zed.app`):

```sh
cargo install cargo-bundle --locked   # once
scripts/bundle-mac.sh                 # release build, ad-hoc signed
scripts/bundle-mac.sh -o              # ...and open it
scripts/bundle-mac.sh -d              # debug build
scripts/bundle-mac.sh -t aarch64-apple-darwin
```

The bundle lands in `target/release/bundle/osx/Video Cropper.app`. For a
build that can leave this machine, sign with a Developer ID identity (hardened
runtime + timestamp; notarization is still up to you):

```sh
MACOS_SIGNING_KEY="Developer ID Application: Name (TEAMID)" scripts/bundle-mac.sh
```

Everything the bundle contains is declared in `Cargo.toml` under
`[package.metadata.bundle]` and `[package.metadata.bundle.osx]`:

| Path | Role |
| --- | --- |
| `resources/AppIcon.icns` | app icon; rebuild from `app-icon.png` with `scripts/make-icon.sh` |
| `resources/info/*.plist` | Info.plist fragments: TCC usage strings, supported platforms |
| `resources/video-cropper.entitlements` | hardened-runtime entitlements |
| `cover-generator/**` | copied to `Contents/Resources/cover-generator` (no `output/`, `.venv/`, `__pycache__/`) |

Two runtime differences from `cargo run`:

- The renderer inside the bundle is read-only, so on first launch it is copied
  to `~/Library/Application Support/Video Cropper/cover-generator` and always
  run from there (Pillow venv and generated covers included). Delete that
  folder to re-seed it from the bundle.
- Apps opened from Finder inherit a minimal `PATH`, so `main()` appends
  `/opt/homebrew/bin`, `/usr/local/bin` and `/opt/local/bin` to find `ffmpeg`,
  `ffprobe`, `ffplay` and `pipenv`.

## Tools

| Tab | What it does |
| --- | --- |
| **Crop & Trim** | Open a video, scrub the timeline, drag the crop box, set In/Out, play the selected range in the app with sound and a Full/Fast quality toggle (`ffplay` remains a fallback), then export a cropped clip with `libx264`. |
| **Concat** | Add clips, reorder them, preview the sequence as a clip strip, then stream-copy concatenate (`-c copy`) — and upload the finished file to YouTube without leaving the app. |
| **Cover** | Pick teams, scores, matchday, date, competition and a background, then render a 1280×720 cover through the Python renderer. |

Everything that shells out runs on a worker thread and reports back through the
UI executor, so the window keeps painting during an export. The status bar and
the thin progress strip under the toolbar follow the active job.

## Preview playback

The Crop & Trim preview is a real player backed by the headless engine in
`src/preview.rs`:

- **Playback** runs inside the preview stage with audio from a `cpal` output
  sink. The audio position is the master clock; late frames are dropped.
- **Scrubbing** uses a byte-bounded LRU of decoded frames and requests lower
  resolution stills while the playhead is held.
- **Heavy footage** (4K HEVC and larger) automatically builds a 640×360
  H.264/AAC proxy of the selected range in the background. Proxies are cached
  in the system temp directory and reused until the source, crop or range
  changes.

## YouTube upload

A finished concat becomes uploadable from inside the app: **Upload to YouTube**
in the Concat Export panel (or <kbd>⌘</kbd><kbd>U</kbd>) opens a screen
pre-filled from the Cover tab — the rendered cover as the thumbnail, a
`HOME 2-1 AWAY · J{ n} · {competition}` title, a description skeleton and the
match date.

- **Visibility** is **Oculto (unlisted)** by default, `private` as the other
  choice. There is no `public`: publishing stays a deliberate action in Studio.
- **Playlist** lists the channel's existing playlists by title, remembers the
  last choice and always offers **No playlist**. The list comes from a cache, so
  opening the screen never touches the network; **Refresh** is the only call.
- **Start upload** transfers on a worker thread with bytes, percentage and an
  ETA, so the title and description stay editable while the file moves. The
  insert is always `private`; the chosen visibility, the thumbnail and the
  playlist are applied in one finalize step once YouTube returns the video id.
- A failure keeps the uploaded video and offers **Retry finalize** (only the
  cheap calls are repeated). A dropped connection, or a quit mid-transfer or
  mid-finalize, is picked up on the next launch: **Resume upload** continues
  the same session, **Retry finalize** finishes the details.
- The Done state shows the watch URL, the Studio link and the local file.

Nothing credential-shaped is written by the app: the refresh token lives in the
macOS Keychain (service `com.jesusgallego.video-cropper`, account `youtube`) and
the OAuth client file is one you save yourself. Use a **Personal**-mode client:
it authorises only the Google account that created the project, which is what a
local tool wants. See `docs/youtube-delivery.md` for the API notes behind it.

## Keyboard shortcuts

Press <kbd>?</kbd> anywhere to open the built-in cheat sheet; it is generated
from the same table that resolves the keystrokes (`src/keys.rs`), so it always
shows what is actually bound.

### Global

| Keys | Action |
| --- | --- |
| <kbd>?</kbd> | Show / hide the shortcut sheet |
| <kbd>Esc</kbd> | Close the sheet, team menu, date picker or score field |
| <kbd>⌘</kbd><kbd>1</kbd> | Switch to **Crop & Trim** |
| <kbd>⌘</kbd><kbd>2</kbd> | Switch to **Concat** |
| <kbd>⌘</kbd><kbd>3</kbd> | Switch to **Cover** |
| <kbd>⌘</kbd><kbd>O</kbd> | Open a video (Crop) / add clips (Concat) |
| <kbd>⌘</kbd><kbd>E</kbd> | Export clip (Crop) / export sequence (Concat) / generate cover (Cover) |
| <kbd>⌘</kbd><kbd>U</kbd> | Open the YouTube upload screen for the finished sequence (Concat) |

On Windows and Linux <kbd>⌘</kbd> means <kbd>Ctrl</kbd> (`Modifiers::secondary`).

### Crop & Trim

| Keys | Action |
| --- | --- |
| <kbd>Space</kbd> | Play or pause the cropped range in the preview stage |
| <kbd>J</kbd> / <kbd>L</kbd> | Rewind / fast-forward 1 s |
| <kbd>K</kbd> | Pause playback |
| <kbd>F</kbd> | Pull the preview frame at the playhead |
| <kbd>I</kbd> | Set **In** to the playhead |
| <kbd>O</kbd> | Set **Out** to the playhead |
| <kbd>←</kbd> / <kbd>→</kbd> | Seek back / forward 1 s |
| <kbd>⇧</kbd><kbd>←</kbd> / <kbd>⇧</kbd><kbd>→</kbd> | Seek back / forward 0.1 s |
| <kbd>Home</kbd> / <kbd>End</kbd> | Jump to range start / end |

### Concat

| Keys | Action |
| --- | --- |
| <kbd>⌘</kbd><kbd>O</kbd> | Add clips to the sequence |
| <kbd>←</kbd> / <kbd>→</kbd> | Move the selected clip earlier / later |
| <kbd>↑</kbd> / <kbd>↓</kbd> | Select the previous / next clip |
| <kbd>⌫</kbd> or <kbd>⌦</kbd> | Remove the selected clip |
| <kbd>⌘</kbd><kbd>E</kbd> | Export the sequence |
| <kbd>⌘</kbd><kbd>U</kbd> | Upload the exported sequence to YouTube |

### Cover

| Keys | Action |
| --- | --- |
| <kbd>B</kbd> / <kbd>⇧</kbd><kbd>B</kbd> | Next / previous background |
| <kbd>S</kbd> | Swap home and away (scores swap with them) |
| <kbd>T</kbd> | Toggle strict mode |
| <kbd>G</kbd> | Generate the cover |

While a score or matchday field is focused it owns the keyboard: only digits,
<kbd>⌫</kbd>, <kbd>Enter</kbd> and <kbd>Esc</kbd> are handled, so typing a score
can never trigger a shortcut.

## Layout

```
src/
  main.rs      window setup, keystroke routing
  app.rs       CropPreview state, root render, overlays
  keys.rs      BINDINGS table, command dispatch, cheat sheet
  bg.rs        worker-thread + foreground-poll helpers
  child.rs     killable child-process sessions
  media.rs     probe / frame worker / seeking / playback adapter
  preview.rs   headless preview engine: transport, cache, audio, proxy state
  audio.rs     cpal output sink and PCM decoder
  proxy.rs     background preview proxy builder
  crop.rs      Crop & Trim tab
  concat.rs    Concat tab, concat export with progress
  cover.rs     Cover tab, Python renderer bridge
  youtube/     YouTube Data API client (http, oauth, keychain, session, transfer,
               finalize, playlists) behind a thin `youtube.rs` facade
  upload/      Upload screen (form, playlists, state, failure, record, view)
               behind a thin `upload.rs` facade
  export.rs    ffmpeg clip export + shared -progress parsing
  model.rs     shared types and design tokens
  widgets.rs   buttons, panels, timeline, progress bar
  utils.rs     time formatting, duration probing, temp cleanup, bundle paths
cover-generator/  Python cover renderer (shipped as a bundle resource)
resources/    app icon, Info.plist fragments, entitlements
scripts/      make-icon.sh, bundle-mac.sh
docs/          architecture notes and agent workflow docs
.scratch/      local issue tracker (specs and tickets)
```

## Tests

```sh
cargo test
```

The preview engine is covered at its command/update seam with a manual clock,
scripted frame source and scriptable audio sink. The keymap is covered by unit
tests: plain bindings, modifier variants, deliberately blocked combos (`alt`,
unbound `⇧`/`⌘` variants) and a guard that every cheat-sheet row actually has a
keystroke bound to it.
