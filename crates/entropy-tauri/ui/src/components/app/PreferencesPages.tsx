import { useState, type ReactNode } from "react";
import { Monitor, Moon, Sun } from "lucide-react";
import { Button, ColorWell, NumberField, PathField, Segmented, Select, SettingsGroup, SettingsRow, Slider, Switch, type ChoiceOption } from "@/components/ui";
import { WHEEL_CATEGORIES, WheelPreview } from "@/components/wheel/WheelPreview";
import type { InstantSettings } from "@/hooks/useSettingsDraft";
import { api } from "@/lib/api";
import { friendlyError } from "@/lib/errors";
import type { AppInfo, BodyFont, CollisionPolicy, CompressionPreset, HeadingFont, Settings, ThemeMode } from "@/lib/types";
import { ActionVisibility } from "./ActionVisibility";
import { DesktopDiagnostics } from "./DesktopDiagnostics";

/** The Size setting range (entropy-core config). */
const WHEEL_SIZE_MIN = 240;
const WHEEL_SIZE_MAX = 400;
/** Welcome and Appearance previews are fixed: the largest wheel, fitted to the side column. */
export const SIDE_PREVIEW_SIZE = WHEEL_SIZE_MAX;

export const PAGE_FIELDS = {
  general: ["autostart_enabled", "select_hold_enabled", "drag_trigger_enabled"],
  appearance: ["theme", "accent_color", "heading_font", "body_font"],
  wheel: ["wheel_size", "wheel_opacity", "hold_delay_ms", "drag_distance_threshold_px", "drag_hover_delay_ms", "animations_enabled", "conversion_enabled", "tools_enabled", "actions_enabled", "hidden_wheel_actions"],
  shortcuts: ["conversion_modifier", "tools_modifier", "actions_modifier", "shortcuts"],
  processing: ["concurrency", "compression_preset", "collision_policy", "output_directory"],
  jobs: ["history_enabled", "history_limit", "notifications_enabled"],
} as const satisfies Record<string, readonly (keyof Settings)[]>;

type ToggleKey = { [K in keyof Settings]: Settings[K] extends boolean ? K : never }[keyof Settings];
type NumberKey = { [K in keyof Settings]: Settings[K] extends number ? K : never }[keyof Settings];
type ChoiceKey = "heading_font" | "body_font" | "compression_preset" | "collision_policy";

function ToggleSetting({ model, field, label, hint, disabled }: {
  model: InstantSettings; field: ToggleKey; label: string; hint?: ReactNode; disabled?: boolean;
}) {
  return <SettingsRow label={label} hint={hint} htmlFor={field} error={model.errors[field]}>
    <Switch id={field} checked={model.settings[field]} disabled={disabled} aria-invalid={Boolean(model.errors[field])}
      onChange={(value) => model.set(field, value)} />
  </SettingsRow>;
}

function NumberSetting({ model, field, label, hint, min, max, unit }: {
  model: InstantSettings; field: NumberKey; label: string; hint?: string; min: number; max: number; unit?: string;
}) {
  return <SettingsRow label={label} hint={hint} htmlFor={field}>
    <NumberField id={field} className="main-number" value={model.settings[field]} min={min} max={max} unit={unit}
      error={model.errors[field]} onCommit={(value) => {
        if (Number.isInteger(value)) model.set(field, value);
        else model.showError(field, field === "concurrency" ? "Enter a number from 1 to 64." : `Enter a whole number from ${min} to ${max}.`);
      }} />
  </SettingsRow>;
}

function ChoiceSetting<K extends ChoiceKey>({ model, field, label, hint, options }: {
  model: InstantSettings; field: K; label: string; hint?: string; options: readonly ChoiceOption<Settings[K]>[];
}) {
  return <SettingsRow label={label} hint={hint} htmlFor={field} error={model.errors[field]}>
    <Select id={field} options={options} value={model.settings[field]} aria-invalid={Boolean(model.errors[field])}
      onChange={(value) => model.set(field, value)} />
  </SettingsRow>;
}

