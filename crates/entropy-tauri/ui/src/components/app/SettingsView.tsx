import { useState } from "react";
import { PlainButton } from "@/components/controls/Controls";
import { Input } from "@/components/ui/input";
import { Toggle } from "@/components/app/Toggle";
import { Seg, type SegTab } from "@/components/glass/Seg";
import { useSettingsDraft } from "@/hooks/useSettingsDraft";
import { api, errorMessage } from "@/lib/api";
import { MODIFIER_LABEL } from "@/lib/format";
import { ActionVisibility } from "@/components/app/ActionVisibility";
import { DesktopDiagnostics } from "@/components/app/DesktopDiagnostics";
import { useShortcutResolution } from "@/hooks/useLocalShortcuts";
import { SHORTCUT_SLOTS, sameShortcuts, shortcutText, withShortcut } from "@/lib/shortcuts";
import type {
  AppInfo,
  BodyFont,
  CollisionPolicy,
  CompressionPreset,
  HeadingFont,
  Settings,
  ShortcutSlot,
  ThemeMode,
} from "@/lib/types";

type Props = {
  id: string;
  info: AppInfo;
  /** Saved settings. Edits stay in a draft until Save. */
  backend: Settings;
  /** Reports the draft for live preview, or null when it is discarded. */
  onPreview: (draft: Settings | null) => void;
  notify: (message: string, tone: "info" | "error") => void;
};

const THEMES: readonly SegTab<ThemeMode>[] = [
  { id: "system", label: "System" },
  { id: "light", label: "Light" },
  { id: "dark", label: "Dark" },
];

const HEADING_FONTS: readonly SegTab<HeadingFont>[] = [
  { id: "serif", label: "Serif" },
  { id: "sans", label: "Sans" },
  { id: "mono", label: "Mono" },
];

const BODY_FONTS: readonly SegTab<BodyFont>[] = [
  { id: "sans", label: "Sans" },
  { id: "mono", label: "Mono" },
];

const CATEGORIES = [
  { label: "Convert", enabled: "conversion_enabled", modifier: "conversion_modifier" },
  { label: "Tools", enabled: "tools_enabled", modifier: "tools_modifier" },
  { label: "Actions", enabled: "actions_enabled", modifier: "actions_modifier" },
] as const;

const clampInt = (value: string, min: number, max: number, fallback: number) => {
  const n = Math.round(Number(value));
  return Number.isFinite(n) ? Math.min(max, Math.max(min, n)) : fallback;
};

function NumberInput({ id, value, min, max, fallback = value, onValueChange }: {
  id: string;
  value: number;
  min: number;
  max: number;
  fallback?: number;
  onValueChange: (value: number) => void;
}) {
  // Keep the typed digits until blur; clamping each rendered character makes
  // values such as 300 impossible to enter when the minimum is 150.
  const [text, setText] = useState<string | null>(null);
  return (
    <Input
      id={id} type="number" min={min} max={max}
      value={text ?? value}
      onChange={(event) => {
        setText(event.target.value);
        onValueChange(clampInt(event.target.value, min, max, fallback));
      }}
      onBlur={() => setText(null)}
    />
  );
}

const SHORTCUT_HINTS: Record<ShortcutSlot, string> = {
  wheel: "Opens the wheel on the last files, or asks for files if there are none yet.",
  open: "Choose files, then open the wheel on them.",
  repeat: "Runs the last wheel action again on the same files.",
  settings: "Goes to this page.",
  cancel: "Discards unsaved edits and hides this window.",
};

