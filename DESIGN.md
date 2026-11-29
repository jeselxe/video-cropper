---
name: Video Cropper
description: A sports editor's broadcast cutting room for exact clip extraction and sequence assembly.
colors:
  ground: "#0e1013"
  panel: "#171a1f"
  raised: "#20242a"
  border: "#2c3138"
  text: "#e6e8eb"
  muted: "#8b929b"
  broadcast-cobalt: "#3b82f6"
  in-green: "#22c55e"
  out-red: "#ef4444"
typography:
  body:
    fontFamily: "-apple-system, BlinkMacSystemFont, Segoe UI, Roboto, Helvetica, Arial, sans-serif"
  label:
    fontFamily: "-apple-system, BlinkMacSystemFont, Segoe UI, Roboto, Helvetica, Arial, sans-serif"
    fontWeight: 600
rounded:
  sm: "4px"
  md: "8px"
spacing:
  xs: "4px"
  sm: "8px"
  md: "12px"
  lg: "16px"
components:
  button-secondary:
    backgroundColor: "{colors.raised}"
    textColor: "{colors.text}"
    rounded: "{rounded.sm}"
    padding: "4px 12px"
  button-primary:
    backgroundColor: "{colors.broadcast-cobalt}"
    textColor: "#ffffff"
    rounded: "{rounded.sm}"
    padding: "8px 12px"
  panel:
    backgroundColor: "{colors.panel}"
    rounded: "{rounded.md}"
    padding: "12px"
  tab-active:
    backgroundColor: "{colors.panel}"
    textColor: "{colors.text}"
    padding: "0 16px"
---

# Design System: Video Cropper

## Overview

**Creative North Star: "The Broadcast Cutting Room"**

This is an operational surface for sports editors, not a showcase. The screen behaves like a cutting bench: the picture and the timeline are the work, and the controls are compact instruments arranged around them. Density is a feature. Every visible element either helps the editor judge the action, bound the clip, or commit the export.

The world is graphite and signal: near-black fields, thin structural borders, and a single cobalt accent that marks what is active or actionable. There is no decorative color, no soft marketing chrome, and no attempt to look like a general-purpose creative suite. The professional feeling comes from precision, proportion, and predictable state changes.

**Key Characteristics:**
- Preview-first composition with a narrow inspector rail.
- Dense, compact controls with short labels.
- Cobalt used only for active tabs, primary actions, playhead, and progress.
- Thin 1px borders and tonal layering instead of shadows.
- Monospace reserved for timecodes, measurements, and logs.

## Colors

A restrained graphite system with one cobalt signal and two semantic range colors.