export function GeneralPage({ model, info }: { model: InstantSettings; info: AppInfo }) {
  const { settings } = model;
  const hasTriggers = settings.select_hold_enabled || settings.drag_trigger_enabled;
  return <div className="main-form">
    <SettingsGroup title="Startup">
      <ToggleSetting model={model} field="autostart_enabled" label="Launch at login" hint="Keep Entropy available from the tray when you sign in." />
    </SettingsGroup>
    <SettingsGroup title="Desktop triggers">
      <ToggleSetting model={model} field="select_hold_enabled" label="Open on modifier hold" hint="Hold a modifier over selected files in the file manager." />
      <ToggleSetting model={model} field="drag_trigger_enabled" label="Open while dragging" hint="Drag files and hover to open the wheel as a drop target." />
      <ToggleSetting model={model} field="triggers_paused" label="Pause wheel triggers" disabled={!hasTriggers} hint="Triggers stay paused after a restart. Resume here or from the tray." />
      <DesktopDiagnostics />
    </SettingsGroup>
    <SettingsGroup title="Status">
      <SettingsRow label="Processing engines" hint={info.engine_error || undefined}>
        {info.engine_ready ? "Ready" : info.engine_error ? "Unavailable" : "Loading…"}
      </SettingsRow>
      <SettingsRow label="Wheel triggers">{settings.triggers_paused ? "Paused" : hasTriggers ? "Active" : "Turned off"}</SettingsRow>
      <SettingsRow label="Platform"><span className="mono">{info.platform}</span></SettingsRow>
      <SettingsRow label="Version"><span className="mono">{info.version}</span></SettingsRow>
    </SettingsGroup>
  </div>;
}

const THEMES: readonly ChoiceOption<ThemeMode>[] = [
  { value: "system", label: "System", icon: <Monitor strokeWidth={1.5} /> },
  { value: "light", label: "Light", icon: <Sun strokeWidth={1.5} /> },
  { value: "dark", label: "Dark", icon: <Moon strokeWidth={1.5} /> },
];
const BODY_FONTS: readonly ChoiceOption<BodyFont>[] = [{ value: "sans", label: "Sans" }, { value: "mono", label: "Mono" }];
const HEADING_FONTS: readonly ChoiceOption<HeadingFont>[] = [{ value: "serif", label: "Serif" }, ...BODY_FONTS];

/** Welcome and Appearance show a side preview fitted to its column. The Wheel page stacks
 * `above`, then the preview at the user's real wheel size, then the rest of the form. */
function WithPreview({ settings, real, above, children }: { settings: Settings; real?: boolean; above?: ReactNode; children: ReactNode }) {
  if (real) {
    return <div className="main-preview-layout">
      {above && <div className="main-form">{above}</div>}
      <aside className="main-wheel-preview" aria-label="Interactive wheel preview">
        <WheelPreview size={settings.wheel_size} reserve={WHEEL_SIZE_MAX} opacity={settings.wheel_opacity} settings={settings} />
      </aside>
      <div className="main-form">{children}</div>
    </div>;
  }
  return <div className="main-preview-layout main-preview-side">
    <div className="main-form">{children}</div>
    <aside className="main-wheel-preview" aria-label="Interactive wheel preview">
      <WheelPreview size={SIDE_PREVIEW_SIZE} fit opacity={settings.wheel_opacity} settings={settings} />
    </aside>
  </div>;
}

export function AppearancePage({ model }: { model: InstantSettings }) {
  const { settings, errors, set } = model;
  return <WithPreview settings={settings}>
    <SettingsGroup title="Theme">
      <SettingsRow label="Appearance" className="main-wide-control" error={errors.theme}>
        <Segmented aria-label="Theme" options={THEMES} value={settings.theme} aria-invalid={Boolean(errors.theme)} onChange={(value) => set("theme", value)} />
      </SettingsRow>
    </SettingsGroup>
    <SettingsGroup title="Colours">
      <SettingsRow label="Accent colour" htmlFor="accent_color" className="main-wide-control">
        <ColorWell id="accent_color" label="Choose accent colour" value={settings.accent_color} presets error={errors.accent_color} onChange={(value) => set("accent_color", value)} />
      </SettingsRow>
    </SettingsGroup>
    <SettingsGroup title="Typography">
      <ChoiceSetting model={model} field="heading_font" label="Heading font" options={HEADING_FONTS} />
      <ChoiceSetting model={model} field="body_font" label="Body font" hint="Also used by the wheel." options={BODY_FONTS} />
    </SettingsGroup>
  </WithPreview>;
}

