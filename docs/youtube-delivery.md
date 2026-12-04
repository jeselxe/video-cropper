# Delivering the concatenated clip to YouTube — options and constraints

Status: research note, nothing implemented. Written against the docs as published on
2026-12-04 (the YouTube Data API revision history is the authority for anything that moved
recently, and several things did).

## Short answer

**Yes, the app can hand the finished MP4 to YouTube without the user opening youtube.com — but
"direct" splits into two very different products, and only one of them fits a 30–90 minute
highlight reel.**

1. **Data API `videos.insert` with a resumable upload** delivers the *file* to the channel. It
   runs at whatever speed the uplink allows, needs only an OAuth token, produces a normal
   upload (privacy/description/thumbnail all settable through the API), and resumes after a
   dropped connection. This is the option that matches what the app already produces.
2. **Live Streaming API + RTMP push** avoids the upload entirely — but it is not an
   upload: the clip is *broadcast to an audience in real time*. `ffmpeg -f concat … -c copy -f flv
   rtmp(s)://…` does work with stream copy, at 1× real time, and the broadcast can be driven from
   `created → testing → live → complete` with API calls only (no YouTube Studio click). What it
   cannot do is make the video *available* faster than real time, and it drags in a second
   eligibility gate (live streaming must be enabled on the channel) plus a recording that
   YouTube archives as a by-product rather than as the deliverable.

The honest one-liner: **live is a distribution channel, upload is a delivery mechanism.** A
90-minute highlight reel that must simply appear on the channel should be uploaded. Live only
wins if the clip needs a live audience, chat, or a scheduled "watch together" moment.

## What the app has today

`src/concat.rs` writes a `file '…'` manifest and runs
`ffmpeg -f concat -safe 0 -i list.txt -c copy -y -progress pipe:2 -nostats out.mp4`
(`concat_clips`, `src/concat.rs:15`, ffmpeg spawn at `:28`), driven by
`export::stream_progress` which parses `-progress pipe:2` and computes `out_time / duration`.
`src/export.rs` produces the clips themselves with `-c:v libx264 -c:a copy` and **no
`-g`/`-keyint` settings** (`run_ffmpeg`, `src/export.rs:74`, encoder args at `:106`). Both
facts matter below.

Nothing in the tree speaks HTTP today: `Cargo.toml` has `gpui`, `rfd`, `serde`, `serde_json`,
`chrono`, `image`, `cpal` — no HTTP client and no OAuth code.

---

## Option A — RTMP live push (broadcast the concatenation)

### A.1 The API lifecycle (all of it, no Studio clicks)

