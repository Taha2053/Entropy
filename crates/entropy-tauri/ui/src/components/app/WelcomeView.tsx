import { PlainButton } from "@/components/controls/Controls";
import { MODIFIER_LABEL } from "@/lib/format";
import type { AppInfo, Settings } from "@/lib/types";

type Props = {
  id: string;
  info: AppInfo;
  settings: Settings;
  onDismiss: () => void;
};

const WHEELS = [
  { label: "Convert formats", enabled: "conversion_enabled", modifier: "conversion_modifier" },
  { label: "File tools", enabled: "tools_enabled", modifier: "tools_modifier" },
  { label: "File actions", enabled: "actions_enabled", modifier: "actions_modifier" },
] as const;

/** Onboarding and trigger status. Entropy has no file workspace: files are handled from the file manager. */
export function WelcomeView({ id, info, settings, onDismiss }: Props) {
  return (
    <div id={id} role="tabpanel" className="view">
      <section className="card" aria-labelledby="welcome-title">
        <h2 id="welcome-title">Hold a key. Pick a slice.</h2>
        <p>
          Select files in your file manager and hold a modifier key to open the wheel at the cursor. Release over a
          slice to run it. Entropy keeps running in the tray when this window is closed.
        </p>
        <ul className="keys">
          {WHEELS.map((wheel) => (
            <li key={wheel.label} className={settings[wheel.enabled] ? undefined : "off"}>
              <kbd>{MODIFIER_LABEL[settings[wheel.modifier]]}</kbd>
              <span>{wheel.label}</span>
            </li>
          ))}
        </ul>
        {!settings.onboarding_completed && (
          <div className="row">
            <PlainButton onClick={onDismiss}>Got it</PlainButton>
          </div>
        )}
      </section>

      <section className="card" aria-labelledby="status-title">
        <h2 id="status-title">Status</h2>
        <dl className="status">
          <dt>Engines</dt>
          <dd className={info.engine_error ? "bad" : undefined}>
            {info.engine_ready ? "Ready" : (info.engine_error ?? "Loading")}
          </dd>
          <dt>Wheel triggers</dt>
          <dd>
            {info.paused
              ? "Paused"
              : settings.select_hold_enabled || settings.drag_trigger_enabled
                ? "Active"
                : "Turned off"}
          </dd>
          <dt>Platform</dt>
          <dd className="mono">{info.platform}</dd>
          <dt>Version</dt>
          <dd className="mono">{info.version}</dd>
        </dl>
      </section>
    </div>
  );
}