export function SettingsView({ id, info, backend, onPreview, notify }: Props) {
  const { draft: settings, dirty, error, saving, set, cancel, reset, save } = useSettingsDraft(backend, onPreview);
  const [choosingOutput, setChoosingOutput] = useState(false);
  const wheelTriggers = settings.select_hold_enabled || settings.drag_trigger_enabled;
  // The unsaved draft is checked natively, like the GTK window. Saving is held back only when the
  // shortcuts were edited, so an old invalid file never blocks unrelated settings.
  const shortcutIssues = useShortcutResolution(settings.shortcuts, 150);
  const shortcutsBlocked =
    !sameShortcuts(settings.shortcuts, backend.shortcuts) && (shortcutIssues?.errors.length ?? 0) > 0;

  return (
    <div id={id} role="tabpanel" className="view">
      <section className="card" aria-labelledby="set-general">
        <h2 id="set-general">General</h2>
        <div className="toggles">
          <Toggle
            checked={settings.autostart_enabled}
            onChange={(autostart_enabled) => set({ autostart_enabled })}
            hint="Start the tray daemon when you sign in. Applies when saved."
          >
            Launch at login
          </Toggle>
        </div>
      </section>
      <section className="card" aria-labelledby="set-appearance">
        <h2 id="set-appearance">Appearance</h2>
        <p className="muted">Changes preview live and apply when you press Save.</p>
        <div className="field">
          <Seg tabs={THEMES} value={settings.theme} onChange={(theme) => set({ theme })} label="Theme" small />
        </div>
        <div className="settings-grid">
          <div className="field">
            <label htmlFor="accent">Accent color</label>
            <input
              id="accent"
              type="color"
              value={settings.accent_color.toLowerCase()}
              onChange={(e) => set({ accent_color: e.target.value.toUpperCase() })}
            />
          </div>
          <div className="field">
            <label htmlFor="text-color">Text color</label>
            <input
              id="text-color"
              type="color"
              value={settings.text_color.toLowerCase()}
              onChange={(e) => set({ text_color: e.target.value.toUpperCase() })}
            />
            <small>Must stay readable on the chosen theme to be saved.</small>
          </div>
        </div>
        <div className="settings-grid">
          <div className="field">
            <span>Heading font</span>
            <Seg tabs={HEADING_FONTS} value={settings.heading_font} onChange={(heading_font) => set({ heading_font })} label="Heading font" small />
          </div>
          <div className="field">
            <span>Body font</span>
            <Seg tabs={BODY_FONTS} value={settings.body_font} onChange={(body_font) => set({ body_font })} label="Body font" small />
            <small>Also used by the wheel. Serif is heading-only.</small>
          </div>
        </div>
      </section>

      <section className="card" aria-labelledby="set-wheel">
        <h2 id="set-wheel">Wheel</h2>
        <div className="settings-grid">
          <div className="field">
            <label htmlFor="wheel-size">Size ({settings.wheel_size}px)</label>
            <input
              id="wheel-size"
              type="range"
              min={240}
              max={440}
              step={10}
              value={settings.wheel_size}
              onChange={(e) => set({ wheel_size: clampInt(e.target.value, 240, 440, 320) })}
            />
          </div>
          <div className="field">
            <label htmlFor="wheel-opacity">Opacity ({Math.round(settings.wheel_opacity * 100)}%)</label>
            <input
              id="wheel-opacity"
              type="range"
              min={0.65}
              max={1}
              step={0.01}
              value={settings.wheel_opacity}
              onChange={(e) => set({ wheel_opacity: Number(e.target.value) })}
            />
          </div>
        </div>
        <div className="settings-grid">
          <div className="field">
            <label htmlFor="hold-delay">Hold delay (ms)</label>
            <NumberInput
              id="hold-delay" min={150} max={1000}
              value={settings.hold_delay_ms}
              onValueChange={(hold_delay_ms) => set({ hold_delay_ms })}
            />
          </div>
          <div className="field">
            <label htmlFor="drag-distance">Drag distance (px)</label>
            <NumberInput
              id="drag-distance" min={4} max={64}
              value={settings.drag_distance_threshold_px}
              onValueChange={(drag_distance_threshold_px) => set({ drag_distance_threshold_px })}
            />
          </div>
          <div className="field">
            <label htmlFor="drag-delay">Drag hover delay (ms)</label>
            <NumberInput
              id="drag-delay" min={100} max={1000}
              value={settings.drag_hover_delay_ms}
              onValueChange={(drag_hover_delay_ms) => set({ drag_hover_delay_ms })}
            />
          </div>
        </div>
        <div className="toggles">
          <Toggle checked={settings.animations_enabled} onChange={(v) => set({ animations_enabled: v })}>
            Animate the wheel
          </Toggle>
          <Toggle
            checked={settings.select_hold_enabled}
            onChange={(v) => set({ select_hold_enabled: v })}
            hint="Hold a modifier over selected files in a file manager."
          >
            Open on modifier hold
          </Toggle>
          <Toggle
            checked={settings.drag_trigger_enabled}
            onChange={(v) => set({ drag_trigger_enabled: v })}
            hint="Drag files and hover to open the wheel as a drop target."
          >
            Open while dragging
          </Toggle>
          <Toggle
            checked={info.paused}
            disabled={!wheelTriggers}
            onChange={(v) => api.setTriggersPaused(v).catch((e) => notify(errorMessage(e), "error"))}
            hint="Also in the tray menu."
          >
            Pause wheel triggers
          </Toggle>
        </div>
        <DesktopDiagnostics />
      </section>

      <section className="card" aria-labelledby="set-categories">
        <h2 id="set-categories">Categories and modifiers</h2>
        <p className="muted">Each category needs a different modifier. Changes apply when saved.</p>
        {CATEGORIES.map((category) => (
          <div className="settings-grid" key={category.enabled}>
            <Toggle
              checked={settings[category.enabled]}
              onChange={(enabled) => set({ [category.enabled]: enabled })}
            >
              {category.label}
            </Toggle>
            <div className="field">
              <label htmlFor={category.modifier}>{category.label} modifier</label>
              <select
                id={category.modifier}
                value={settings[category.modifier]}
                onChange={(e) => set({ [category.modifier]: e.target.value })}
              >
                {(["shift", "control", "alt"] as const).map((modifier) => (
                  <option key={modifier} value={modifier}>{MODIFIER_LABEL[modifier]}</option>
                ))}
              </select>
            </div>
          </div>
        ))}
      </section>
      <ActionVisibility
        hidden={settings.hidden_wheel_actions}
        onChange={(hidden_wheel_actions) => set({ hidden_wheel_actions })}
      />

      <section className="card" aria-labelledby="set-shortcuts">
        <h2 id="set-shortcuts">Keyboard shortcuts</h2>
        <p className="muted">
          Active while this window is focused. Formats such as &lt;Ctrl&gt;o, &lt;Alt&gt;w, space or Escape. Changes
          apply when saved.
        </p>
        <div className="settings-grid">
          {SHORTCUT_SLOTS.map((spec) => (
            <div className="field" key={spec.slot}>
              <label htmlFor={`shortcut-${spec.slot}`}>{spec.label}</label>
              <Input
                id={`shortcut-${spec.slot}`}
                type="text"
                value={shortcutText(settings.shortcuts, spec.slot)}
                spellCheck={false}
                autoComplete="off"
                aria-invalid={shortcutIssues?.errors.some((issue) => issue.slots.includes(spec.slot)) || undefined}
                onChange={(e) => set({ shortcuts: withShortcut(settings.shortcuts, spec.slot, e.target.value) })}
              />
              <small>{SHORTCUT_HINTS[spec.slot]}</small>
            </div>
          ))}
        </div>
        {shortcutIssues?.errors.map((issue) => (
          <p className="form-error" role="alert" key={issue.message}>
            {issue.message}
          </p>
        ))}
        {shortcutIssues?.notes.map((issue) => (
          <p className="muted" key={issue.message}>
            {issue.message}
          </p>
        ))}
      </section>

      <section className="card" aria-labelledby="set-processing">
        <h2 id="set-processing">Processing</h2>
        <div className="settings-grid">
          <div className="field">
            <label htmlFor="concurrency">Parallel jobs</label>
            <NumberInput
              id="concurrency"
              min={1}
              max={64}
              value={settings.concurrency}
              fallback={4}
              onValueChange={(concurrency) => set({ concurrency })}
            />
          </div>
          <div className="field">
            <label htmlFor="preset">Compression</label>
            <select
              id="preset"
              value={settings.compression_preset}
              onChange={(e) => set({ compression_preset: e.target.value as CompressionPreset })}
            >
              <option value="fast">Fast</option>
              <option value="balanced">Balanced</option>
              <option value="max">Maximum</option>
            </select>
          </div>
          <div className="field">
            <label htmlFor="collision">If a file already exists</label>
            <select
              id="collision"
              value={settings.collision_policy}
              onChange={(e) => set({ collision_policy: e.target.value as CollisionPolicy })}
            >
              <option value="rename">Rename the new file</option>
              <option value="skip">Skip it</option>
              <option value="ask">Ask me</option>
            </select>
          </div>
          <div className="field">
            <label htmlFor="output-dir">Output folder</label>
            <Input
              id="output-dir"
              type="text"
              value={settings.output_directory}
              placeholder="Beside the original file"
              onChange={(e) => set({ output_directory: e.target.value })}
            />
            <small>Leave empty to save next to the input.</small>
            <PlainButton
              disabled={choosingOutput}
              onClick={async () => {
                setChoosingOutput(true);
                try {
                  const directory = await api.chooseOutputDirectory();
                  if (directory !== null) set({ output_directory: directory });
                } catch (reason) {
                  notify(errorMessage(reason), "error");
                } finally {
                  setChoosingOutput(false);
                }
              }}
            >
              Choose folder
            </PlainButton>
          </div>
        </div>
      </section>

      <section className="card" aria-labelledby="set-history">
        <h2 id="set-history">History</h2>
        <div className="toggles">
          <Toggle checked={settings.history_enabled} onChange={(v) => set({ history_enabled: v })}>
            Keep job history
          </Toggle>
          <Toggle checked={settings.notifications_enabled} onChange={(v) => set({ notifications_enabled: v })}>
            Notifications
          </Toggle>
        </div>
        <div className="settings-grid">
          <div className="field">
            <label htmlFor="history-limit">History limit</label>
            <NumberInput
              id="history-limit"
              min={1}
              max={100000}
              value={settings.history_limit}
              fallback={1000}
              onValueChange={(history_limit) => set({ history_limit })}
            />
          </div>
        </div>
      </section>

      <div className="settings-bar">
        <PlainButton onClick={() => void save()} disabled={!dirty || saving || shortcutsBlocked}>
          Save
        </PlainButton>
        <PlainButton onClick={cancel} disabled={!dirty || saving}>
          Cancel
        </PlainButton>
        <PlainButton onClick={reset} disabled={saving}>
          Reset All Settings
        </PlainButton>
        {error && (
          <p className="form-error" role="alert">
            {error}
          </p>
        )}
      </div>
    </div>
  );
}
