# 05: Transport keys, loop and discoverability

**What to build:** The complete transport surface for Crop & Trim. J, K and L provide rewind, pause and fast-forward in the style editors already know; a loop control repeats the In/Out range instead of pausing at Out; Home and End jump to the range boundaries during playback. The transport row gains play/pause, stop, loop and mute/volume controls, and the external `ffplay` action is visibly a fallback. The cheat sheet and README are generated from the same binding table so the new keys are discoverable, and Space does nothing on Concat or Cover.

**Blocked by:** 02, 04

**Status:** ready-for-agent

- [ ] J, K and L are bound and behave during playback: K pauses, J and L rewind or advance consistently with the engine's clock.
- [ ] The loop control repeats the selected range from In after reaching Out, without changing the In/Out bounds.
- [ ] Home and End jump to In and Out while playing or paused.
- [ ] Space and the transport commands do nothing while Concat or Cover is the active tool.
- [ ] The transport row exposes play/pause, stop, loop and mute/volume, and the external `ffplay` action is available as an explicit fallback.
- [ ] The cheat sheet and README list the new transport keys from the binding table.
- [ ] Existing keymap tests are extended for the renamed toggle and the new J/K/L bindings, and the guard that every cheat-sheet row has a bound keystroke still passes.

