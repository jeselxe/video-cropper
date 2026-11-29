# In-app preview playback

Status: ready-for-agent
Type: feature

## Problem Statement

Today the Crop & Trim preview is a still-frame viewer. Every seek spawns `ffmpeg`, writes a PNG to
disk and swaps the image, so scrubbing is a series of expensive snapshots rather than a preview.
To actually watch the selected range, the editor presses **Play Preview** and a separate `ffplay`
window opens on top of the app.

That breaks the editing loop in concrete ways:

- The editor cannot see the crop box against moving footage. They judge the crop on a still, then
  leave the app to watch the result.
- The `ffplay` window is a second application with its own transport, volume and window focus.
  Keeping the In/Out range, crop and playhead in sync with it is manual.
- There is no audio in the app, so the editor cannot check whether the action they trimmed lands
  on the right beat of the commentary or crowd sound.
- On large match footage (5K HEVC) `ffplay` drops frames and drifts out of sync; the README already
  notes A/V drift caused by decoding the full-size source in real time.
- Scrubbing a five-minute clip with the arrow keys or the timeline can pile up decode requests and
  temp files, so the picture lags behind the playhead.

The editor wants the preview and the timeline to behave as one instrument: press Space, watch the
selected range with sound, drag the playhead and see frames follow, and trust that what is playing
is the cropped, trimmed result that will be exported.

## Solution

Add **in-app preview playback** to the Crop & Trim screen.

The preview stage becomes a real player. **Space** plays from the playhead to the Out point with
audio; pressing it again pauses. **J/K/L** provide rewind, pause and fast-forward. The playhead
moves during playback, the selected In/Out range stays visibly bounded, and the picture shows the
cropped result while playing (the full frame with the crop box while paused). **Home/End**,
clicking the timeline and the existing fine-seek keys continue to work, but now update the picture
through a frame cache instead of a new PNG per request.

Audio plays through the system output and stays locked to the picture. Scrubbing is responsive:
while the pointer is down the app shows fast, lower-resolution frames, then settles on a full
preview frame when it is released. Late frames are dropped rather than slowing the clock down.

When a source cannot decode in real time (large 4K/5K footage, HEVC on older hardware), the app
automatically builds a low-resolution preview of the selected range in the background, shows its
progress in the existing status strip, and then plays that preview smoothly. The proxy is cached
in the temp directory and rebuilt only when the source, crop or range changes.

The external `ffplay` route remains available as a deliberate fallback action, but it is no longer
what Space does.

## User Stories

1. As a sports editor, I want to press Space and watch the selected range inside the app, so that I
   can judge the clip without switching to another window.
2. As a sports editor, I want the preview to play with sound, so that I can confirm the action
   lands on the commentary or crowd beat I intended.
3. As a sports editor, I want the preview to start at the playhead and stop at the Out point, so
   that what I watch is exactly the clip I am about to export.
4. As a sports editor, I want the playhead to move while the preview plays, so that I always know
   where I am in the source.
5. As a sports editor, I want the preview to show the cropped result during playback, so that I can
   see the framing I will export rather than the full camera frame.
6. As a sports editor, I want the paused preview to show the full frame with the crop box, so that
   I can adjust the framing against the whole picture.
7. As a sports editor, I want Space to pause and resume at the same position, so that I can stop on
   a moment and look at it.
8. As a sports editor, I want playback to stop cleanly at the Out point, so that it never spills
   into footage I excluded.
9. As a sports editor, I want a loop control, so that I can watch a short action repeatedly while
   tuning In/Out.
10. As a sports editor, I want J, K and L to rewind, pause and fast-forward like other editors, so
    that my existing muscle memory works.
11. As a sports editor, I want the left/right and shift-left/shift-right seeks to keep working
    during playback, so that I can jump around without leaving the keyboard.
12. As a sports editor, I want Home and End to jump to the range boundaries, so that I can return
    to the start or end of the clip quickly.
