# 06: Automatic proxy preview for heavy footage

**What to build:** Smooth playback for sources that cannot decode in real time. The frame source reports source capabilities and whether a proxy is required; when it is, the app builds a 640×360 H.264/AAC proxy of only the selected In/Out range in the background, shows progress in the status strip, allows cancellation and switches playback to the proxy without losing the current position. The proxy is stored in the system temp directory, reused on later plays, invalidated when the source, crop or range changes, and swept on startup.

**Blocked by:** 02, 04

**Status:** ready-for-agent

- [ ] A source whose pixels or measured decode throughput cannot sustain the preview frame rate is detected as needing a proxy; a source that can play directly is not proxied unnecessarily.
- [ ] The proxy covers only the selected In/Out range, carries both picture and sound, and is built off the UI thread with visible progress and a working cancel action.
- [ ] When the build completes, playback switches to the proxy transparently and keeps the current position; the status area identifies the preview as a proxy.
- [ ] A second play of the same source, crop and range reuses the cached proxy; changing the source identity, crop or range creates a new key and rebuilds.
- [ ] Stale proxy files are removed on startup, and a failed or cancelled build falls back to direct playback with a clear error.
- [ ] While a proxy builds, the editor can still seek and see still frames; the app does not freeze.
- [ ] Engine tests cover proxy-required decisions, proxy cache-key stability for identical inputs, key changes for different inputs, preparing progress, readiness and build failure.

