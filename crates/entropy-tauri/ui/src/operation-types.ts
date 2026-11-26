/** Wire types mirroring operation_dialogs.rs. Input paths remain Rust-owned. */

export type FormatId =
  | "jpeg" | "png" | "webp" | "heic" | "tiff" | "avif" | "bmp" | "pdf"
  | "mp4" | "mov" | "mkv" | "webm" | "avi" | "wmv" | "gif"
  | "mp3" | "m4a" | "wav" | "flac" | "ogg" | "opus" | "aiff" | "wma"
  | "docx" | "pages" | "pptx" | "xlsx" | "epub" | "txt" | "md" | "html"
  | "ods" | "csv" | "tsv" | "srt" | "vtt" | "zip" | "tar" | "targz";
export type PresetId = "high" | "balanced" | "small" | "web" | "custom";
/** The GTK combo ids: "270" is 90 degrees counter-clockwise. */
export type AngleId = "90" | "180" | "270";
export type CollisionId = "rename" | "skip" | "fail";

export type Choice<T extends string> = { id: T; label: string };
/** An integer control with inclusive bounds; the backend enforces them again. */
export type Num = { value: number; min: number; max: number };

export type MediaSpec = {
  presets: Choice<PresetId>[];
  preset: PresetId;
  /** Null for audio files: no video bitrate control. */
  video_kbps: Num | null;
  audio_kbps: Num;
};

/** Which controls the dialog shows, with every default. Mirrors `FormSpec`. */
export type FormSpec =
  | { form: "convert"; formats: Choice<FormatId>[]; format: FormatId | null; lossy: boolean; quality: Num }
  | ({ form: "convert_media"; formats: Choice<FormatId>[]; format: FormatId | null } & MediaSpec)
  | { form: "compress"; lossy_available: boolean; quality: Num }
  | ({ form: "compress_media" } & MediaSpec)
  | { form: "change_bitrate"; bitrate_kbps: Num }
  | { form: "resize"; width: Num; height: Num; preserve_aspect: boolean }
  | { form: "crop"; x: Num; y: Num; width: Num; height: Num }
  | { form: "rotate"; angles: Choice<AngleId>[]; angle: AngleId }
  | { form: "trim"; start_seconds: Num; end_seconds: Num }
  | { form: "extract_frames"; interval_ms: Num; max_frames: Num; formats: Choice<FormatId>[]; format: FormatId | null }
  | { form: "pages"; pages: string; placeholder: string; max_chars: number }
  | { form: "create_archive"; formats: Choice<FormatId>[]; format: FormatId | null; level: Num }
  | { form: "rename"; pattern: string; max_chars: number; start_number: Num }
  | { form: "confirm" };

/** Operation values submitted back. Mirrors `OptionsInput`. */
export type OptionsInput =
  | { form: "convert"; format: FormatId; lossy: boolean; quality: number }
  | { form: "convert_media"; format: FormatId; preset: PresetId; video_kbps: number; audio_kbps: number }
  | { form: "compress"; lossy: boolean; quality: number }
  | { form: "compress_media"; preset: PresetId; video_kbps: number; audio_kbps: number }
  | { form: "change_bitrate"; bitrate_kbps: number }
  | { form: "resize"; width: number; height: number; preserve_aspect: boolean }
  | { form: "crop"; x: number; y: number; width: number; height: number }
  | { form: "rotate"; angle: AngleId }
  | { form: "trim"; start_seconds: number; end_seconds: number }
  | { form: "extract_frames"; interval_ms: number; max_frames: number; format: FormatId }
  | { form: "pages"; pages: string }
  | { form: "create_archive"; format: FormatId; level: number }
  | { form: "rename"; pattern: string; start_number: number }
  | { form: "confirm" };

export type SubmitInput = { collision: CollisionId; options: OptionsInput };

/** Mirrors `OperationPayload`. */
export type OperationPayload = {
  session: string;
  operation: string;
  label: string;
  file_count: number;
  /** First few file names only. */
  file_names: string[];
  /** Configured output folder; null saves beside each original. */
  output_folder: string | null;
  collision: CollisionId;
  form: FormSpec;
};