13. As a sports editor, I want to click or drag on the timeline to scrub, so that I can find an
    action visually.
14. As a sports editor, I want scrubbed frames to appear immediately, so that the picture never
    feels detached from the playhead.
15. As a sports editor, I want dragging to use a fast lower-resolution preview and settle on a
    sharp frame when I release, so that scrubbing stays responsive on large footage.
16. As a sports editor, I want repeated passes over the same moment to reuse cached frames, so that
    scrubbing back and forth does not restart decoding each time.
17. As a sports editor, I want audio to start, pause and seek together with the picture, so that
    they never drift apart.
18. As a sports editor, I want the audio to stay in sync over a long playback, so that I can trust
    what I am hearing against what I am seeing.
19. As a sports editor, I want a mute and volume control, so that I can preview without disturbing
    anyone.
20. As a sports editor, I want playback to continue silently if no audio device is available, so
    that a missing device never blocks my edit.
21. As a sports editor, I want late video frames to be dropped instead of slowing playback, so that
    the clock stays honest even when the source is heavy.
22. As a sports editor, I want the app to detect when a source cannot play in real time, so that I
    am not left guessing why the preview stutters.
23. As a sports editor, I want the app to build a low-resolution preview of the selected range
    automatically, so that heavy footage becomes watchable without manual transcoding.
24. As a sports editor, I want to see the preview build’s progress, so that I know whether to wait
    or keep scrubbing.
25. As a sports editor, I want to cancel a preview build, so that I am not stuck waiting on a long
    render.
26. As a sports editor, I want the proxy to be reused on later plays, so that I only pay the build
    cost once.
27. As a sports editor, I want the proxy to rebuild when I change the crop or the In/Out range, so
    that it always matches what I will export.
28. As a sports editor, I want the proxy to be thrown away when the source file changes, so that I
    never watch stale footage.
29. As a sports editor, I want changing In/Out during playback to be handled gracefully, so that
    playback stops or clamps instead of running past the new boundary.
30. As a sports editor, I want dragging the crop box during playback to pause first, so that I do
    not fight a moving picture while framing.
31. As a sports editor, I want a clear error in the status area when a source cannot be decoded, so
    that I know whether the problem is the file or the app.
32. As a sports editor, I want the last good frame to stay on screen when decoding fails, so that I
    do not lose my place.
33. As a sports editor, I want the external `ffplay` preview to remain available as a fallback, so
    that I can compare against the old path or work around a codec ffmpeg handles differently.
34. As a sports editor, I want the preview to work only in Crop & Trim, so that Space never starts
    audio while I am editing a cover or a concat sequence.
35. As a sports editor, I want the keyboard cheat sheet to show the new transport keys, so that I
    can discover them without reading the README.
36. As a sports editor, I want playback to stop and release resources when I close the window, so
    that no `ffmpeg` processes or audio streams are left behind.
37. As a sports editor, I want no temporary PNG frames left in the temp directory after a session,
    so that repeated use does not fill the disk.
38. As a sports editor, I want a noticed “no file loaded” state in the preview stage, so that I know
    what to do before any transport controls respond.
39. As a sports editor, I want the preview to remember where I paused when I come back from another
    tab, so that switching to Concat or Cover does not lose my place.
40. As a sports editor, I want playback quality controls that let me trade sharpness for smoothness,
    so that I can choose the right preview for my machine.
41. As a sports editor, I want the frame cache to stay within a bounded amount of memory, so that a
    long session does not slow the whole app down.
42. As a sports editor, I want the app to finish a scrub on the frame under the pointer even if
    earlier requests are still running, so that the picture matches where I released.
43. As a sports editor, I want to pull a full-resolution still at the playhead with F, so that I can
    inspect detail that the moving preview does not need to carry.
44. As a developer, I want playback decisions isolated from the UI and from `ffmpeg`, so that the
    clock, range, drop and sync behaviour can be tested without a window or a real process.
