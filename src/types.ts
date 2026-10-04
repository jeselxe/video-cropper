export interface ClipSelection {
  start: number;
  end: number;
}

export interface CropArea {
  x: number; // Video pixel coordinates
  y: number;
  width: number;
  height: number;
}

export interface ExportArgs {
  input_path: string;
  output_path: string;
  selection: ClipSelection;
  crop: CropArea;
}

export interface ConcatArgs {
  input_paths: string[];
  output_path: string;
}

export interface PreviewMetadata {
  duration: number;
  width: number;
  height: number;
}

export interface LogEntry {
  id: number;
  timestamp: string;
  message: string;
  type: "info" | "progress" | "error" | "success";
}
export type DragHandle = "start" | "end" | null;
export type CropHandle = "move" | "nw" | "ne" | "sw" | "se" | null;
export type Tool = "crop" | "concat";

export type ProgressState = {
  progress: number; // 0 → 1
  currentTime: number; // seconds
  duration: number; // seconds
  speed?: string;
  status: "idle" | "processing" | "done" | "error";
};

/** Payload of the `ffmpeg-progress` event, serialized from `FfmpegProgress`. */
export type FfmpegProgressPayload = Omit<ProgressState, "status">;
