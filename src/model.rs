pub(crate) const PREVIEW_W: f32 = 640.0;
pub(crate) const PREVIEW_H: f32 = 360.0;
pub(crate) const BG: u32 = 0x0e1013;
pub(crate) const PANEL: u32 = 0x171a1f;
pub(crate) const PANEL_ALT: u32 = 0x20242a;
pub(crate) const BORDER: u32 = 0x2c3138;
pub(crate) const TEXT: u32 = 0xe6e8eb;
pub(crate) const MUTED: u32 = 0x8b929b;
pub(crate) const ACCENT: u32 = 0x3b82f6;
/// Hover surface for secondary controls: one step above [`PANEL_ALT`].
pub(crate) const HOVER: u32 = 0x262b32;
/// Failure copy and failed-step marks. This is DESIGN.md "Out Red" (#ef4444),
/// the only red in the system; an error is the one place outside the timeline
/// that has to read as a problem at a glance.
pub(crate) const ERROR_TEXT: u32 = 0xef4444;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tool {
    Crop,
    Concat,
    Cover,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DragMode {
    None,
    Move,
    ResizeNW,
    ResizeNE,
    ResizeSW,
    ResizeSE,
    TrimIn,
    TrimOut,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CropRect {
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) w: f32,
    pub(crate) h: f32,
}

#[derive(Clone, Default)]
pub(crate) struct ExportState {
    pub(crate) progress: f32,
    pub(crate) current_time: f32,
    pub(crate) duration: f32,
    pub(crate) status: String,
    pub(crate) logs: Vec<String>,
    pub(crate) done: bool,
    pub(crate) error: Option<String>,
}

#[derive(serde::Deserialize, Clone)]
pub(crate) struct ProbeStream {
    pub(crate) width: Option<u32>,
    pub(crate) height: Option<u32>,
    pub(crate) codec_name: Option<String>,
}

#[derive(serde::Deserialize)]
pub(crate) struct ProbeFormat {
    pub(crate) duration: Option<String>,
}

#[derive(serde::Deserialize)]
pub(crate) struct ProbeResponse {
    pub(crate) streams: Vec<ProbeStream>,
    pub(crate) format: ProbeFormat,
}

#[derive(serde::Deserialize, Clone)]
pub(crate) struct CoverTeam {
    pub(crate) key: String,
    pub(crate) name: String,
    pub(crate) logo: String,
    pub(crate) city: Option<String>,
}