45. As a developer, I want the preview engine to expose one command/update boundary, so that the
    UI and the decoder can evolve without rewriting the tests.

## Implementation Decisions

### Scope of the change

- Only the **Crop & Trim** screen gains playback. **Concat** and **Cover** are untouched.
- The preview continues to target 640×360. Export is untouched: the clip export still uses the
  existing crop/trim arguments and `libx264`.
- No project schema, saved file or settings format changes. The only new persisted artefact is a
  disposable proxy cache in the system temp directory.

### Backend stays ffmpeg

- `ffmpeg` and `ffprobe` remain external subprocesses. No codec crate, libav binding, wgpu
  compositor or pure-Rust decoder is added.
- The decoder adapter requests **raw BGRA frames** on stdout at a fixed preview rate, because
  gpui's render images are BGRA and the UI can therefore avoid a per-pixel channel swap.
- Input seeking (`-ss` before the input) is used for fast starts. Exactness is not required for
  preview; a difference of one frame is acceptable.
- Crop and range filters are applied in the decoder pipeline while playing. Paused stills use the
  full frame so the crop box remains meaningful.
- Crop dimensions are clamped to even values for the yuv420 decoder path.
- Each playback session owns its child process and kills it when stopped, superseded or dropped.
  A bounded queue between the reader thread and the engine provides backpressure; the reader never
  buffers the whole clip in memory.

### The single test seam: a headless preview engine

- A new **preview engine** module owns all playback decisions: transport state, playhead position,
  range and loop handling, frame selection, late-frame drops, scrubbing cache, audio-master sync
  and proxy state.
- The engine is UI-agnostic and process-agnostic. It depends on three injected ports:
  - a **clock** port exposing monotonic time;
  - a **frame source** port that opens a source for a range and crop at a requested quality, yields
    decoded raw frames with presentation timestamps, and reports source capabilities such as
    dimensions, codec, duration, whether a proxy is being prepared and its progress;
  - an **audio sink** port that starts, pauses, resumes and stops playback from a source range,
    reports its current media position, and exposes mute and volume.
- The production adapters are the ffmpeg frame source, the system audio sink and the real clock.
  Tests substitute a manual clock, a scripted frame source and a scriptable audio sink. This is the
  one new seam; the UI is deliberately not tested at view level.
- The engine’s public contract is expressed as operations and observable updates, not as rendered
  UI:
  - **Commands:** load a source, set the range, set the crop, play, pause, toggle, stop, seek to a
    time, seek by a delta, set loop, set mute, set volume, set preview quality, tick the clock,
    cancel a proxy build.
  - **State:** stopped, playing or paused, plus the current position, the current range and whether
    a proxy is required or being built.
  - **Update:** on each tick the engine returns the current state, the position, at most one frame
    to display, a count of frames dropped since the previous update, proxy progress and an
    optional error.
- The engine holds decoded frames as raw BGRA buffers, not GPU images. The UI adapter converts the
  frame it is about to show into a render image and releases the previous one. This keeps GPU
  resources on the UI side and keeps the engine’s cache testable and bounded.
- The production frame source implements real-time capability detection: a short decode benchmark
  or a conservative threshold based on pixel count and codec decides whether the source can stream
  directly or needs a proxy. The engine consumes the result; it does not measure by itself.
- The production audio sink prebuffers a short amount (about 150 ms) before starting so that the
  first frames do not stutter.

### Clock, frame selection and drop policy

- The playhead position is a floating-point media time in seconds, not the integer-tick clock
  FilmCraft uses. Preview accuracy of one frame is sufficient and avoids introducing a new time
  type across the app.
- While playing, the target position advances from the session start. When audio is active, the
  audio position is the master clock; otherwise the monotonic clock is. The difference is corrected
  by selecting a frame nearer to the master position, not by slowing the clock.
