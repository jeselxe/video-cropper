# 02: Play/pause the selected range in-app

**What to build:** Playback inside the Crop & Trim preview stage. The production frame source becomes a streaming decoder with a bounded frame queue; the engine gains a wall-clock transport that selects the newest frame for the current position, drops late frames and stops at the Out point. Space toggles in-app playback from the playhead. The external `ffplay` preview remains available as a separate action rather than being what Space does.

**Blocked by:** 01

**Status:** ready-for-agent

- [ ] Space starts playback at the playhead inside the preview stage, and a second press pauses at the current position.
- [ ] The playhead advances while playing, and playback pauses at the Out point without spilling past it.
- [ ] Playing frames show the cropped result letterboxed in the preview stage; paused frames show the full frame with the crop box and handles.
- [ ] Late frames are discarded and counted as dropped instead of slowing the clock; an underrun keeps the last frame visible without blocking the UI.
- [ ] Seeking while playing restarts the decoder at the new position; seeking while paused updates the still frame without entering playback.
- [ ] Playback responds only on Crop & Trim; the external `ffplay` action is still reachable from the interface.
- [ ] Engine tests cover play, pause, resume-from-position, stop-at-Out, seek while playing, newest-frame selection and late-frame dropping.

