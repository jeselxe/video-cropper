# 04: Audio playback locked to the picture

**What to build:** Sound in the Crop & Trim preview. An audio sink adapter decodes interleaved stereo PCM into a ring buffer and plays it through the system output, with a short prebuffer before the picture starts. Play, pause, stop and seek control both pipelines. The audio position becomes the master clock, with bounded drift correction and a hard resync beyond the threshold. Mute and volume work, and a missing audio device or an audio-less source falls back to silent playback with a clear status message.

**Blocked by:** 02

**Status:** ready-for-agent

- [ ] Audio starts, pauses, stops and seeks together with the picture and stays within roughly one frame of it over a five-minute playback.
- [ ] When audio is active its position drives frame selection; small drift corrects by frame choice, and large drift triggers a hard resync rather than a long run of repeated or skipped frames.
- [ ] Mute and volume affect the output without stopping or slowing the clock.
- [ ] A missing audio device, a file with no audio stream or an audio decoder failure still plays video silently and reports that audio is unavailable.
- [ ] Pausing holds both positions; resuming restarts audio from the paused position rather than resuming a stale buffer.
- [ ] Engine tests with a scriptable audio sink cover audio-master frame selection, drift thresholds, hard resync, pause/resume position and silent fallback.

