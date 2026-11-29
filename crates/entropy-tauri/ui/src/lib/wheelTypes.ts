export type FileKind =
  | "Image" | "Video" | "Audio" | "Pdf" | "Document" | "Slide"
  | "Spreadsheet" | "Subtitle" | "Archive" | "Directory" | "Unknown";

export type WheelCategory = "Conversion" | "ProcessingTools" | "FileActions";

/** Action values originate in the Rust capability catalog, never from free-form input. */
export type WheelAction =
  | { Convert: string }
  | { Tool: string }
  | { FileAction: string }
  | "More";

export type HiddenWheelAction = { kind: FileKind; action: WheelAction };

export type ConfigurableWheelItem = {
  action: WheelAction;
  label: string;
  icon: string;
  loss: "Lossless" | "Lossy" | "Configurable";
  description: string;
};
