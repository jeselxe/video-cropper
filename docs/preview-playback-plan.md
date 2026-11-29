# In-app video preview — feasibility & plan

Status: **implemented**; kept as historical planning background. See `.scratch/in-app-preview-playback/spec.md` for the implementation contract.
Reference: [storytold/filmcraft](https://github.com/storytold/filmcraft) (Apache-2.0, pure-Rust NLE).

## Short answer

**Yes, we can get the same user-visible experience, but not by copying their stack.**

FilmCraft is an NLE built from the bitstream up: its own H.264/HEVC/ProRes/AAC decoders, a
wgpu compositor, a frame-accurate integer clock, a preview-render cache (ProRes proxies) and a
real-time audio engine. Reimplementing that is a multi-year project and is not what this demo
needs.

What makes FilmCraft's preview *feel* the way it does is simpler than the codecs:

1. playback happens **inside the app**, not in an external `ffplay` window;
2. **audio and video are driven by one clock**, so they stay in sync;
3. scrubbing shows **decoded frames immediately**, from a cache, without re-opening the file;
4. slow footage is played from a **low-resolution proxy** (their “Render Effects In to Out”
   preview cache) instead of decoding the 5K source live.

All four are achievable here while keeping `ffmpeg` as the decoder backend, which matches the
project's existing design (“no bundled encoder, shell out to ffmpeg”). The result is visually
equivalent for a crop/trim tool; only the implementation is different.

## What we have today

| Piece | Current behaviour | File |
| --- | --- | --- |
| Frame preview | one `ffmpeg` process per seek → PNG on disk → `img(path)` | `src/media.rs` |
| Playback | external `ffplay` window, separate process, no embed | `play_external_preview` |
| Scrubbing | coalesced requests, still one decode per request | `FrameWorker` |
| Crop overlay | gpui elements drawn on a 640×360 letterboxed still | `src/crop.rs` |
| Audio | none in-app (whatever `ffplay` does) | — |
| Clock | none; `current_time` only changes on click/keys | `src/app.rs` |

So today the preview is a **contact sheet**, not a player. That is the gap.

## Benchmark: can this machine decode in real time?

Measured here (MacBook Air, Intel i5-4250U Haswell 2C/4T, ffmpeg 6.0, VideoToolbox available),
synthetic `testsrc2` content (real camera footage is usually slower):

| Source | Operation | Result |
| --- | --- | --- |
| 4K H.264, 90 frames | decode → scale 640 wide → rawvideo | 2.4 s ≈ **1.25× realtime** |
| 5K HEVC, 48 frames @ 24 fps | same, software | 2.74 s ≈ **17.5 fps ≈ 0.73× realtime** |
| 5K HEVC, same | `-hwaccel videotoolbox` | 5.3 s — **no HEVC hardware on Haswell**, slower |

Conclusion: 1080p/4K H.264 can play directly at preview size. **5K HEVC (the 5312×2988 files
mentioned in the README) cannot play smoothly on this machine**, and no ffmpeg flag fixes that.
It needs a one-time low-res proxy, exactly the problem FilmCraft solves with rendered previews.

## Target experience (“like them”)

In the Crop & Trim tab, instead of “Frame” + external `ffplay`:

- **Space** = play/pause in the preview panel, with audio.
- Playhead moves in real time, respects **In/Out**, optional loop.
- **Scrub** = drag the playhead and see frames update at pointer speed, from a cache.
- Preview shows the **cropped result** while playing (what the export will look like); the crop
  box overlay stays available while paused.
- Drop-frame handling: if a frame is late, skip it rather than slow down the clock.
- External `ffplay` stays as a debug/fallback action.

Explicitly out of scope: multi-track compositing, effects, colour grading, GPU shaders,
frame-accurate integer ticks, pure-Rust codecs.

## Recommended architecture

Keep `ffmpeg`/`ffprobe` as subprocesses. Feed frames to gpui as `Arc<RenderImage>` (already
supported by `img()`), and add a playback clock plus an audio output.

```
                 UI thread (gpui) — CropPreview
      ┌──────────────────────────────────────────────────────┐
      │ playing, play_from, clock, latest_frame, audio_clock │
      │ crop overlay · transport · timeline · drop stats     │
      └──────────────▲───────────────────────┬───────────────┘
                     │ notify (cx)           │ start / stop / seek
                     │                       ▼
      ┌──────────────┴────────────┐   ┌───────────────────────────┐
      │ frame poller (60 Hz)      │   │ PlaybackSession           │
      │  pick frame for clock t,  │◄──│  reader thread:           │
      │  drop late frames, cache  │   │  ffmpeg stdout (bgra)     │
      └───────────────────────────┘   │  bounded queue (2–4)      │
                                      └────────────┬──────────────┘
                                                   │
                                      ┌────────────▼──────────────┐
                                      │ AudioOut (cpal)           │
                                      │  ffmpeg f32le stdout ring │
                                      └───────────────────────────┘
```

### Video path

```sh
ffmpeg -hide_banner -loglevel error \
  -ss <start> -i <file> \
  -vf "crop=<w>:<h>:<x>:<y>,scale=640:-2:flags=fast_bilinear,fps=30" \
  -f rawvideo -pix_fmt bgra -an -sn -dn pipe:1
```

- **`bgra` directly**, not `rgba`: gpui's `RenderImage` is BGRA, so this avoids a per-pixel swap
  in Rust.
- Fixed `fps=30` (or source fps, capped) makes the frames evenly spaced and the clock trivial.
- `-ss` **before** `-i` for fast input seek. A tiny inaccuracy is fine for preview.
- Reader thread reads exactly `640*360*4` bytes per frame into a `Bytes`/`Vec<u8>` and pushes to a
  `sync_channel(3)`. The bounded queue provides backpressure; ffmpeg blocks instead of buffering
  the whole file in RAM.
- Each new frame: `image::Frame::new(RgbaImage::from_raw(...))` (buffer is already BGRA, so build
  it via `RgbaImage`/`ImageBuffer` without conversion) → `Arc<RenderImage>`.
- **Important gpui detail:** `Window::paint_image` stores each `RenderImage` in the sprite atlas
  keyed by its `ImageId`. Creating one per frame without releasing the old one grows GPU memory
  (~0.9 MB/frame at 640×360 BGRA → ~27 MB/s at 30 fps). Call `cx.drop_image(old, None)` (or
  `window.drop_image`) when swapping, and keep only the current + cached frames.
- Clock: `play_from + elapsed_since_start`, snapped to `1/fps`. Poller at 60 Hz (or deferred
  16 ms) picks the newest frame whose PTS ≤ target; older queued frames are discarded. The clock
  never waits for the decoder.

### Paused scrubbing path

Reuse the existing coalescing worker, but have it return **raw bytes instead of a temp PNG**:

- quantize request time to ~100 ms and keep an LRU (say 48–96 frames, ~45–90 MB at 640×360) so
  dragging back and forth is instant and stops spawning ffmpeg per mouse move;
- while the mouse is down, decode at 320×180 (`-vf scale=320:-2`), then request the full preview
  frame on release;
- a single `ffmpeg -ss t -i file -frames:v 1` per cache miss is fine (current approach), no need
  for a long-lived decoder in v1.

### Audio path

Two viable options, in order of preference:

1. **`cpal` + raw PCM** (recommended). Second ffmpeg process:
   `-ss <start> -t <len> -i file -vn -ac 2 -ar 48000 -f f32le pipe:1`, reader thread → lock-free
   ring buffer (`ringbuf` crate) → `cpal` output stream. Pause = stop consuming + pause stream;
   seek = kill/restart both sessions at the new time. Start video and audio from the same
   `Instant`, then use the audio device's playback position as the master clock and nudge the
   video selection (drop/repeat at most one frame) to keep drift under ~20 ms.
2. **Pre-buffer the trimmed range** into memory at play time, then a `rodio` `Sink` with
   `try_seek`. Simpler, but memory is ~23 MB per stereo minute (f32) and play start is delayed
   by the extraction. Good fallback if streaming/cpal seams get fiddly.

If audio device init fails, play silently; never block playback on audio.

### Proxy path (needed for 5K HEVC / old hardware)

Mirror FilmCraft's preview cache at a much smaller scale:

- On first play of a source where a 2-second decode benchmark misses realtime (or source pixels
  > ~4K), generate a proxy of **just the In/Out range** at 640×360 (or 960×540), H.264,
  `-preset ultrafast -g 30 -crf 26`, to a temp file.
- Cache key: source path + size + mtime + crop rect + trim range + preview size; store under the
  system temp dir and sweep stale files with the existing `utils::clean_stale_temp_files`.
- Play the proxy through the same raw-frame path; regenerate on crop/trim change (debounced, or
  on next play rather than on every drag).
- Show progress in the existing status strip (“Building preview… 42%”); allow playback of the
  source meanwhile at reduced frame rate.
- Generation cost on this machine: roughly 0.7× realtime for 5K HEVC → a 2-minute clip takes
  ~3 minutes once. Make it explicit, cancellable, and only for the trimmed range.

## Work plan

### Phase 0 — spikes (1–2 days)

- Throwaway branch: swap 30 `Arc<RenderImage>` frames/s into an `img()` element and confirm
  no atlas leak (`drop_image`) and no UI stalls; measure CPU.
- Benchmark the real match footage (`ffprobe` + decode-to-null), with/without `-hwaccel`.
- Confirm `cpal` builds and plays a sine/PCM stream on this machine.
- Decide: audio in v1? proxy threshold?

**Exit:** numbers that choose direct playback vs proxy, and a yes/no on audio.

### Phase 1 — in-app playback without audio (3–5 days)

New `src/media/player.rs`:

- `PlaybackSession { child, rx, cancel, fps, start_time }` with `Drop` that kills the child.
- `PreviewFrame { pts, image: Arc<RenderImage> }`.
- `start_playback(from, to)`, `stop()`, `seek()`.
- Clock + 60 Hz poller updating `current_time`, `cx.notify()`, dropping stale frames.
- Render the live frame in `crop.rs` (`self.preview_frame`), dropping the previous image.
- Crop filter switch: full frame while paused, cropped+scaled while playing.
- Wire **Space** to play/pause, keep `F` for a still frame, keep external `ffplay` as a menu/
  debug action; update `keys.rs`, cheat sheet and README.

**Exit:** Space plays the trimmed range in the panel, playhead follows, pause freezes on the
right frame, memory flat over 5 minutes.

### Phase 2 — scrub cache & quality (2–3 days)

- In-memory frame cache keyed by quantized time; LRU eviction; drop images on eviction.
- Low-res decode while dragging; full-res on release.
- Remove PNG temp files from the preview path (`utils` cleanup can stay for other jobs).
- Optional: frame-step buttons/keys (`,` / `.`), loop toggle, playback speed 0.5×/1×.

**Exit:** dragging the playhead feels like a video editor, no `ffmpeg` storm, no temp files.

### Phase 3 — audio (2–4 days)

- `src/media/audio.rs`: ffmpeg PCM reader, ring buffer, `cpal` output, volume/mute.
- Shared transport: start/pause/stop/seek both pipelines; audio-master drift correction.
- Handle end-of-range, device change/failure, app close.

**Exit:** lip-sync feels correct on 1080p H.264; pausing and seeking do not leave stuck audio.

### Phase 4 — proxy cache for 5K HEVC (2–3 days, only if Phase 0 says needed)

- Proxy generator with progress via the existing streaming worker (`bg::run_streaming`).
- Cache index (JSON in temp dir), key hashing, invalidation, cleanup.
- Switch player input transparently to the proxy; UI badge “Preview quality: 640×360 proxy”.

**Exit:** 5K HEVC plays at 30 fps in the panel after a one-time render.

### Phase 5 — polish (1–2 days)

- Drop-frame counter, “preview quality” selector, loading/error states.
- Keyboard: `J/K/L`, `Space`, loop, in/out playback.
- Tests: clock/frame-selection unit tests, cache eviction, proxy key stability.
- README/architecture docs.

**Total:** ~9–15 focused days for video + audio + proxy. Skipping audio: ~1–1.5 weeks.

## Alternatives considered

| Option | Verdict |
| --- | --- |
| **ffmpeg subprocess → raw frames** (recommended) | Keeps current dependency model, no build changes, easy to debug, works on all platforms. |
| `ffmpeg-next` / libav bindings | In-process decode/seek is cleaner, but every user now needs ffmpeg **dev** libraries and a matching ABI; packaging cost is high for marginal gain here. |
| Pure-Rust decoders + wgpu compositor (FilmCraft) | Months of work, not justified for one-crop preview. |
| libmpv embedded | Gives playback/audio/hwdecode for free, but embedding an external render surface inside gpui is fragile and platform-specific. |
| Pre-render the cropped clip and open it in `ffplay` | What we do today; not in-app, not what was asked. |

## Risks and mitigations

| Risk | Mitigation |
| --- | --- |
| gpui texture atlas growth / VRAM leak | One live frame + LRU; explicit `drop_image` on every swap; soak test 10 min. |
| 5K HEVC slower than realtime | Automatic proxy for large sources; direct playback otherwise. |
| Video/audio drift from subprocess startup | Shared `Instant`, audio-master clock, drop/repeat at most one frame; restart both on seek. |
| ffmpeg CLI differences across builds | Pin the argument set we use, probe capabilities once, fail gracefully to still-frame mode. |
| `-ss` inaccuracy / odd crop dimensions | Input seek + `fps` filter; clamp crop to even width/height/x/y for yuv420. |
| UI stutter from 60 Hz `cx.notify()` | Only notify when a frame is actually due; pause poller when not playing; keep decode off-thread. |
| Temp proxy files accumulate | Content-hash names + mtime sweep on startup, same as current temp cleanup. |

## Decision points for the next session

1. **Audio in v1?** Recommended yes — it is most of what makes the preview feel “real”.
2. **Proxy generation acceptable?** On this hardware, yes for 5K HEVC; make it automatic and
   visible. For 1080p/4K H.264, direct playback should be enough.
3. **Crop while playing:** show the cropped output (recommended, matches export) or the full
   frame with the crop box? Could be a toggle; default to cropped output during play.
4. **Frame accuracy:** ±1 frame is fine for this tool; no need for FilmCraft's integer-tick clock.