- On each tick the engine selects the newest decoded frame whose presentation timestamp is at or
  before the target. Older queued frames are discarded and counted as dropped. If no frame has
  arrived yet, the engine keeps the last frame and reports an underrun; it never blocks the UI.
- A pause holds the position. A resume continues from that position rather than from where the
  decoder happened to stop.
- Reaching the Out point (or the end of the source) pauses playback and leaves the playhead at the
  boundary. Looping returns to the In point instead.
- If the audio position and the target position differ by less than roughly one frame, no action is
  taken. Between one frame and a quarter second, the frame selection follows the audio. Beyond a
  quarter second, the engine requests a hard resync from the audio position rather than repeating
  or skipping a long run of frames.

### Scrubbing and frame cache

- Paused frame requests go through the engine. Requests are quantised to roughly 100 ms and served
  from an in-memory LRU keyed by source identity, display size, crop and quantised time.
- The cache stores raw BGRA frames and is bounded by total bytes (target about 96 MB, roughly one
  hundred 640×360 frames). Eviction is by least recent use.
- While a timeline drag is in progress, the engine requests low-resolution frames (about half the
  preview size). On release it requests and displays a full preview frame for the final position.
- Only the newest pending scrub request matters. Older in-flight requests are cancelled or ignored
  when a newer position arrives.
- The cache is cleared when the source, crop or preview quality changes. It is not used for live
  playback.
- The `F` / Pull Frame action remains: it forces a full-resolution still at the playhead and
  bypasses the moving preview.

### Audio

- Audio is decoded by a second ffmpeg process as interleaved 48 kHz stereo f32 samples and written
  into a ring buffer feeding the system output.
- Playback start, pause, stop and seek control both pipelines. A seek restarts both at the new
  position instead of trying to reposition a stale buffer.
- Pause pauses the output stream; resume restarts from the paused position. This is deliberately
  simpler than keeping a paused stream alive.
- Volume and mute scale samples in the audio adapter. Muting does not stop the clock.
- If the audio device cannot be initialised or the file has no audio stream, playback continues
  silently and the status area reports that audio is unavailable. Audio failure never blocks
  video.

### Proxy preview

- A source needs a proxy when its pixel count or measured decode throughput cannot sustain the
  preview frame rate. The default threshold is 4K-class sources, with a measured-throughput check
  as the deciding signal.
- The proxy covers only the selected In/Out range and is generated at 640×360 with H.264, an
  ultrafast preset, a short GOP and moderate quality. It carries an audio track so the same
  pipeline handles sound.
- Generation runs off the UI thread, reports progress through the existing status strip, and is
  cancellable. Only one build runs at a time.
- While the proxy builds, the app continues to serve still frames and attempts direct playback at a
  reduced rate; it does not freeze the editor.
- The proxy cache lives in the system temp directory, keyed by source identity (canonical path,
  size and modification time), crop rectangle, range and preview size. A content key change creates
  a new file; stale files are swept on startup using the existing temp cleanup.
- When the build finishes, playback switches to the proxy transparently and keeps the current
  position. The status area marks the preview as a proxy and offers the quality choice.
- If proxy generation fails, the app falls back to direct playback and reports the error.

### UI integration and interactions

- The preview stage displays either the current engine frame or an empty state. The empty state
  explains that a source must be opened before transport controls respond.
- A transport row in the Crop & Trim screen provides play/pause, stop, loop, mute/volume, playback
  quality and a proxy-build cancel action. The existing timeline playhead follows the engine
  position.
- While playing, the stage shows the cropped output letterboxed in the 640×360 stage. While paused
  or scrubbing, it shows the full frame with the crop box and handles.
- Dragging the crop box, dragging the crop handles or editing In/Out while playing pauses playback
  first. Releasing and pressing play starts a fresh session with the new crop and range.
- The UI polls the engine on a short timer only while playing or while a proxy is building, and
  stops polling when idle so a parked preview does not wake the app continuously.
