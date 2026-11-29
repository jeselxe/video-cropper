# 03: Responsive timeline scrubbing with a frame cache

**What to build:** Scrubbing that keeps the picture under the playhead. Decoded frames are kept in a byte-bounded least-recently-used cache keyed by source identity, crop, preview quality and quantised time. While the timeline is being dragged the engine requests fast lower-resolution frames; on release it requests and displays a full preview frame for the final position. Rapid seeks coalesce so earlier requests cannot overwrite the released position.

**Blocked by:** 01

**Status:** ready-for-agent

- [ ] Dragging the timeline updates frames continuously, and the frame for the released position is the one left on screen.
- [ ] Frames decoded while the pointer is down use a lower preview resolution; the released frame uses the full preview resolution.
- [ ] Repeated passes over the same moment reuse cached frames instead of starting a new decode each time.
- [ ] Several rapid seek requests resolve to the newest position; stale results are ignored.
- [ ] The cache is bounded by total bytes and evicts least-recently-used frames; the engine's observable behaviour stays within the bound.
- [ ] The cache is cleared when the source, crop or preview quality changes, and no temporary frame files are left behind.
- [ ] Engine tests cover cache keying and reuse, LRU eviction under the byte budget, seek coalescing and invalidation on source/crop/quality change.

