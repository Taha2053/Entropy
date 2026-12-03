export type FileKind =
  | "Image" | "Video" | "Audio" | "Pdf" | "Document" | "Slide"
  | "Spreadsheet" | "Subtitle" | "Archive" | "Directory" | "Unknown";

export type WheelCategory = "Conversion" | "ProcessingTools" | "FileActions";

export type WheelPayload = {
  category: WheelCategory;
  items: { label: string }[];
  selected: number;
  hub_title: string;
  hub_sub: string | null;
  /** Size setting divided by the 300 px design diameter; native layout handles display scaling. */
  unit: number;
  opacity: number;
  animate: boolean;
  /** Ring center in window-local CSS pixels on a full-monitor surface. */
  anchor?: { x: number; y: number } | null;
  /** Set only for an explicitly launched wheel; echoed on every input. */
  standalone_token?: string | null;
};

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
