import { useEffect, useState } from "react";
import { Segmented, Select, SettingsGroup, SettingsRow, Switch, type ChoiceOption } from "@/components/ui";
import { WHEEL_CATEGORIES } from "@/components/wheel/WheelPreview";
import { api } from "@/lib/api";
import { friendlyError } from "@/lib/errors";
import type { ConfigurableWheelItem, FileKind, HiddenWheelAction, WheelCategory } from "@/lib/wheelTypes";

const KINDS: readonly { id: FileKind; label: string }[] = [
  { id: "Image", label: "Images" }, { id: "Video", label: "Video" },
  { id: "Audio", label: "Audio" }, { id: "Pdf", label: "PDF" },
  { id: "Document", label: "Documents" }, { id: "Slide", label: "Presentations" },
  { id: "Spreadsheet", label: "Spreadsheets" }, { id: "Subtitle", label: "Subtitles" },
  { id: "Archive", label: "Archives" }, { id: "Directory", label: "Folders" },
  { id: "Unknown", label: "Other files" },
];
const KIND_OPTIONS = KINDS.map(({ id, label }) => ({ value: id, label }));
const CATEGORIES: readonly ChoiceOption<WheelCategory>[] = WHEEL_CATEGORIES.map(({ id, label }) => ({ value: id, label }));

type Props = {
  hidden: HiddenWheelAction[];
  onChange: (kind: FileKind, action: HiddenWheelAction["action"], visible: boolean, row: string) => void;
  saveErrors: Partial<Record<string, string>>;
};

export function ActionVisibility({ hidden, onChange, saveErrors }: Props) {
  const [kind, setKind] = useState<FileKind>("Image");
  const [category, setCategory] = useState<WheelCategory>("Conversion");
  const [items, setItems] = useState<ConfigurableWheelItem[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    setError(null);
    // Keep the current rows on screen until the new list arrives so the page height (and the
    // reader's scroll position) does not collapse and jump while switching file type or category.
    api.configurableActions(kind, category)
      .then((catalog) => { if (!cancelled) setItems(catalog); })
      .catch((reason) => { if (!cancelled) setError(friendlyError(reason, "Entropy could not load actions for this file type.")); })
      .finally(() => { if (!cancelled) setLoading(false); });
    return () => { cancelled = true; };
  }, [kind, category]);

  return <SettingsGroup title="Wheel action visibility" aria-busy={loading}>
    <SettingsRow label="File type"><Select value={kind} onChange={setKind} options={KIND_OPTIONS} aria-label="File type" /></SettingsRow>
    <SettingsRow label="Category" className="main-wide-control">
      <Segmented value={category} onChange={setCategory} options={CATEGORIES} aria-label="Action category" />
    </SettingsRow>
    {error ? <p className="ctl-error main-group-note" role="alert">{error}</p>
      : loading && items.length === 0 ? <p className="main-hint main-group-note" role="status">Loading actions…</p>
        : items.length === 0 ? <p className="main-hint main-group-note">No actions in this category for this file type.</p>
          : items.map((item) => {
            const actionKey = JSON.stringify(item.action);
            const row = `action-visibility:${kind}:${actionKey}`;
            const rest = hidden.filter((entry) => entry.kind !== kind || JSON.stringify(entry.action) !== actionKey);
            return <SettingsRow key={row} label={item.label} hint={item.description} error={saveErrors[row]}>
              <Switch aria-label={item.label} aria-invalid={Boolean(saveErrors[row])} checked={rest.length === hidden.length} onChange={(visible) => {
                onChange(kind, item.action, visible, row);
              }} />
            </SettingsRow>;
          })}
  </SettingsGroup>;
}
