import { useEffect, useRef, useState } from "react";
import { KeyBadge, Select, SettingsGroup, SettingsRow, TextField, type ChoiceOption } from "@/components/ui";
import { WHEEL_CATEGORIES } from "@/components/wheel/WheelPreview";
import type { InstantSettings } from "@/hooks/useSettingsDraft";
import { api } from "@/lib/api";
import { DUPLICATE_MODIFIER, friendlyError, shortcutIssue } from "@/lib/errors";
import { MODIFIER_LABEL } from "@/lib/format";
import { sameShortcuts, SHORTCUT_SLOTS, shortcutText, withShortcut } from "@/lib/shortcuts";
import type { ModifierKey, Settings, ShortcutResolution, ShortcutSlot } from "@/lib/types";

const MODIFIERS: readonly ChoiceOption<ModifierKey>[] = (["shift", "control", "alt"] as const).map((value) => ({
  value, label: <KeyBadge>{MODIFIER_LABEL[value]}</KeyBadge>,
}));
type ModifierField = typeof WHEEL_CATEGORIES[number]["modifier"];
type ModifierSet = Pick<Settings, ModifierField>;

function ModifierSettings({ model }: { model: InstantSettings }) {
  const [proposed, setProposed] = useState<Partial<ModifierSet>>({});
  const chosen = { ...model.settings, ...proposed };
  function select(field: ModifierField, modifier: ModifierKey) {
    const next = { ...proposed, [field]: modifier };
    const values = { ...model.settings, ...next };
    if (new Set(WHEEL_CATEGORIES.map(({ modifier: key }) => values[key])).size !== WHEEL_CATEGORIES.length) {
      setProposed(next);
      return;
    }
    setProposed({});
    model.save(field, next);
  }
  return <SettingsGroup title="Wheel modifiers">
    {WHEEL_CATEGORIES.map(({ label, modifier: field }) => {
      const duplicate = WHEEL_CATEGORIES.some(({ modifier }) => modifier !== field && chosen[modifier] === chosen[field]);
      const error = duplicate ? DUPLICATE_MODIFIER : model.errors[field];
      return <SettingsRow key={field} label={label} htmlFor={field} error={error}>
        <Select id={field} aria-label={`${label} modifier`} aria-invalid={Boolean(error)} options={MODIFIERS}
          value={chosen[field]} onChange={(value) => select(field, value)} />
      </SettingsRow>;
    })}
    <p className="main-hint main-group-note">Each category uses a different modifier. To swap keys, change both selections.</p>
  </SettingsGroup>;
}

const VALIDATION_DELAY = 150;
type Draft = Partial<Record<ShortcutSlot, string>>;
const SYNTAX_HINT = "Use a key name or a combination like <Ctrl>o.";

export type ShortcutEditor = {
  draft: Draft;
  issues: ShortcutResolution | null;
  edit: (slot: ShortcutSlot, text: string) => void;
  discard: () => void;
};

export function useShortcutEditor(model: InstantSettings): ShortcutEditor {
  const { settings, showError, save } = model;
  const [draft, setDraft] = useState<Draft>({});
  const [issues, setIssues] = useState<ShortcutResolution | null>(null);
  const state = useRef({ draft, revision: 0, timer: 0 });
  useEffect(() => {
    const current = state.current;
    return () => { current.revision++; window.clearTimeout(current.timer); };
  }, []);

  function discard() {
    const current = state.current;
    current.revision++;
    window.clearTimeout(current.timer);
    current.draft = {};
    setDraft({});
    setIssues(null);
  }

  function edit(slot: ShortcutSlot, text: string) {
    const current = state.current;
    const next = { ...current.draft, [slot]: text };
    current.draft = next;
    setDraft(next);
    setIssues(null);
    showError(`shortcut-${slot}`);
    window.clearTimeout(current.timer);
    const revision = ++current.revision;
    current.timer = window.setTimeout(() => {
      const values = Object.entries(next) as [ShortcutSlot, string][];
      const proposed = values.reduce((map, [key, value]) => withShortcut(map, key, value), settings.shortcuts);
      if (sameShortcuts(proposed, settings.shortcuts)) { discard(); return; }
      void api.resolveShortcuts(proposed).then((result) => {
        if (revision !== current.revision) return;
        if (result.errors.length) { setIssues(result); return; }
        save(`shortcut-${slot}`, (latest) => ({ shortcuts: values.reduce((map, [key, value]) => withShortcut(map, key, value), latest.shortcuts) }));
        discard();
      }, (reason) => {
        if (revision === current.revision) {
          showError(`shortcut-${slot}`, friendlyError(reason, "Entropy could not check this shortcut."));
        }
      });
    }, VALIDATION_DELAY);
  }

  return { draft, issues, edit, discard };
}

function ShortcutFields({ model, editor, savedIssues }: {
  model: InstantSettings; editor: ShortcutEditor; savedIssues: ShortcutResolution | null;
}) {
  const { settings, errors } = model;
  const { draft, issues, edit } = editor;
  const visibleIssues = Object.keys(draft).length ? issues : savedIssues;
  return <SettingsGroup title="Keyboard shortcuts">
    {SHORTCUT_SLOTS.map(({ slot, label }) => {
      const id = `shortcut-${slot}`;
      const issue = visibleIssues?.errors.find((item) => item.slots.includes(slot));
      const note = visibleIssues?.notes.find((item) => item.slots.includes(slot));
      return <SettingsRow key={slot} label={label} htmlFor={id} hint={note ? shortcutIssue(note.message) : undefined}>
        <TextField id={id} className="main-shortcut-field" mono autoComplete="off" spellCheck={false} aria-describedby="shortcut-syntax"
          value={draft[slot] ?? shortcutText(settings.shortcuts, slot)} error={errors[id] ?? (issue && shortcutIssue(issue.message))}
          onChange={(event) => edit(slot, event.target.value)} />
      </SettingsRow>;
    })}
    <p id="shortcut-syntax" className="main-hint main-group-note">{SYNTAX_HINT}</p>
  </SettingsGroup>;
}

export function ShortcutsPage({ model, editor, savedIssues }: {
  model: InstantSettings; editor: ShortcutEditor; savedIssues: ShortcutResolution | null;
}) {
  return <div className="main-form">
    <ModifierSettings model={model} />
    <ShortcutFields model={model} editor={editor} savedIssues={savedIssues} />
  </div>;
}