### Primary
- **Broadcast Cobalt** (#3b82f6): Active tab, primary export action, playhead, selected concat clip, progress fill. It is the only saturated color allowed to own a control.
- **In Green** (#22c55e): In-point marker and range start. Used only on the timeline.
- **Out Red** (#ef4444): Out-point marker and range end. Used only on the timeline.

### Neutral
- **Ground** (#0e1013): Application background and the stage around the preview.
- **Panel** (#171a1f): Inspector panels, top bar, footer, and timeline housing.
- **Raised** (#20242a): Secondary buttons, tabs at rest, value chips, and inactive controls.
- **Border** (#2c3138): One-pixel structural rules and container edges.
- **Text** (#e6e8eb): Primary labels and values.
- **Muted** (#8b929b): Section labels, hints, secondary metadata, and inactive tabs.

**The Cobalt Rarity Rule.** Cobalt appears only where the editor must read state or act. If it is decorating a panel, it is wrong.

## Typography

**Body Font:** System UI stack (SF Pro on macOS, with platform fallbacks)
**Label/Mono:** System UI for labels; system monospace for timecodes, pixel measurements, and logs

**Character:** Plain-spoken and instrument-like. The type should disappear into the task. Hierarchy comes from size, weight, and spacing, never from display faces or decorative tracking.

### Hierarchy
- **Title** (600, compact app title): Product identity in the top bar; short and uppercase-capable.
- **Section label** (500–600, extra small, muted): Inspector group names such as Source, Range, Crop, Export.
- **Body** (400, small): Control labels, metadata, and hints.
- **Value** (500–600, small, high contrast): File names, dimensions, timecodes, and numeric crop values.

**The Instrument Rule.** Timecodes and pixel values always sit in a stable, readable position; they are never animated or decorative.

## Layout

A fixed shell with three zones: a 52px top bar, a fluid work area, and a 28px status footer. The crop screen splits the work area into a flexible preview column and a 300px inspector rail. The preview column stacks the stage above a full-width timeline panel. The stage centers a 640×360 working frame with the crop overlay.

Spacing is tight and repeatable: 4px inside controls, 8px between related controls, 12px between panels, 16px around the app shell. Panels use 12px internal padding and 8px corner radii. The layout is designed for a laptop editing session, not a touch surface.

## Elevation & Depth

The system is flat. Depth is conveyed by tonal steps (ground → panel → raised) and 1px borders, not by shadows. The preview stage is the darkest field so the picture carries the most contrast. The only dark overlay is the crop mask outside the selected region.

## Shapes

Corners are gently squared: 8px for panels and the stage, 4px for buttons, tabs, chips, and markers. Handles are 10px white squares with a 1px dark outline. The In/Out markers are 2px vertical rules. No pills except where a status chip needs a compact shape.

## Components

### Buttons
- **Shape:** 4px radius, compact height, short labels.
- **Secondary:** Raised graphite background, 1px border, primary text. Used for Open, Frame, Set In, Set Out, nudge, and reorder.
- **Primary:** Cobalt background, white text, full width in the inspector. Used only for “Export clip” and “Export sequence.”
- **Hover / Focus:** Stronger border or a subtle raised step; focus remains visible and never disappears.
- **Disabled:** Reduced opacity with the cursor still meaningful; do not remove the label.

### Panels
- **Corner Style:** 8px.
- **Background:** Panel graphite.
- **Border:** 1px structural border.
- **Internal Padding:** 12px.
- **Shadow Strategy:** None; tonal layering only.

### Tabs
- **Style:** Flush workspace tabs in the top bar; no boxed segmented control.
- **Active:** Primary text with a 2px cobalt underline flush to the header's bottom edge.
- **Inactive:** Muted text; brightens on hover.
- **Behavior:** Switching modes preserves the loaded source and editor state.

### Crop Box
- **Border:** 1px white.
- **Handles:** Four white 10px corner squares with a dark outline.
- **Mask:** 60% black outside the crop region.
- **Behavior:** Drag inside to move; drag a corner to resize; values stay in source-video pixels.

### Select Fields
- **Style:** Raised graphite field with a 1px border and a trailing ▾ mark.
- **Behavior:** Opens a modal grid picker; the selected option uses a cobalt fill and border.
- **Use:** Home team, away team, background, and any future enumerated field.

### Date Picker
- **Style:** Compact calendar modal with weekday labels and 40×32px day cells.
- **Selected day:** Cobalt fill with white text.
- **Behavior:** Month arrows navigate; choosing a day writes the date and closes the picker.

### Timeline
- **Track:** Dark inset field with a 1px border.
- **Range:** Cobalt-tinted fill between In and Out.
- **Markers:** Green In, red Out, white playhead.
- **Ruler:** Five muted time labels across the track.
- **Behavior:** Click to seek and pull the frame at that time.

### Sequence Track
- **Track:** Single V1 lane with tonal clip blocks.
- **Clip:** Raised graphite, 8px radius, filename above duration.
- **Selected:** Cobalt border and a darker cobalt fill.
- **Empty:** Dashed border with a single instruction.

## Do's and Don'ts

### Do:
- **Do** keep the preview and timeline visually dominant on the crop screen.
- **Do** use cobalt only for active state, primary action, playhead, and progress.
- **Do** show exact timecodes and pixel values as stable, readable text.
- **Do** preserve the same shell and spacing rhythm across Crop & Trim and Concat.
- **Do** keep controls compact and labels literal.

### Don't:
- **Don't** add gradients, glass, glow, or decorative shadows.
- **Don't** use pills for large controls, box the tool navigator as a switch, or nest cards for inspector sections.
- **Don't** use monospace for general UI copy.
- **Don't** introduce a second accent color for ordinary actions.
- **Don't** hide the primary export action below optional controls.
