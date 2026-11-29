# 01: Route still previews through a testable preview engine

**What to build:** Make paused previews the first vertical slice of the new preview engine. Opening a source, clicking the timeline, seeking with the arrow keys, Home/End and pulling a still with F all go through a headless engine that is fed by a clock port and a frame-source port. The production frame source returns raw BGRA frames in memory instead of writing PNG files, and the Crop & Trim view renders the engine's current frame. Playback is not added yet; this slice exists to make the later playback work easy and to establish the one test seam.

**Blocked by:** None (can start immediately)

**Status:** ready-for-agent

- [ ] Opening a source, clicking the timeline, fine/coarse seeking, Home/End and Pull Frame still show the same frames as today.
- [ ] Preview frames travel through the engine as raw BGRA buffers; no per-seek PNG or other frame file is written.
- [ ] The engine is UI-agnostic and depends on injected clock and frame-source ports; the production adapters are the real clock and the ffmpeg source.
- [ ] Engine tests drive a manual clock and a scripted frame source and cover seek, newest-frame selection, empty-source state and cancellation of superseded requests.
- [ ] The view converts only the frame it displays into a render image and releases the previous render image on every swap; repeated seeking leaves memory bounded.
- [ ] The preview still reports the existing loading, empty and error states, and Space keeps its current external-preview behaviour until the transport ticket lands.

