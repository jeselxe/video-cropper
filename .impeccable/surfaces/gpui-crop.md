# GPUI Crop & Trim

Mode: Operate

## Scope

Production macOS GPUI editor for sports editors. Three tool screens live under one shell: Crop & Trim, Concat, and Cover. This brief governs the shell and all three screens; Crop & Trim is the first build.

## Audience and job

Sports editors arrive with match footage and must isolate the action, frame it for YouTube, preview the result, and export an exact clip. Concat then orders multiple source videos into one final export.

## Outcome

Open a file, set exact In/Out, crop the frame, preview at the current time, export, assemble a concat sequence, then generate the match cover for YouTube. Success is trust: the crop and range shown are exactly what the file contains, and the cover shown is the cover written to disk.

## Direction

Broadcast Cutting Room, Broadcast Cobalt, dense and utilitarian. The interface is an operational surface: near-black neutral ground, compact panels, hard-working type, cobalt reserved for active selection, primary action, playhead, and progress. No decorative gradients, no glass, no oversized marketing type. The signature moment is the preview and timeline behaving as one precise instrument: moving the playhead updates the frame, the In/Out range stays visibly bounded, and the crop box reads directly against the picture.

## Direction contract

THESIS: A sports editor's cutting bench, not a generic utility panel. The preview and timeline own the screen; controls are compact instruments around them, refusing the category default of a form stacked over a video box.

OWN-WORLD: Near-black graphite fields (#111214, #1b1d21, #24272c) with a single cobalt signal (#3b82f6) for active selection, primary action, playhead, and progress. Dense 6-8px panels, 1px graphite borders, compact system sans, tabular monospace for timecodes and measurements. White crop handles, green In, red Out.

STORY: The editor sees the selected range and crop against the actual picture, trusts the frame, and exports without guessing. Concat reads as a single ordered strip, not a file list.

FIRST VIEWPORT: Persistent top bar with product mark and Crop & Trim / Concat tabs. Crop screen splits into a wide preview stage on the left and a narrow inspector rail on the right; timeline runs full width beneath the stage. The primary Export action sits at the inspector's bottom edge, with progress and logs above it.

FORM: Dense operational workbench; no concept roll — the direction is pinned by the user's words: "Broadcast Cutting Room", "Broadcast Cobalt", "Dense and utilitarian". seed: none (pinned)

FINISH: unreviewed and undocumented is unfinished; this build ends with the finish review, the verdict, DESIGN.md, and every shipping raster carrying its provenance.