export function WheelPage({ model }: { model: InstantSettings }) {
  const { settings, errors, save, set } = model;
  return <WithPreview settings={settings} real above={<SettingsGroup title="Wheel appearance">
      <SettingsRow label="Size" className="main-wide-control">
        <Slider aria-label="Wheel size" value={settings.wheel_size} min={WHEEL_SIZE_MIN} max={WHEEL_SIZE_MAX} unit="px" error={errors.wheel_size} onChange={(value) => set("wheel_size", value)} />
      </SettingsRow>
      <SettingsRow label="Opacity" className="main-wide-control">
        <Slider aria-label="Wheel opacity" value={Math.round(settings.wheel_opacity * 100)} min={65} max={100} unit="%" error={errors.wheel_opacity} onChange={(value) => set("wheel_opacity", value / 100)} />
      </SettingsRow>
      <ToggleSetting model={model} field="animations_enabled" label="Animate the wheel" />
    </SettingsGroup>}>
    <SettingsGroup title="Gesture timing">
      <NumberSetting model={model} field="hold_delay_ms" label="Hold delay" min={150} max={1000} unit="ms" />
      <NumberSetting model={model} field="drag_distance_threshold_px" label="Drag distance" min={4} max={64} unit="px" />
      <NumberSetting model={model} field="drag_hover_delay_ms" label="Drag hover delay" min={100} max={1000} unit="ms" />
    </SettingsGroup>
    <SettingsGroup title="Categories">
      {WHEEL_CATEGORIES.map(({ id, label, enabled }) => <ToggleSetting key={id} model={model} field={enabled} label={label} />)}
    </SettingsGroup>
    <ActionVisibility hidden={settings.hidden_wheel_actions} saveErrors={errors} onChange={(kind, action, visible, row) => {
      const key = JSON.stringify(action);
      save(row, (current) => {
        const rest = current.hidden_wheel_actions.filter((entry) => entry.kind !== kind || JSON.stringify(entry.action) !== key);
        return { hidden_wheel_actions: visible ? rest : [...rest, { kind, action }] };
      });
    }} />
  </WithPreview>;
}

const COMPRESSION: readonly ChoiceOption<CompressionPreset>[] = [
  { value: "fast", label: "Light" }, { value: "balanced", label: "Balanced" }, { value: "max", label: "Strong" },
];
const COLLISIONS: readonly ChoiceOption<CollisionPolicy>[] = [
  { value: "rename", label: "Rename" }, { value: "skip", label: "Skip" },
];

export function ProcessingPage({ model }: { model: InstantSettings }) {
  const { settings, errors, showError, set } = model;
  const [choosing, setChoosing] = useState(false);
  async function chooseFolder() {
    setChoosing(true);
    showError("output_directory");
    try {
      const folder = await api.chooseOutputDirectory();
      if (folder !== null) set("output_directory", folder);
    } catch (reason) {
      showError("output_directory", friendlyError(reason, "Entropy could not open the folder picker."));
    } finally {
      setChoosing(false);
    }
  }
  return <div className="main-form">
    <SettingsGroup title="Processing defaults">
      <NumberSetting model={model} field="concurrency" label="Parallel jobs" min={1} max={64} />
      <ChoiceSetting model={model} field="compression_preset" label="Compression"
        hint="Stronger compression makes smaller files at the cost of quality." options={COMPRESSION} />
    </SettingsGroup>
    <SettingsGroup title="Output">
      <ChoiceSetting model={model} field="collision_policy" label="If a file already exists" options={COLLISIONS} />
      <SettingsRow label="Output folder" htmlFor="output_directory" className="main-output-row">
        <PathField id="output_directory" value={settings.output_directory} disabled={choosing} error={errors.output_directory} onBrowse={() => void chooseFolder()} />
        {settings.output_directory && <Button size="sm" variant="ghost" disabled={choosing} onClick={() => set("output_directory", "")}>Use original folder</Button>}
      </SettingsRow>
    </SettingsGroup>
  </div>;
}

export function JobSettings({ model, reset }: { model: InstantSettings; reset: ReactNode }) {
  return <SettingsGroup title="History and notifications">
    <ToggleSetting model={model} field="history_enabled" label="Keep job history" />
    <NumberSetting model={model} field="history_limit" label="History limit" min={1} max={100000} />
    <ToggleSetting model={model} field="notifications_enabled" label="Desktop notifications" />
    <SettingsRow label="Restore job settings">{reset}</SettingsRow>
  </SettingsGroup>;
}