- The UI releases the previous render image whenever it swaps frames. It must not accumulate one
  texture per decoded frame.

### Keyboard and commands

- The existing `PlayPreview` command becomes a toggle: Space plays from the playhead or pauses if
  already playing. The external `ffplay` action is renamed and kept as a separate, non-Space
  command available from the transport row.
- Add `Rewind` (J), `Pause` (K) and `FastForward` (L) commands. K pauses; J and L step playback rate
  or seek backward/forward in a way consistent with the engine’s simple clock. The exact rate set
  is an implementation detail, but the keys must be discoverable and must not conflict with
  existing bindings.
- Existing seek, Home/End, In/Out and Pull Frame bindings keep their behaviour. In/Out changes
  clamp to the current duration and to each other as they do today.
- Space and transport commands only act on the Crop & Trim tool. They do nothing on Concat or
  Cover.
- The cheat sheet and README are updated from the same binding table so the new keys always appear.

### Error handling and lifecycle

- A missing, unreadable or undecodable source leaves the preview in an error state with an
  actionable message in the status area; transport controls are disabled.
- A decode failure during playback pauses the engine, keeps the last frame on screen and reports
  the error. The editor can seek or retry.
- Closing the window, switching sources, changing the crop or changing the range stops the session
  and kills both child processes.
- The engine owns no global state; independent instances (for tests or multiple windows later) do
  not interfere.

## Testing Decisions

### What makes a good test here

Tests drive the preview engine through its public commands and assert the visible consequences:
the reported state, position, selected frame and errors after advancing a manual clock or feeding
scripted frames. They do not assert on private caches, ffmpeg argument strings, thread counts or
which process was spawned. A test should read as a description of what the editor sees: “playing
from the In point stops at the Out point”, “a late frame is dropped rather than delaying the
playhead”, “pausing then resuming continues from the same position”.

Tests must be deterministic: a manual clock, no sleeps, no real subprocesses, no audio device. The
frame source and audio sink fakes are hand-written small types, in keeping with the repo’s choice to
avoid a mocking framework and to test pure functions directly.

### Modules and surfaces covered

- **Preview engine core:** transport transitions, range and loop boundaries, tick-driven frame
  selection, late-frame dropping, pause/resume position, seek while playing and paused, In/Out and
  crop edits during playback, error states.
- **Frame cache:** quantised keys, least-recently-used eviction, byte budget, invalidation on
  source/crop/quality change. Tested through the engine’s frame-request behaviour, not by reaching
  into the cache.
- **Frame selection and sync maths:** newest-frame-at-or-before-target, underrun behaviour, audio
  drift thresholds and hard-resync request. Implemented as small pure helpers behind the engine so
  they are covered by the same seam.
- **Proxy decision and cache keys:** source needs proxy / does not; key changes when crop, range or
  source identity changes; key is stable for identical inputs. These are pure decisions exposed
  through engine updates (`proxy required`, `proxy preparing`, progress, `proxy ready`).
- **Keymap:** the existing `keys` tests are extended for the renamed toggle and the new J/K/L
  bindings, and the existing “every cheat-sheet row has a binding” guard keeps the sheet honest.

### Cases to cover at the seam

- Play from the playhead starts in the playing state and reports increasing positions as the clock
  advances.
- Playback stops exactly at the Out point and reports the paused state at that position.
- Loop playback returns to In instead of pausing.
- Pause holds the position; resume continues from it.
- Seek while playing restarts the session at the new position and does not leave the old frame as
  the current one.
- Seek while paused updates the selected frame without entering the playing state.
- Requests coalesce: after several rapid seeks, only the newest position is displayed.
- A frame that arrives after the target time is dropped and counted, while the position keeps
  advancing.
- No frame available yet keeps the last frame and reports an underrun without blocking the tick.
- The newest frame at or before the target is chosen when several are queued.
- Changing In/Out while playing clamps or stops at the new boundary.
- Changing crop while playing pauses the engine and invalidates the cache.
- Audio-master playback selects the frame nearest the audio position and requests a hard resync
  beyond the drift threshold.