The Live Streaming API is part of the Data API; `liveBroadcast`, `liveStream` and `cuepoint`
are the resources ([Live Streaming API overview](https://developers.google.com/youtube/data/live/getting-started)).
The documented happy path ([Life of a broadcast](https://developers.google.com/youtube/data/live/life-of-a-broadcast)):

| Step | Call | Notes |
| --- | --- | --- |
| 1 | `liveBroadcasts.insert` | Requires `snippet.title`, `snippet.scheduledStartTime`, `status.privacyStatus`. Returns the broadcast `id`, **which is also the YouTube video id**. |
| 2 | `liveStreams.insert` | Requires `snippet.title`, `cdn.ingestionType`, `cdn.frameRate`, `cdn.resolution`. Response carries `cdn.ingestionInfo.ingestionAddress` + `streamName` (+ the `rtmps…` variants). |
| 3 | `liveBroadcasts.bind` | `id` = broadcast, `streamId` = stream. One broadcast ↔ exactly one stream. |
| 4 | push the stream | Confirm `status.streamStatus == active` on the bound stream (`liveStreams.list`). |
| 5 | `liveBroadcasts.transition` | `broadcastStatus=testing`, then `live`, then `complete`. |
| 6 | poll | `testStarting` → `testing`, `liveStarting` → `live`; typically 5–10 s, "might take up to a minute". |

Answers to the obvious questions:

- **Can an API-created broadcast go live without a human in Studio?** Yes — step 5 is a plain
  API call, and `liveBroadcasts.transition` explicitly requires `status.streamStatus == active`
  on the bound stream rather than any operator action
  ([transition reference](https://developers.google.com/youtube/data/live/reference/rest/v3/liveBroadcasts/transition.md.txt)).
- **Is there an API auto-start?** Yes, but it is opt-in per broadcast:
  `contentDetails.enableAutoStart = true` means "start automatically when you start streaming
  video on the bound live stream", and `enableAutoStop` ends it "around one minute after the
  channel owner stops streaming"
  ([liveBroadcast resource](https://developers.google.com/youtube/data/live/reference/rest/v3/liveBroadcasts.md.txt)).
  The catch is ordering: `enableAutoStart` "can't be set to `true` before the testing stage
  because the test would actually cause the broadcast to start" — so a fully hands-off run is
  either *insert with enableAutoStart + start pushing* (skipping testing) or *transition to
  testing manually, then enable auto-start*.
- **`persistent` / `event` broadcast types: gone.** The v3 `liveBroadcast` schema has no
  broadcast-type field at all ([resource schema](https://developers.google.com/youtube/data/live/reference/rest/v3/liveBroadcasts.md.txt),
  and the [discovery document](https://www.googleapis.com/discovery/v1/apis/youtube/v3/rest)
  for revision 20261203 has no `broadcastType`). Modern equivalents are
  `contentDetails.recordFromStart` + `enableDvr`/`enableArchive` (recording behaviour) and
  `enableAutoStart`/`enableAutoStop` (hands-off lifecycle).

**Channel-side prerequisites for live** (this is the part that bites a personal tool):
you need "no live streaming restrictions in the past 90 days" and a verified channel, and
first-time enabling "may take up to 24 hours"
([get started with live streaming](https://support.google.com/youtube/answer/2853700),
[create a live stream with an encoder](https://support.google.com/youtube/answer/2907883)).
Upload has no equivalent gate.

Quota is not the constraint here: every live method costs 1 unit, against the shared
10,000 units/day bucket ([quota costs](https://developers.google.com/youtube/data/determine_quota_cost)).
The constraint is the channel permission, reported as `liveStreamingNotEnabled` /
`livePermissionBlocked` /
`concurrentBroadcastsExceedLimit` in the transition error table.

### A.2 The ffmpeg command shape

Because the concat list is already stream-copy material, the push is a muxer swap:

```bash
ffmpeg -hide_banner -nostdin \
  -re \
  -f concat -safe 0 -i list.txt \
  -map 0:v:0 -map 0:a:0 \
  -c copy \
  -flvflags no_duration_filesize \
  -f flv "rtmps://…/live2/<STREAM_NAME>"
```

(one-line equivalent for the already-concatenated file: `ffmpeg -re -i out.mp4 -c copy -f flv …`),
and add `-fflags +genpts` if the muxer complains about missing PTS — see the bullets, it is a
repair, not a default.

- `-re` is mandatory, not cosmetic: "Read input at native frame rate… It is useful for when
  flow speed of output packets is important, such as live streaming"
  ([ffmpeg main options](https://ffmpeg.org/ffmpeg.html#Main-options)). Without it ffmpeg
  shoves the whole file at the socket as fast as the disk allows; YouTube explicitly has a
  health issue type for that: `videoIngestionFasterThanRealtime`
  ([liveStream configuration issues](https://developers.google.com/youtube/data/live/reference/rest/v3/liveStreams)).
- `-f flv` + `rtmp(s)://host/app/streamkey` is the documented RTMP output shape; the stream key
  is the API's `streamName`, and the API itself tells you to concatenate
  `STREAM_URL/STREAM_NAME` ([ffmpeg rtmp protocol](https://ffmpeg.org/ffmpeg-protocols.html#rtmp),
  [liveStream resource](https://developers.google.com/youtube/data/live/reference/rest/v3/liveStreams)).
  RTMPS is the same thing over TLS on port 443 and is what YouTube recommends
  ([RTMPS guide](https://developers.google.com/youtube/data/live/guides/rtmps-ingestion)).
- `-bsf:v h264_mp4toannexb` is **not** needed in the concat case: the concat demuxer's
  `auto_convert` (default 1) already does exactly this — "the only conversion is adding the
  h264_mp4toannexb bitstream filter to H.264 streams in MP4 format"
  ([concat demuxer](https://ffmpeg.org/ffmpeg-formats.html#concat)). Verified locally: the
  filter is auto-inserted and the copy succeeds.
- `-flvflags no_duration_filesize` matches the muxer's own advice for live output
  ("Be used to non-seekable living stream")
  ([flv muxer](https://ffmpeg.org/ffmpeg-formats.html#flv)).
- `-fflags +genpts` ("Generate missing PTS if DTS is present") and `-max_interleave_delta` (the
  muxing-queue slack before libavformat stops waiting for a stream; "defaults to 10000000 (10
  seconds)", and `0` means "keep buffering until every stream has a packet" — the opposite of
  what a live push wants) are the two documented repair knobs for timestamp/interleaving
  trouble ([format options](https://ffmpeg.org/ffmpeg-formats.html#Format-Options)).
- `-c copy` means **the export's own GOP and bitrate must already satisfy YouTube**. They
  currently do not — see A.3 and the app section.

### A.3 What YouTube requires of the ingest stream

From the encoder settings page
([support.google.com/youtube/answer/2853702](https://support.google.com/youtube/answer/2853702)):

| Knob | YouTube's stated value |
| --- | --- |
| Protocol | RTMP / RTMPS |
| Video codec | H.264, H.265 (HEVC), AV1 |
| Frame rate | up to 60 fps |
| Keyframe interval | "Recommended 2 seconds / Do not exceed 4 seconds" |
| Audio codec | AAC or MP3 (5.1 only with AAC) |
| Audio sample rate | 44.1 kHz stereo; 48 kHz for 5.1 |
| Audio bitrate | 128 kbps stereo; 384 kbps 5.1 |
| Rate control | CBR |
| 1080p30 H.264 | 5 Mbps minimum, 14 Mbps recommended |
| 1080p60 H.264 | 6 Mbps minimum, 17 Mbps recommended |

The per-broadcast fields you set from the API are `cdn.resolution` and `cdn.frameRate`, and
`variable` is allowed for both only in combination
([liveStream resource](https://developers.google.com/youtube/data/live/reference/rest/v3/liveStreams)).

**Codecs over RTMP: the two primary pages disagree.** The encoder page lists H.265 and AV1 as
valid RTMP/RTMPS codecs; the API's own protocol comparison lists *only* H.264 for RTMP and
RTMPS and pushes HEVC/VP9 to HLS/DASH
([ingestion protocol comparison](https://developers.google.com/youtube/data/live/guides/ingestion-protocol-comparison)).
Mechanically, HEVC/AV1 in FLV requires the *enhanced* FLV header — ffmpeg's muxer maps them to
`hvc1`/`av01` fourccs and has an `rtmp_enhanced_codecs` option that advertises
`fourCcLive` in the connect message
([libavformat/flvenc.c](https://github.com/FFmpeg/FFmpeg/blob/master/libavformat/flvenc.c),
[ffmpeg rtmp protocol](https://ffmpeg.org/ffmpeg-protocols.html#rtmp)). Old ffmpeg simply
refuses: ffmpeg 6.0 fails with `Could not write header (incorrect codec parameters ?): Function
not implemented` for HEVC → FLV (measured locally). For this app it is moot: the export is
H.264 via `libx264`.

**What the recording becomes afterwards:** an ordinary video on the channel. `liveBroadcast`
"corresponds to exactly one YouTube video resource… share the same ID"
([API overview](https://developers.google.com/youtube/data/live/getting-started)), and with
`recordFromStart` + `enableDvr`/`enableArchive` the audience "can immediately watch the live
event playback" after the broadcast
([life of a broadcast](https://developers.google.com/youtube/data/live/life-of-a-broadcast)).
Practical limit: "If your live stream is less than 12 hours, YouTube can automatically archive
it… If your stream exceeds 12 hours, it may not be captured at all"
([archive live streams](https://support.google.com/youtube/answer/6247592)). A 30–90 minute
reel is comfortably inside that.

### A.4 What actually breaks when you push a concatenation

Documented failure modes of `-f concat … -c copy -f flv`:

- **Concat demands homogeneity.** "All files must have the same streams (same codecs, same time
  base, etc.)", timestamps are shifted so each file starts where the previous ended, and
  because that adjustment is global "it may cause gaps if all streams do not have exactly the
  same length". Bad durations "can cause artifacts"
  ([concat demuxer](https://ffmpeg.org/ffmpeg-formats.html#concat)). This is the same
  constraint the app already warns about in the UI ("Keep clips from the same camera and
  recording mode"), but for a *file* a mismatch is a visible glitch; in a *live* stream it is a
  mid-stream parameter change, which YouTube classifies as a configuration issue and can
  suppress (`resolutionMismatch`, `videoCodecMismatch`, `audioSampleRateMismatch`,
  `gopMismatch`, `openGop`, `gopSizeLong`, …)
  ([liveStream configuration issues](https://developers.google.com/youtube/data/live/reference/rest/v3/liveStreams)).
- **Audio sample-rate mismatch is fatal to timestamps, not just quality.** Measured here: a
  48 kHz clip followed by a 44.1 kHz clip, `-c copy` to FLV, produced 31 consecutive
  `Non-monotonous DTS in output stream 0:1 … changing to 8000` clamps — the audio track
  effectively freezes while the muxer forces timestamps forward. The identical list written to
  MP4 with `-c copy` shows the same 31 clamps and ends up with 12.88 s of audio behind 14.0 s
  of video, so this is a concat/sample-rate bug, not an FLV one — FLV just makes it louder.
  FLV itself cannot help: for AAC, flvenc hardcodes the FLV sound-format bits to 44.1 kHz —
  "specs force these parameters" — so the header always claims 44.1 kHz regardless of the
  actual rate ([libavformat/flvenc.c](https://github.com/FFmpeg/FFmpeg/blob/master/libavformat/flvenc.c)).
  Whether YouTube raises an `audioSampleRate` health issue for 48 kHz AAC over RTMP could not
  be confirmed from a primary source; the issue type exists, the trigger condition is not
  published.
- **FLV muxer limits are the format's, and they are thin.** The documented knobs are only
  `flvflags` (`aac_seq_header_detect`, `no_sequence_end`, `no_metadata`,
  `no_duration_filesize`, `add_keyframe_index`)
  ([flv muxer](https://ffmpeg.org/ffmpeg-formats.html#flv)). The container offers no edit
  lists, its tag timestamps are 32-bit signed (flvenc shifts them by masking to 31 bits), and
  audio/video must stay on one monotonic timeline — which is why `no_duration_filesize` and
  `+genpts` are documented advice rather than defaults.
- **Real time is the wall.** Measured locally on the same 16 s concatenation: without `-re`
  ffmpeg finishes the "stream" at ~77× real time; with `-re` it takes 16.48 s wall clock for
  16.00 s of content (`speed=0.998x`). A 90-minute push therefore occupies 90 minutes of
  process lifetime, uplink, and the user's attention — there is no "faster than live" knob.

### A.5 Recovery when the push dies

ffmpeg's RTMP output has no reconnect logic; if the socket drops the process exits. YouTube
then does what it is documented to do: with `enableAutoStop` the broadcast "automatically ends
around a minute after you stop sending video"
([liveBroadcast resource](https://developers.google.com/youtube/data/live/reference/rest/v3/liveBroadcasts.md.txt)),
and a finished broadcast cannot be resurrected — `liveBroadcasts.transition` returns
`invalidTransition` for a status change that is not allowed
([transition errors](https://developers.google.com/youtube/data/live/reference/rest/v3/liveBroadcasts/transition.md.txt)).
Recovery means a *new* broadcast and a *new* video id. That is strictly worse than the upload
path, where an interrupted transfer resumes from the last received byte (see B).

---

## Option B — Data API resumable upload (`videos.insert`)

**Flow** ([resumable uploads](https://developers.google.com/youtube/data/guides/using_resumable_upload_protocol)):

1. `POST https://www.googleapis.com/upload/youtube/v3/videos?uploadType=resumable&part=…` with
   the `video` resource body and `X-Upload-Content-Length` / `X-Upload-Content-Type` headers.
2. Server answers `200` with a `Location:` session URI.
3. `PUT` the bytes to that URI (`201` on success, `video` resource in the body).
4. On connection loss or `500/502/503/504`: probe with an empty `PUT` +
   `Content-Range: bytes */<total>`; a `308 Resume Incomplete` carries `Range: bytes=0-N`;
   resume from `N+1`. Chunking is optional and explicitly discouraged ("rarely necessary"), but
   chunk sizes must be multiples of 256 KB if you do it. Session URIs expire; an expired URI
   answers `404` and the upload restarts. Overlapping or gapped resume ranges upload nothing —
   a detail worth honouring in an implementation.

**What you can set** ([videos.insert reference](https://developers.google.com/youtube/data/reference/rest/v3/videos/insert)):
writable parts are `snippet`, `status`, `recordingDetails`, `localizations`,
`paidProductPlacementDetails`, `brandPartner`; max file size 256 GiB; `video/*` or
`application/octet-stream`; omitted `status.privacyStatus` defaults to `public`;
`notifySubscribers` is a query parameter. The response `status.uploadStatus` and
`processingDetails.processingProgress` are the polling handles (owner-only)
([Video resource](https://developers.google.com/youtube/data/reference/rest/v3/videos)).

**Auth**: `youtube.upload` is a valid scope for `videos.insert`
([scope list](https://developers.google.com/youtube/data/reference/rest/v3/videos/insert),
[YouTube auth guide](https://developers.google.com/youtube/data/guides/authentication)), and a
desktop app uses the installed-app OAuth flow
([desktop apps](https://developers.google.com/identity/protocols/oauth2/native-app)); the
official sample is literally a desktop script with a `client_secrets.json` and a cached
`token.json` ([upload a video](https://developers.google.com/youtube/data/guides/uploading_a_video)).

### Quota math — the numbers in every blog post are stale

Three separate changes landed in the last 13 months
([revision history](https://developers.google.com/youtube/data/revision_history)):

| Date | Change |
| --- | --- |
| 2025-12-04 | Upload cost "from approximately 1600 units to approximately 100 units" |
| 2026-06-01 | Granular quota buckets: `videos.insert` and `search.list` get their own |
| 2026-11-02 | Videos uploaded from unverified API projects "are no longer restricted to private viewing mode" (reverses the July 2020 lock) |

Current state ([quota costs](https://developers.google.com/youtube/data/determine_quota_cost),
[videos.insert](https://developers.google.com/youtube/data/reference/rest/v3/videos/insert)):

- `videos.insert`: **1 unit per call in a dedicated bucket**, default limit **100 uploads/day**
  and **100 uploads/minute per project**.
- Everything else (including all `liveBroadcasts`/`liveStreams`/`liveCuepoint` methods):
  **1 unit each**, sharing **10,000 units/day**.
- Quotas reset at midnight Pacific.

So the ~1600-per-upload / "about six uploads a day" arithmetic that this question usually
starts from is no longer what the docs say; an upload is now effectively one of 100/day, and *live* call quota is
1 unit either way. The practical ceiling for both paths is far above a single editor's usage —
the binding constraints are OAuth state and (for live) channel eligibility.

### Unverified-app rules — also changed

- External project in **Testing** publishing status: "limited to up to 100 test users", and
  "Authorizations by a test user will expire seven days from the time of consent… that token
  will also expire" ([manage app audience](https://support.google.com/cloud/answer/15549945)).
  A desktop app that caches a refresh token would need re-consent weekly in this mode.
- External project **unverified**: users see the unverified-app screen and the lifetime OAuth
  user cap is "100 new users in total". (Same page.)
- External project **Personal mode**: "limit authorization requests exclusively to the single
  Google Account that created the application… do not require OAuth app verification, are not
  subject to the OAuth user cap or 7-day test user token expiration, and do not display the
  unverified app screen". One-way choice, `client_user_mismatch` for anyone else. (Same page.)

For a single-editor tool, Personal mode is the documented path that avoids verification,
weekly token death, and the app-audience ritual entirely. Distributing the app to other
editors moves it to External + verification, which I could not confirm the precise scope
classification for (`youtube.upload` is not marked sensitive/restricted on the pages I read —
unconfirmed, not "not restricted").

---

## Option C — what we do today (manual upload)

Concat to a local MP4, switch to youtube.com, drop the file in Studio, fill in title /
description / thumbnail / visibility by hand. This is the baseline:

- No OAuth, no quota, no eligibility gate, no new dependencies. Works offline.
- The file is also the archive — which matters, because the live path's archive is a
  by-product with a 12-hour capture caveat, and YouTube itself recommends "recording a local
  archive as a backup" ([archive live streams](https://support.google.com/youtube/answer/6247592)).
- Costs the user the upload time anyway plus the clicking, and it is the step where a
  wrong-file/wrong-visibility mistake happens.

---

## Comparison

| | A. RTMP live push | B. Resumable upload | C. Manual upload (today) |
| --- | --- | --- | --- |
| Time until the video is watchable | never earlier than real time (90 min clip ≈ 90 min push); available *during* the push | uplink time, then YouTube processing; nothing watchable until it processes (no published duration) | same as B plus the human |
| What appears on the channel | a **live broadcast** with chat/notifications, archived to a normal video afterwards | a **normal upload** | a normal upload |
| Premiere / scheduled "watch together" | not applicable — it *is* live | no API field for Premieres in the published Video/LiveBroadcast schema; whether Premieres can be created via API is **unconfirmed** | Studio can set a Premiere manually |
| Description / tags / visibility | set at `liveBroadcasts.insert`; the underlying video is then editable through the Data API (`video` resource shares the broadcast id) | set in the `videos.insert` body; `status.privacyStatus` defaults to `public` | everything manual |
| Thumbnail via API | `thumbnails.set` exists (50 units) but whether it is accepted *while the broadcast is live* is **unconfirmed** | same call, on a processed upload | manual |
| Recovery from a dropped connection | push dies → broadcast auto-completes after ~1 min → new broadcast, new video id | resume from byte `N+1` via `Range`/`308` | user retries in the browser |
| Eligibility gates | channel must be enabled for live (verified, no restrictions in 90 days, up to 24 h to enable) | none beyond OAuth | none |
| Quota | 1 unit/call, shared 10 000/day | 1 unit/call, dedicated bucket, 100/day | none |
| CPU / bandwidth | stream-copy push costs ~nothing locally; real-time uplink of the bitrate for the whole duration | full-speed uplink, then idle | same as B |
| New code in this app | OAuth + 4 API calls + `-f flv` push + a live state machine | OAuth + resumable PUT with resume | — |

Two rows deserve emphasis. **Latency-to-available**: live cannot be fast — the archive is only
complete when the stream ends, so a 90-minute reel becomes a normal VOD 90+ minutes after you
press go. **Failure**: upload degrades gracefully, live does not.

## Is upload YouTube's "preferred" path for pre-recorded content?

**Not stated in any primary source I could find.** Neither the Live Streaming API docs nor the
upload guide takes a position on pre-recorded material being pushed over RTMP, and the phrase
"premiere" appears nowhere in the API schema as a creator-settable field. What the docs *do*
say is asymmetric and points the same way: live has eligibility prerequisites that upload does
not, the live output is a recording with a capture caveat, and `videos.insert` is documented as
the way a file becomes a video. Treating that as "YouTube prefers upload" is an inference, not
a citation.

---

## What this would mean for this app

Concrete seams, in the order they would be touched.

**`src/concat.rs`**

- `concat_clips(list_path, out, total, report)` (`src/concat.rs:15`) is the single place where the
  output destination is baked in: the arg array ends with `out.to_str()`. A destination enum
  (`File(PathBuf)` vs `Live { url }`) would change that one element plus append `-re`,
  `-f flv`, `-flvflags no_duration_filesize`; the `-progress pipe:2` / `stream_progress`
  plumbing (and therefore the existing `ExportState` progress bar, just reading elapsed
  wall-clock rather than encode position) keeps working untouched.
- `pick_concat_export_path` (`src/concat.rs:180`) is an `rfd` save dialog.
  "Send to YouTube instead" is a sibling entry point that skips it — which is also where the
  two-path split becomes visible in the UI, because the live path needs a *title / scheduled
  time / privacy* form that the file path does not.
- `start_concat_export` (`src/concat.rs:212`) writes the manifest with single-quote escaping
  and a timestamped temp path; the live path reuses it verbatim, which is good: nothing about the manifest needs to
  change for RTMP.
- The UI string "Concat uses stream copy. Keep clips from the same camera and recording mode
  for clean results" (`render_concat`, `src/concat.rs:488`) is exactly the constraint that makes a live push fragile
  (`resolutionMismatch` / `audioSampleRateMismatch` health issues). If live is offered, that
  warning has to become a hard pre-flight check (probe every clip's codec, resolution, fps,
  sample rate, channel count) rather than a footnote.

**`src/export.rs`**

- `run_ffmpeg` (`src/export.rs:74`) encodes with `-c:v libx264` and **no keyframe settings**, and
  copies audio (`-c:a copy`). Measured locally, libx264's default puts a keyframe every 250
  frames — 4.17 s at 60 fps, 8.33 s at 30 fps — so 30 fps material already exceeds YouTube's
  "do not exceed 4 seconds". For `-c copy` pushing, the *clip* export is what decides stream health, so
  live support implies adding `-g <2×fps> -keyint_min <2×fps> -sc_threshold 0` here (and
  normalising audio to AAC 44.1/48 kHz stereo, since `-c:a copy` currently passes through
  whatever the source had — the DTS-clamp failure in A.4).
- `stream_progress` / `stream_progress_from` are destination-agnostic; nothing to change.
- If live were done by re-encoding on the fly instead of `-c copy`, the CPU budget question is
  already answered in this repo: `docs/preview-playback-plan.md` measured this machine at
  ~1.25× real time for 4K H.264 *decode-only*, and 5K HEVC below real time. Real-time
  *encode* of 1080p while pushing is not a safe assumption on that hardware.

**`src/model.rs` / `src/app.rs`**

- `ExportState` (progress / current_time / duration / status / logs / done / error) is
  file-shaped: "done" means "bytes on disk". A live push is a *session*, not a job — it needs
  a phase (`created`/`testing`/`live`/`complete`), the broadcast id, and a failure mode that
  says "the broadcast ended at 00:47; the archive is a separate video". `concat_exporting` /
  `concat_status` / `concat_export` in `CropPreview` are where that extra state would live.
- There is no HTTP client and no credential store in `Cargo.toml`. Either option A or B needs
  both: an OAuth installed-app flow (`localhost` redirect, as in Google's desktop sample) and
  somewhere to keep the refresh token — macOS Keychain is the obvious place, not a JSON file in
  the app bundle.

**Suggested sequencing if this gets built**

1. `videos.insert` with resumable upload, hidden behind an "Upload to YouTube…" action next to
   "Export sequence". It reuses the exact file the app already produces, adds no eligibility
   gate, and the failure mode is a resumable transfer rather than a dead broadcast.
2. Do the keyframe/audio normalisation in `run_ffmpeg` regardless — it improves the manual path
   too.
3. Consider live only if a live audience is actually wanted; then the honest UI is "Broadcast
   this sequence (real time, 90 min)" with the channel-eligibility check up front, the
   homogeneity pre-flight, and no promise of a fast result.

## Claims I could not confirm from a primary source

- Whether a custom thumbnail can be set (**`thumbnails.set`**) on a broadcast that is currently
  `live`/`testing`. The method and its 50-unit cost are documented; the state restriction is not.
- Whether **Premieres** can be created or scheduled through the API. No premiere field exists in
  the published `Video` / `LiveBroadcast` schemas; the Studio-only article describes it as an
  upload option ([Premiere a new video](https://support.google.com/youtube/answer/9080341)).
- Actual **latency numbers** for `normal` / `low` / `ultraLow` (`contentDetails.latencyPreference`).
  The enum is documented; the millisecond figures are not.
- Whether **48 kHz AAC over RTMP** triggers the `audioSampleRate` health issue, and what
  YouTube does with a mid-stream **SPS/resolution change** in practice (beyond the existence of
  `resolutionMismatch` / `videoCodecMismatch` issue types).
- The **scope classification** (sensitive vs restricted) of `youtube.upload`, and therefore
  exactly which verification tier a distributed External-mode app lands in.
- How long YouTube **processing** takes for a 30–90 minute upload — no published figure, so the
  comparison table deliberately says "uplink + processing" rather than a number.
- Whether pushing pre-recorded content over RTMP violates anything in the
  [API Services Terms](https://developers.google.com/youtube/terms/api-services-terms-of-service);
  I did not find a clause either way, and no doc endorses the pattern.

## Sources

Note on links: several `developers.google.com/youtube/data/…` pages currently serve a `404`
for the plain HTML URL while the underlying page is fine at its `.md.txt` form (this affects
the `liveBroadcasts` reference pages in particular at the time of writing), so those are
linked as `.md.txt`.

YouTube Live: [overview](https://developers.google.com/youtube/data/live/getting-started) ·
[life of a broadcast](https://developers.google.com/youtube/data/live/life-of-a-broadcast) ·
[liveBroadcast resource](https://developers.google.com/youtube/data/live/reference/rest/v3/liveBroadcasts.md.txt) ·
[insert](https://developers.google.com/youtube/data/live/reference/rest/v3/liveBroadcasts/insert.md.txt) ·
[bind](https://developers.google.com/youtube/data/live/reference/rest/v3/liveBroadcasts/bind.md.txt) ·
[transition](https://developers.google.com/youtube/data/live/reference/rest/v3/liveBroadcasts/transition.md.txt) ·
[liveStream resource](https://developers.google.com/youtube/data/live/reference/rest/v3/liveStreams) ·
[RTMPS](https://developers.google.com/youtube/data/live/guides/rtmps-ingestion) ·
[ingestion protocols](https://developers.google.com/youtube/data/live/guides/ingestion-protocol-comparison)

YouTube upload: [videos.insert](https://developers.google.com/youtube/data/reference/rest/v3/videos/insert) ·
[upload a video](https://developers.google.com/youtube/data/guides/uploading_a_video) ·
[resumable uploads](https://developers.google.com/youtube/data/guides/using_resumable_upload_protocol) ·
[quota costs](https://developers.google.com/youtube/data/determine_quota_cost) ·
[revision history](https://developers.google.com/youtube/data/revision_history) ·
[authentication / scopes](https://developers.google.com/youtube/data/guides/authentication)

Google account: [manage app audience (Testing / Personal / user cap)](https://support.google.com/cloud/answer/15549945) ·
[desktop app OAuth](https://developers.google.com/identity/protocols/oauth2/native-app)

YouTube Help: [encoder settings & bitrates](https://support.google.com/youtube/answer/2853702) ·
[live streaming eligibility](https://support.google.com/youtube/answer/2853700) ·
[stream with an encoder](https://support.google.com/youtube/answer/2907883) ·
[archive live streams](https://support.google.com/youtube/answer/6247592) ·
[Premieres](https://support.google.com/youtube/answer/9080341)

ffmpeg: [concat demuxer](https://ffmpeg.org/ffmpeg-formats.html#concat) ·
[flv muxer](https://ffmpeg.org/ffmpeg-formats.html#flv) ·
[format options (`genpts`, `max_interleave_delta`)](https://ffmpeg.org/ffmpeg-formats.html#Format-Options) ·
[`-re`](https://ffmpeg.org/ffmpeg.html#Main-options) ·
[rtmp protocol](https://ffmpeg.org/ffmpeg-protocols.html#rtmp) ·
[libavformat/flvenc.c](https://github.com/FFmpeg/FFmpeg/blob/master/libavformat/flvenc.c)

Local measurements in this note were taken with `ffmpeg 6.0` (Homebrew, macOS) on synthetic
`testsrc2` + `sine` clips; commands and observations are reproducible with the shapes given in
A.2 and A.4.
