# 03: Resumable transfer with live progress

**What to build:** The transfer itself. `POST https://www.googleapis.com/upload/youtube/v3/videos?uploadType=resumable&part=snippet,status&notifySubscribers=false` carries `snippet.title`, `snippet.categoryId` and `status.privacyStatus: "private"`, plus `X-Upload-Content-Length` and `X-Upload-Content-Type: video/mp4`. The response `Location` header is the session URI; the worker `PUT`s the file to it on a worker thread and publishes `UploadState { phase, bytes_sent, bytes_total }` snapshots through `bg::run_streaming`, so the progress bar under the toolbar behaves like the export one. Fields stay editable while it runs; the screen states that edits are applied when the transfer finishes. Cancel aborts the transfer without deleting the local file. `201` yields the video id and moves the state to `Finalizing`.

**Blocked by:** 01, 02

**Status:** ready-for-agent

- [ ] The session-initiation body always sets an explicit `privacyStatus` (`private`), never relying on the default.
- [ ] `categoryId` is resolved once through `videoCategories.list` and cached in Application Support.
- [ ] Bytes, percentage and a smoothed ETA are visible and update at the same cadence as `ExportState`.
- [ ] The UI stays responsive for the whole transfer and the title/description fields accept input while it runs.
- [ ] Cancel stops the process, leaves the file on disk and returns the screen to Idle with no orphaned session.
- [ ] A `4xx` from the initiation call surfaces the API error message, not just the status code.
- [ ] `UploadState` is covered by unit tests for the byte/percentage/ETA arithmetic and the phase transitions.
