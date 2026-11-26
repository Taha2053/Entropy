import { useEffect, useRef, useState, type FormEvent } from "react";
import { createRoot } from "react-dom/client";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { GlowButton, PlainButton } from "./components/controls/Controls";
import { ChoiceField, FormError, OperationFields, buildOptions, initialDraft, type Draft } from "./operation-form";
import { useAppearance } from "./hooks/useTheme";
import { api, errorMessage } from "./lib/api";
import type { Settings } from "./lib/types";
import type { Choice, CollisionId, OperationPayload, SubmitInput } from "./operation-types";
import "./styles/app.css";
import "./operation.css";

const COLLISIONS: readonly Choice<CollisionId>[] = [
  { id: "rename", label: "Auto-rename safely" },
  { id: "skip", label: "Skip existing" },
  { id: "fail", label: "Fail on collision" },
];

function summary(payload: OperationPayload) {
  const shown = payload.file_names.join(", ");
  const more = payload.file_count - payload.file_names.length;
  return more > 0 ? `${shown} and ${more} more` : shown;
}

function OperationDialog({ payload, settings }: { payload: OperationPayload; settings: Settings }) {
  useAppearance(settings);
  const [draft, setDraft] = useState<Draft>(() => initialDraft(payload.form));
  const [collision, setCollision] = useState<CollisionId>(payload.collision);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const announced = useRef(false);

  // The themed form is committed; hidden WebViews may suspend RAF callbacks.
  useEffect(() => {
    if (announced.current) return;
    announced.current = true;
    invoke("operation_ready", { session: payload.session }).catch((reason) => setError(errorMessage(reason)));
  }, [payload.session]);

  const cancel = () => {
    invoke("operation_cancel", { session: payload.session }).catch((reason) => setError(errorMessage(reason)));
  };

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !busy) {
        event.preventDefault();
        cancel();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  });

  const submit = async (event?: FormEvent) => {
    event?.preventDefault();
    if (busy) return;
    setError(null);
    let input: SubmitInput;
    try {
      input = { collision, options: buildOptions(payload.form, draft) };
    } catch (reason) {
      if (!(reason instanceof FormError)) throw reason;
      setError(reason.message);
      return;
    }
    setBusy(true);
    try {
      // On success the native side closes this window.
      await invoke("operation_submit", { session: payload.session, input });
    } catch (reason) {
      setError(errorMessage(reason));
      setBusy(false);
    }
  };

  return (
    <form className="op-form" onSubmit={submit} noValidate>
      <header className="op-head">
        <h1>{payload.label}</h1>
        <p>{summary(payload)}</p>
      </header>
      <div className="op-fields">
        <OperationFields
          spec={payload.form}
          draft={draft}
          set={(key, value) => setDraft((current) => ({ ...current, [key]: value }))}
          busy={busy}
          label={payload.label}
          count={payload.file_count}
        />
        <div className="field">
          <span className="op-label">Save to</span>
          <span className="op-static">{payload.output_folder ?? "Beside each original file"}</span>
        </div>
        <ChoiceField id="op-collision" label="Existing output" choices={COLLISIONS} value={collision} onChange={setCollision} disabled={busy} />
      </div>
      {error && (
        <p className="form-error op-error" role="alert">
          {error}
        </p>
      )}
      <div className="op-actions">
        <PlainButton onClick={cancel} disabled={busy}>
          Cancel
        </PlainButton>
        <GlowButton type="submit" disabled={busy}>
          Run
        </GlowButton>
      </div>
    </form>
  );
}

function OperationApp() {
  const [settings, setSettings] = useState<Settings | null>(null);
  const [payload, setPayload] = useState<OperationPayload | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let mounted = true;
    let unlisten: (() => void) | undefined;
    void listen<Settings>("settings:changed", (event) => {
      if (mounted) setSettings(event.payload);
    })
      .then((off) => {
        if (!mounted) {
          off();
          return;
        }
        unlisten = off;
        return Promise.all([api.getSettings(), invoke<OperationPayload>("operation_payload")])
          .then(([saved, loaded]) => {
            if (!mounted) return;
            setSettings((current) => current ?? saved);
            setPayload(loaded);
          });
      })
      .catch((reason) => mounted && setError(errorMessage(reason)));
    return () => {
      mounted = false;
      unlisten?.();
    };
  }, []);

  if (payload && settings) return <OperationDialog payload={payload} settings={settings} />;
  if (!error) return null;
  return (
    <div className="op-form">
      <p className="form-error op-error" role="alert">
        {error}
      </p>
    </div>
  );
}

createRoot(document.getElementById("root")!).render(<OperationApp />);