- Audio unavailable still plays video and reports the condition.
- A source marked as needing a proxy reports preparing progress and switches to ready without
  losing the current position; a failed build reports a fallback error.
- Proxy keys differ for different crops, ranges and source identities, and match for identical
  inputs.
- The cache evicts by byte budget and keeps the recently used frame.
- Errors pause playback, retain the last frame and are surfaced in the update.

### Prior art

- The keymap tests in the existing keys module are the model: small table-driven tests over pure
  functions, with a guard that every advertised shortcut is actually bound.
- The worker/streaming helpers show the repo’s preference for polling a slot from the UI thread
  rather than blocking; the engine follows that pattern and is tick-driven, which is what makes the
  tests deterministic.
- There are no existing integration or rendering tests. This feature intentionally adds no new
  integration harness, keeping the seam count at one.

### Manual verification (not automated)

- 1080p H.264 with audio: play, pause, seek, loop, mute; confirm lip-sync and that the playhead and
  audio stay together for at least five minutes.
- 4K H.264: confirm direct playback is smooth and the proxy is not triggered unnecessarily.
- 5K HEVC: confirm the proxy is triggered, progress is visible, playback is smooth afterwards, and
  a second play reuses the cached proxy.
- No-audio file, missing audio device, and an unsupported/corrupt file: confirm silent playback and
  clear errors.
- Thirty-minute clip: confirm memory stays bounded and temp files are cleaned.
- Window close during playback and during a proxy build: confirm no leftover `ffmpeg` processes.

## Out of Scope

- Pure-Rust H.264/HEVC/ProRes/AAC decoders, a wgpu compositor, GPU colour pipelines, effects,
  transitions, keyframes, multicam, or any of FilmCraft’s engine internals.
- Multi-track timeline playback, clip compositing, titles, captions, markers or scopes.
- Playback preview inside the Concat or Cover screens.
- Waveforms, audio scrubbing sound, audio meters, loudness measurement or audio effects.
- Frame-accurate integer-tick timekeeping; preview tolerates ±1 frame.
- Hardware-decoder integration beyond what ffmpeg already selects automatically.
- Persisting the proxy cache across machines or cleaning it from a settings UI.
- Changing the export pipeline, its encoding settings or its progress reporting.
- View-level or visual-regression tests for the gpui interface.
- A general-purpose media abstraction beyond the preview engine’s ports.

## Further Notes

### Relationship to FilmCraft

FilmCraft gets its preview feel from four properties: playback inside the app, one clock for sound
and picture, decoded frames available immediately while scrubbing, and proxies for footage that
cannot decode live. This spec implements those four properties with ffmpeg as the backend. It does
not attempt FilmCraft’s codec or compositor stack; that would be a different, much larger project.

### Hardware reality

Measured on the current development machine (Intel Haswell i5-4250U, ffmpeg 6.0):

- 4K H.264 decodes and scales to preview size at roughly 1.25× realtime.
- 5K HEVC decodes at roughly 0.73× realtime in software, and VideoToolbox does not accelerate HEVC
  on this generation of hardware.

The proxy path is therefore not optional polish for the 5K match footage described in the README;
it is what makes the feature usable on the current machine. The proxy threshold and throughput
check must be calibrated against real match footage during implementation, not only synthetic
tests.

### Seam decision

The single new seam is the preview engine’s command/update boundary with the clock, frame-source
and audio-sink ports. The existing keymap seam is reused for shortcut changes. No view-level test
harness is added. This was the recommended seam in the planning discussion and the user proceeded
with the issue tracker setup rather than requesting a different seam.

### Existing planning document

The earlier feasibility document in the repo remains as background on FilmCraft, benchmarks and
alternatives. This spec is the implementation contract and supersedes it where they differ.
