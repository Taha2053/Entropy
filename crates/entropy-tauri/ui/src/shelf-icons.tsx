import { File, FileArchive, FileAudio, FileImage, FileSpreadsheet, FileText, FileVideo, Folder, Presentation } from "lucide-react";

function iconFor(name: string) {
  if (name === "entropy-folder-symbolic") return Folder;
  const format = /^entropy-format-(.+)-symbolic$/.exec(name)?.[1] ?? "";
  if (/^(avif|bmp|gif|heic|jpeg|png|tiff|webp)$/.test(format)) return FileImage;
  if (/^(aac|aiff|flac|m4a|mp3|ogg|opus|wav|wma)$/.test(format)) return FileAudio;
  if (/^(avi|mkv|mov|mp4|webm|wmv)$/.test(format)) return FileVideo;
  if (/^(csv|ods|tsv|xlsx)$/.test(format)) return FileSpreadsheet;
  if (/^(tar|targz|zip)$/.test(format)) return FileArchive;
  if (format === "pptx") return Presentation;
  if (/^(docx|epub|html|md|pages|pdf|srt|txt|vtt)$/.test(format)) return FileText;
  return File;
}

export function ShelfIcon({ name }: { name: string }) {
  const Icon = iconFor(name);
  return <Icon className="shelf-icon" strokeWidth={1.5} aria-hidden="true" />;
}
