import type { ReactNode } from "react";

/** Labelled on/off control over a real checkbox (role switch). */
export function Toggle({
  checked,
  onChange,
  children,
  hint,
  disabled,
}: {
  checked: boolean;
  onChange: (value: boolean) => void;
  children: ReactNode;
  hint?: string;
  disabled?: boolean;
}) {
  return (
    <label className="toggle">
      <input
        type="checkbox"
        role="switch"
        checked={checked}
        disabled={disabled}
        onChange={(event) => onChange(event.target.checked)}
      />
      <span className="toggle-text">
        {children}
        {hint && <small>{hint}</small>}
      </span>
    </label>
  );
}
