# Product

<!-- impeccable:product-schema 1 -->

## Platform

macOS desktop, with the GPUI application as the intended product direction. Windows/Linux parity is undecided.

## Stack

Current Tauri + React/TypeScript application with a Rust/FFmpeg backend; the GPUI macOS implementation is the candidate replacement and should become the product if it is more performant and maintainable.

## Users

Sports editors assembling match clips into finished highlight videos for YouTube upload. Their job is to isolate, crop, trim, and order match footage quickly, then export a usable clip without opening a full NLE.

## Product Purpose

Turn raw match footage into clean, upload-ready clips. Success means the editor can confidently select the right action, frame it for the target format, and export an exact result with minimal setup.

## Positioning

A fast, local, focused clip-preparation tool for sports editors: exact trim and crop, clip ordering, and quick export, without the weight and complexity of Premiere, DaVinci Resolve, or Final Cut.

## Operating Context

- Editors work with match recordings and prepare segments for YouTube.
- Work happens locally on macOS.
- FFmpeg is available on the machine; the application does not need to bundle it.
- Previews and exports must match: the crop and selected range shown in the editor are what the exported file contains.
- A professional editing feel is expected, even though the workflow is intentionally narrower than a full NLE.

## Capabilities and Constraints

- Video import with metadata probe (dimensions, duration).
- Exact clip trimming with start and end selection.
- Visual crop selection with move and resize.
- Concat workflow for ordering multiple clips.
- Match-cover generation for YouTube thumbnails: teams, score, competition, matchday, date, background, and strict-mode validation, rendered as a 1280×720 JPEG.
- The cover renderer is a local Python/Pillow tool copied into `cover-generator/` with its team registry, logos, and backgrounds.
- Smooth preview is a product goal; current frame-extraction preview is an interim implementation.
- Export uses FFmpeg with input seeking, crop, H.264 encoding, and exact selected duration.
- FFmpeg/ffplay are external system dependencies; bundling is explicitly not required.
- The current GPUI implementation is a demo; feature parity with the Tauri cropper is the next milestone.

## Evidence on Hand

- `README.md` documents the existing cropper features, keyboard trim controls, and Tauri/FFmpeg architecture.
- `src-tauri/src/ffmpeg.rs` contains the working export and progress logic.
- `gpui-demo/` contains the macOS native crop, timeline, concat-track, and preview experiment.
- No customer testimonials, benchmark data, or published product claims exist yet; future work must not invent them.

## Product Principles

1. **Exact results beat feature count.** Trim, crop, and export must do precisely what the editor selected.
2. **Preview builds confidence.** The editor should trust the preview before committing to an export.
3. **Keep the workflow narrow and fast.** Compete on speed and focus, not on becoming a full NLE.
4. **Professional feel, low ceremony.** Dense, precise tools and familiar editing conventions without unnecessary setup.
5. **Local-first.** Processing stays on the editor's machine with system FFmpeg.
