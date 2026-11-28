import { Button, KeyBadge, SettingsGroup, SettingsRow } from "@/components/ui";
import { WHEEL_CATEGORIES, WheelPreview } from "@/components/wheel/WheelPreview";
import { MODIFIER_LABEL } from "@/lib/format";
import type { Settings } from "@/lib/types";

export function WelcomeView({ settings, onStart, error }: {
  settings: Settings;
  onStart: () => void;
  error?: string;
}) {
  return <div className="main-preview-layout">
    <section className="main-welcome">
      <h1>Get started with Entropy</h1>
      <div className="main-welcome-lead">
        <p>Press and hold a file to open the wheel.</p>
        <p>Move to an action.</p>
        <p>Release to run it.</p>
      </div>
      <p className="main-hint">When files are selected, hold a modifier to choose a category. Entropy keeps running in the tray when you close this window.</p>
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
      <WheelPreview size={settings.wheel_size} opacity={settings.wheel_opacity} settings={settings} />
    </aside>
  </div>;
}
