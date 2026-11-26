import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Seg, type SegTab } from "@/components/glass/Seg";
import { Toggle } from "@/components/app/Toggle";
import { errorMessage } from "@/lib/api";
import type { ConfigurableWheelItem, FileKind, HiddenWheelAction, WheelCategory } from "@/lib/wheelTypes";

const KINDS: readonly { id: FileKind; label: string }[] = [
  { id: "Image", label: "Images" }, { id: "Video", label: "Video" },
  { id: "Audio", label: "Audio" }, { id: "Pdf", label: "PDF" },
  { id: "Document", label: "Documents" }, { id: "Slide", label: "Presentations" },
  { id: "Spreadsheet", label: "Spreadsheets" }, { id: "Subtitle", label: "Subtitles" },
  { id: "Archive", label: "Archives" }, { id: "Directory", label: "Folders" },
  { id: "Unknown", label: "Other files" },
];
const CATEGORIES: readonly SegTab<WheelCategory>[] = [
  { id: "Conversion", label: "Convert" },
  { id: "ProcessingTools", label: "Tools" },
  { id: "FileActions", label: "Actions" },
];

type Props = {
  hidden: HiddenWheelAction[];
  onChange: (hidden: HiddenWheelAction[]) => void;
};

export function ActionVisibility({ hidden, onChange }: Props) {
  const [kind, setKind] = useState<FileKind>("Image");
  const [category, setCategory] = useState<WheelCategory>("Conversion");
  const [items, setItems] = useState<ConfigurableWheelItem[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    setError(null);
    invoke<ConfigurableWheelItem[]>("configurable_actions", { kind, category })
      .then((catalog) => { if (!cancelled) setItems(catalog); })
      .catch((reason) => { if (!cancelled) setError(errorMessage(reason)); })
      .finally(() => { if (!cancelled) setLoading(false); });
    return () => { cancelled = true; };
  }, [kind, category]);

  return (
    <section className="card" aria-labelledby="set-actions">
      <h2 id="set-actions">Wheel action visibility</h2>
      <p className="muted">Hidden actions stay hidden when this file type is part of a mixed selection. Changes apply on Save.</p>
      <div className="field">
        <label htmlFor="action-file-kind">File type</label>
        <select id="action-file-kind" value={kind} onChange={(event) => setKind(event.target.value as FileKind)}>
          {KINDS.map((entry) => <option key={entry.id} value={entry.id}>{entry.label}</option>)}
        </select>
      </div>
      <Seg tabs={CATEGORIES} value={category} onChange={setCategory} label="Action category" small />
      <div className="toggles" aria-busy={loading}>
        {error ? <p className="form-error" role="alert">{error}</p> : loading ? <p className="muted">Loading actions…</p> : items.length === 0 ? (
          <p className="muted">No actions in this category for this file type.</p>
        ) : items.map((item) => {
          const actionKey = JSON.stringify(item.action);
          return (
            <Toggle
              key={actionKey}
              checked={!hidden.some((entry) => entry.kind === kind && JSON.stringify(entry.action) === actionKey)}
              hint={item.description}
              onChange={(visible) => onChange(visible ? hidden.filter((entry) => entry.kind !== kind || JSON.stringify(entry.action) !== actionKey) : [...hidden, { kind, action: item.action }])}
            >
              {item.label}
            </Toggle>
          );
        })}
      </div>
    </section>
  );
}
