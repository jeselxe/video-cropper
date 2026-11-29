# 07: Playback edge cases and resource lifecycle

**What to build:** The cross-cutting behaviour an editor hits in real use. Dragging the crop box or its handles while playing pauses the session so the editor is not fighting a moving picture; editing In/Out during playback clamps or stops at the new boundary. A missing, unreadable or undecodable source leaves an actionable error, while a decode failure during playback pauses and keeps the last good frame. Closing the window, switching sources or changing the crop or range stops both pipelines, releases audio and leaves no child processes or temp files behind. The empty state explains what to do before transport controls respond.

**Blocked by:** 02, 03, 04, 05, 06

**Status:** ready-for-agent

- [ ] Dragging the crop box or a crop handle while playing pauses playback; the next play uses the new crop.
- [ ] Editing In or Out while playing clamps the position or pauses at the new boundary instead of running past it.
- [ ] A missing, unreadable or undecodable source shows an actionable error and disables transport controls; the empty state is shown before any source is opened.
- [ ] A decode or audio failure during playback pauses the engine, keeps the last frame visible and surfaces the error without blocking the UI.
- [ ] Closing the window, switching sources, or changing the crop or range kills both child processes, releases the audio output and clears the frame cache.
- [ ] No orphan `ffmpeg` processes or temporary preview frames remain after a session.
- [ ] Engine tests cover crop-edit and range-edit transitions during playback, error transitions retaining the last frame, and stop-on-source-change.
- [ ] The manual verification matrix passes: 1080p H.264 with audio, 4K H.264 direct playback, 5K HEVC proxy build and reuse, no-audio file, missing audio device, corrupt file and a thirty-minute clip with bounded memory.

