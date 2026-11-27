import { useEffect, useId, useState } from "react";
import { api, errorMessage } from "@/lib/api";
import type { DesktopTriggerStatus } from "@/lib/types";

type Check = { kind: "checking" } | { kind: "ready"; status: DesktopTriggerStatus } | { kind: "error"; message: string };

const TRIGGERS_TITLE = "Global triggers";

const ROWS: Record<DesktopTriggerStatus, { title: string; subtitle: string; state: string }> = {
  x11_available: {
    title: "Dolphin AT-SPI accessibility",
    subtitle: "Required for selection reading without clipboard interference",
    state: "Active",
  },
  x11_accessibility_unavailable: {
    title: "Dolphin AT-SPI accessibility",
    subtitle: "Required for selection reading without clipboard interference",
    state: "Unavailable",
  },
  windows_available: {
    title: TRIGGERS_TITLE,
    subtitle: "Modifier-hold and drag triggers over File Explorer selections",
    state: "Active",
  },
  windows_unavailable: {
    title: TRIGGERS_TITLE,
    subtitle: "Modifier-hold and drag triggers over File Explorer selections",
    state: "Unavailable",
  },
  unsupported_session: {
    title: TRIGGERS_TITLE,
    subtitle: "Modifier-hold and drag triggers need an X11 session. Right-click actions and this app still work.",
    state: "Disabled",
  },
};

/**
 * Read-only readiness of the global triggers. Asked once on mount and again when the window
 * regains focus; a check still in flight absorbs further requests. No timers, no retries: a failed
 * request is shown as a failed check, never as a measured "Unavailable".
 */
export function DesktopDiagnostics() {
  const [check, setCheck] = useState<Check>({ kind: "checking" });
  const titleId = useId();

  useEffect(() => {
    let mounted = true;
    let inFlight = false;
    const refresh = () => {
      if (inFlight) return;
      inFlight = true;
      api.desktopTriggerStatus().then(
        (status) => mounted && setCheck({ kind: "ready", status }),
        (error) => mounted && setCheck({ kind: "error", message: errorMessage(error) }),
      ).finally(() => {
        inFlight = false;
      });
    };
    refresh();
    window.addEventListener("focus", refresh);
    return () => {
      mounted = false;
      window.removeEventListener("focus", refresh);
    };
  }, []);

  const row =
    check.kind === "ready"
      ? ROWS[check.status]
      : { title: TRIGGERS_TITLE, subtitle: "Checking the desktop session", state: "Checking" };
  const state = check.kind === "error" ? "Check failed" : row.state;
  const subtitle = check.kind === "error" ? check.message : row.subtitle;

  return (
    <div className="field" role="group" aria-labelledby={titleId}>
      <span id={titleId}>{row.title}</span>
      <span className="muted" role="status" aria-live="polite">
        {state}
      </span>
      <small>{subtitle}</small>
    </div>
  );
}
