# GPUI Cropper Demo

A native desktop port of the Video Cropper UI built with **GPUI** (the Zed UI
framework). It drives local `ffmpeg` / `ffprobe` / `ffplay` processes for
cropping, trimming, concatenating clips and generating match covers — no
bundled encoder, no server, no Python for the video tabs.

The original Tauri + React app lives in the repository root; this crate
(`gpui-demo/`) is a self-contained, single-window alternative.

## Running

```sh
cd gpui-demo
cargo run
```

Requirements:

- `ffmpeg`, `ffprobe` and `ffplay` on `PATH`
- **Cover tab only:** `pipenv` plus the renderer in `../cover-generator`
  (it installs Pillow into its own venv on first use)

## Tools

| Tab | What it does |
| --- | --- |
| **Crop & Trim** | Open a video, scrub the timeline, drag the crop box, set In/Out, play the selected range in the app with sound and a Full/Fast quality toggle (`ffplay` remains a fallback), then export a cropped clip with `libx264`. |
| **Concat** | Add clips, reorder them, preview the sequence as a clip strip, then stream-copy concatenate (`-c copy`). |
| **Cover** | Pick teams, scores, matchday, date, competition and a background, then render a 1280×720 cover through the Python renderer. |

Everything that shells out runs on a worker thread and reports back through the
UI executor, so the window keeps painting during an export. The status bar and
the thin progress strip under the toolbar follow the active job.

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
  media.rs     probe / frame worker / seeking / playback
  crop.rs      Crop & Trim tab
  concat.rs    Concat tab, concat export with progress
  cover.rs     Cover tab, Python renderer bridge
  export.rs    ffmpeg clip export + shared -progress parsing
  model.rs     shared types and design tokens
  widgets.rs   buttons, panels, timeline, progress bar
  utils.rs     time formatting, duration probing, temp cleanup
```

## Tests

```sh
cd gpui-demo && cargo test
```

The keymap is covered by unit tests: plain bindings, modifier variants,
deliberately blocked combos (`alt`, unbound `⇧`/`⌘` variants) and a guard that
every cheat-sheet row actually has a keystroke bound to it.
