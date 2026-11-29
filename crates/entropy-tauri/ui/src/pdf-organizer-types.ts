/** Wire types mirroring crates/entropy-tauri/src/pdf_organizer.rs. Display data only: never a path. */

export type PageView = {
  /** Opaque page id, stable across every edit. */
  id: number;
  /** Index into `View.sources`. */
  source: number;
  source_page: number;
  rotation: number;
};

export type BusyKind = "choosing" | "importing" | "exporting" | "splitting";

export type View = {
  /** Only a view with a newer revision replaces the current one. */
  revision: number;
  /** Source file names. */
  sources: string[];
  pages: PageView[];
  selected: number[];
  can_undo: boolean;
  can_redo: boolean;
  busy: { kind: BusyKind; label: string; done: number; pending: number } | null;
  prompt: { file: string; retry: boolean } | null;
  /** Imports that failed, kept for the whole session. */
  failures: string[];
  notice: string | null;
  error: string | null;
};

export type Payload = {
  session: string;
  view: View;
  thumbnail: { width: number; height: number };
};

export type SelectAction =
  | { mode: "replace" | "toggle" | "range"; page: number }
  | { mode: "all" }
  | { mode: "clear" };

export type EditAction = "undo" | "redo" | "duplicate" | "rotate_left" | "rotate_right" | "delete";

export type WriteKind = "document" | "selection";

/** Native rejection of a preview request: retry later. */
export const THUMBNAIL_BUSY = "thumbnail-busy";
/** Native rejection of a preview request: the page changed, forget it. */
export const THUMBNAIL_STALE = "thumbnail-stale";
