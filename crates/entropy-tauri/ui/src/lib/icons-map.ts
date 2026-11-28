/**
 * Lucide icon keys (see components/glass/lucide.ts) for wheel items and the hub.
 * Core items carry generic freedesktop icon names (every image format is
 * `image-x-generic-symbolic`), so items are resolved by their fixed core label.
 */
const LABEL_ICONS: Record<string, string> = {
  // Image formats
  WebP: "file-image",
  JPG: "image",
  PNG: "images",
  HEIC: "flower-2",
  TIFF: "layers",
  AVIF: "mountain-snow",
  BMP: "grid-3x3",
  GIF: "image-play",
  // Documents
  PDF: "file-text",
  DOCX: "file-text",
  PAGES: "file-type",
  PPTX: "presentation",
  XLSX: "file-spreadsheet",
  ODS: "file-spreadsheet",
  CSV: "sheet",
  TSV: "sheet",
  EPUB: "book-open",
  TXT: "letter-text",
  MD: "file-code",
  Markdown: "file-code",
  HTML: "file-code",
  SRT: "captions",
  VTT: "captions",
  // Video and audio
  MP4: "file-video-camera",
  MOV: "file-video-camera",
  MKV: "file-video-camera",
  WebM: "file-video-camera",
  AVI: "file-video-camera",
  WMV: "file-video-camera",
  MP3: "file-music",
  M4A: "file-music",
  WAV: "file-music",
  FLAC: "file-music",
  OGG: "file-music",
  Opus: "file-music",
  AIFF: "file-music",
  WMA: "file-music",
  // Archives
  ZIP: "file-archive",
  TAR: "file-archive",
  GZIP: "file-archive",
  // Tools
  Convert: "arrow-left-right",
  Compress: "shrink",
  Resize: "scaling",
  Crop: "crop",
  Rotate: "rotate-cw",
  "Rotate Pages": "rotate-cw-square",
  "Remove Metadata": "eraser",
  "Strip Metadata": "eraser",
  "Edit Metadata": "tag",
  Inspect: "info",
  Rename: "pencil",
  Trim: "scissors",
  Merge: "merge",
  Split: "split",
  Extract: "package-open",
  "Extract Frames": "film",
  "Extract Audio": "audio-lines",
  "Extract Pages": "file-output",
  "Mute Audio": "volume-x",
  "Remove Audio": "volume-x",
  "Change Bitrate": "gauge",
  Bitrate: "gauge",
  "Organize Pages": "layout-grid",
  "Organize PDF": "layout-grid",
  "Create Archive": "archive",
  "Find Duplicates": "copy-check",
  // File actions
  Share: "share-2",
  "Send via Bluetooth": "bluetooth",
  Terminal: "square-terminal",
  Move: "folder-input",
  Copy: "copy",
  "Copy Path": "link",
  Duplicate: "copy-plus",
  "Float Shelf": "panel-right",
  "More actions": "ellipsis",
};

/** Lucide key for a wheel item, falling back to a plain file glyph. */
export function iconFor(label: string): string {
  return LABEL_ICONS[label] ?? "file";
}

const EXTENSION_ICONS: Record<string, string> = {};
const group = (icon: string, extensions: string) => {
  for (const extension of extensions.split(" ")) EXTENSION_ICONS[extension] = icon;
};
group("file-image", "jpg jpeg png webp heic heif tif tiff avif bmp gif svg");
group("file-video-camera", "mp4 mov mkv webm avi wmv m4v");
group("file-music", "mp3 m4a wav flac ogg opus aiff aif wma");
group("file-text", "pdf docx doc odt rtf pages");
group("letter-text", "txt");
group("file-code", "md markdown html htm");
group("file-spreadsheet", "xlsx xls ods");
group("sheet", "csv tsv");
group("presentation", "pptx ppt odp key");
group("book-open", "epub");
group("captions", "srt vtt");
group("file-archive", "zip tar gz tgz rar 7z");

/** Lucide key for the hub when the source has no preview, from its file name. */
export function hubIconFor(name: string): string {
  const dot = name.lastIndexOf(".");
  return (dot > 0 && EXTENSION_ICONS[name.slice(dot + 1).toLowerCase()]) || "file";
}
