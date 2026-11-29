import {
  Archive, ArrowLeftRight, AudioLines, Bluetooth, BookOpen, Captions, Copy, CopyCheck, CopyPlus,
  Crop, Ellipsis, Eraser, File, FileArchive, FileCode, FileImage, FileMusic, FileOutput,
  FileSpreadsheet, FileText, FileType, FileVideoCamera, Film, Flower2, FolderInput, Gauge,
  Grid3X3, Image, ImagePlay, Images, Info, Layers, LayoutGrid, LetterText, Link, Merge,
  MountainSnow, PackageOpen, PanelRight, Pencil, Presentation, RotateCw, RotateCwSquare, Scaling,
  Scissors, Share2, Sheet, Shrink, Split, SquareTerminal, Tag, VolumeX, type LucideIcon,
} from "lucide-react";

// Core supplies generic freedesktop icons, so resolve each glyph by the fixed core label.
const LABEL_ICONS: Record<string, LucideIcon> = {
  WebP: FileImage, JPG: Image, PNG: Images, HEIC: Flower2, TIFF: Layers,
  AVIF: MountainSnow, BMP: Grid3X3, GIF: ImagePlay,
  PDF: FileText, DOCX: FileText, PAGES: FileType, PPTX: Presentation,
  XLSX: FileSpreadsheet, ODS: FileSpreadsheet, CSV: Sheet, TSV: Sheet,
  EPUB: BookOpen, TXT: LetterText, MD: FileCode, Markdown: FileCode, HTML: FileCode,
  SRT: Captions, VTT: Captions,
  MP4: FileVideoCamera, MOV: FileVideoCamera, MKV: FileVideoCamera, WebM: FileVideoCamera,
  AVI: FileVideoCamera, WMV: FileVideoCamera,
  MP3: FileMusic, M4A: FileMusic, WAV: FileMusic, FLAC: FileMusic,
  OGG: FileMusic, Opus: FileMusic, AIFF: FileMusic, WMA: FileMusic,
  ZIP: FileArchive, TAR: FileArchive, GZIP: FileArchive,
  Convert: ArrowLeftRight, Compress: Shrink, Resize: Scaling, Crop, Rotate: RotateCw,
  "Rotate Pages": RotateCwSquare, "Remove Metadata": Eraser, "Strip Metadata": Eraser,
  "Edit Metadata": Tag, Inspect: Info, Rename: Pencil, Trim: Scissors, Merge, Split,
  Extract: PackageOpen, "Extract Frames": Film, "Extract Audio": AudioLines, "Extract Pages": FileOutput,
  "Mute Audio": VolumeX, "Remove Audio": VolumeX, "Change Bitrate": Gauge, Bitrate: Gauge,
  "Organize Pages": LayoutGrid, "Organize PDF": LayoutGrid, "Create Archive": Archive,
  "Find Duplicates": CopyCheck, Share: Share2, "Send via Bluetooth": Bluetooth,
  Terminal: SquareTerminal, Move: FolderInput, Copy, "Copy Path": Link,
  Duplicate: CopyPlus, "Float Shelf": PanelRight, "Add to Shelf": PanelRight, "More actions": Ellipsis,
};

export function iconFor(label: string): LucideIcon {
  return Object.hasOwn(LABEL_ICONS, label) ? LABEL_ICONS[label] : File;
}

const EXTENSION_ICONS = new Map<string, LucideIcon>();
for (const [icon, extensions] of [
  [FileImage, "jpg jpeg png webp heic heif tif tiff avif bmp gif svg"],
  [FileVideoCamera, "mp4 mov mkv webm avi wmv m4v"],
  [FileMusic, "mp3 m4a wav flac ogg opus aiff aif wma"],
  [FileText, "pdf docx doc odt rtf pages"],
  [LetterText, "txt"],
  [FileCode, "md markdown html htm"],
  [FileSpreadsheet, "xlsx xls ods"],
  [Sheet, "csv tsv"],
  [Presentation, "pptx ppt odp key"],
  [BookOpen, "epub"],
  [Captions, "srt vtt"],
  [FileArchive, "zip tar gz tgz rar 7z"],
] as const) {
  for (const extension of extensions.split(" ")) EXTENSION_ICONS.set(extension, icon);
}

/** File-type icon shown whenever the source has no thumbnail. */
export function hubIconFor(name: string): LucideIcon {
  const dot = name.lastIndexOf(".");
  return (dot > 0 ? EXTENSION_ICONS.get(name.slice(dot + 1).toLowerCase()) : undefined) ?? File;
}
