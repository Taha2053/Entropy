import { Button, KeyBadge, SettingsGroup, SettingsRow } from "@/components/ui";
import { WHEEL_CATEGORIES, WheelPreview } from "@/components/wheel/WheelPreview";
import { SIDE_PREVIEW_SIZE } from "@/components/app/PreferencesPages";
import { MODIFIER_LABEL } from "@/lib/format";
import type { Settings } from "@/lib/types";

const STEPS = ["Press and hold a file to open the wheel.", "Move to an action.", "Release to run it."];

export function WelcomeView({ settings, onStart, error }: {
  settings: Settings;
  onStart: () => void;
  error?: string;
}) {
  return <div className="main-preview-layout main-preview-side">
    <section className="main-welcome">
      <h1>Get started with Entropy</h1>
      <div className="ctl-settings-inset main-steps">
        {STEPS.map((text, index) => <div key={text} className="main-step">
          <span className="main-step-number" aria-hidden="true">{index + 1}</span>{text}
        </div>)}
      </div>
      <p className="main-hint">When files are selected, hold a modifier to choose a category. Entropy keeps running in the tray when you close this window.</p>
      <p className="main-hint">On Wayland, a small helper (entropy-input) can see keyboard and mouse input, but only reacts to Shift, Ctrl, Alt and mouse drags. It ignores every other key, records no input and sends nothing off your device.</p>
      <SettingsGroup title="Wheel modifiers">
        {WHEEL_CATEGORIES.map(({ id, label, icon: Icon, enabled, modifier }) => (
          <SettingsRow key={id} label={<span className="main-icon-label"><Icon strokeWidth={1.5} aria-hidden="true" />{label}</span>}
            hint={settings[enabled] ? undefined : "Turned off"}>
            <KeyBadge large>{MODIFIER_LABEL[settings[modifier]]}</KeyBadge>
          </SettingsRow>
        ))}
      </SettingsGroup>
      <div className="main-welcome-start">
        <Button variant="primary" size="lg" onClick={onStart}>Get started</Button>
        {error && <p className="ctl-error" role="alert">{error}</p>}
      </div>
    </section>
    <aside className="main-wheel-preview" aria-label="Interactive wheel preview">
      <WheelPreview size={SIDE_PREVIEW_SIZE} fit opacity={settings.wheel_opacity} settings={settings} />
    </aside>
  </div>;
}
