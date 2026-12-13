import { useEffect, useRef, useState, type FormEvent } from "react";
import { createRoot } from "react-dom/client";
import { installChromeGuards } from "@/lib/platform";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { Crop, FileText, Film, Gauge, Maximize2, Minimize2, Pencil, RotateCw, Scissors } from "lucide-react";
import { Button, PageScroll, SettingsGroup, SettingsRow, TitleBar, WindowFrame } from "@/components/ui";
import { ChoiceField, OperationFields, initialDraft, validateOperation, type Draft } from "./operation-form";
import { OperationPreview } from "./operation-preview";
import { useAppearance } from "./hooks/useTheme";
import { api, errorMessage } from "./lib/api";
import type { Settings } from "./lib/types";
import type { Choice, CollisionId, OperationPayload, SubmitInput } from "./operation-types";
import "./styles/app.css";
import "./styles/operation.css";

const COLLISIONS: readonly Choice<CollisionId>[] = [
  { id: "rename", label: "Auto-rename safely" },
  { id: "skip", label: "Skip existing" },
  { id: "fail", label: "Fail on collision" },
];

function operationError(reason: unknown, fallback: string) {
  console.error(reason);
  const message = errorMessage(reason);
  if (message.includes("selected files changed")) return "The selected files changed or could not be read. Select them again.";
  if (message.includes("dialog is no longer active") || message.includes("No operation dialog is active")) return "This operation has closed. Open it again to continue.";
  if (message.includes("Lossy compression is not available")) return "Lossy compression isn’t available for these files.";
  if (message.includes("merge requires at least 2 inputs")) return "Select at least two files to merge.";
  return fallback;
}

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
  const { options, errors } = validateOperation(payload.form, draft);
  const form = payload.form.form;
  const ToolIcon = form === "resize" ? Maximize2 : form === "crop" ? Crop
    : form === "rotate" ? RotateCw : form === "rename" ? Pencil : form === "trim" ? Scissors
    : form === "extract_frames" ? Film : form === "change_bitrate" ? Gauge
    : form === "compress" || form === "compress_media" ? Minimize2 : FileText;
  // The primary button names the action itself (Resize, Trim, Extract Frames), as native dialogs do.
  const action = payload.label;

  // The themed form is committed; hidden WebViews may suspend RAF callbacks.
  useEffect(() => {
    if (announced.current) return;
    announced.current = true;
    invoke("operation_ready", { session: payload.session }).catch((reason) => setError(operationError(reason, "Couldn’t show this operation.")));
  }, [payload.session]);

  const cancel = () => {
    invoke("operation_cancel", { session: payload.session }).catch((reason) => setError(operationError(reason, "Couldn’t cancel this operation.")));
  };

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !event.defaultPrevented && !busy) {
        event.preventDefault();
        cancel();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  });

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    if (busy || !options) return;
    setError(null);
    const input: SubmitInput = { collision, options };
    setBusy(true);
    try {
      // On success the native side closes this window.
      await invoke("operation_submit", { session: payload.session, input });
    } catch (reason) {
      setError(operationError(reason, "Couldn’t start the operation. Check the options and try again."));
      setBusy(false);
    }
  };

  const setField = (key: string, value: string | boolean) => setDraft((current) => ({ ...current, [key]: value }));

  return (
    <form className="tool-form" onSubmit={submit} noValidate>
      <TitleBar title={payload.label} icon={<ToolIcon strokeWidth={1.5} />} maximizable={false} minimizable={false} />
      <PageScroll className="tool-body">
        <p className="tool-note selectable">{summary(payload)}</p>
        <OperationPreview payload={payload} draft={draft} set={setField} busy={busy} />
        <SettingsGroup title="Options">
          <OperationFields spec={payload.form} draft={draft} errors={errors}
            set={setField}
            busy={busy} label={payload.label} count={payload.file_count} />
          <SettingsRow label="Save to" control={
            <span className="op-static selectable" title={payload.output_folder ?? undefined}>
              {payload.output_folder ?? "Beside each original file"}
            </span>
          } />
          <ChoiceField id="op-collision" label="Existing output" choices={COLLISIONS} value={collision} onChange={setCollision} disabled={busy} />
        </SettingsGroup>
      </PageScroll>
      <footer className="tool-footer">
        {error && <p className="ctl-error tool-error" role="alert">{error}</p>}
        <div className="tool-actions">
          <Button onClick={cancel} disabled={busy}>Cancel</Button>
          <Button variant="primary" type="submit" disabled={busy || !options}>{action}</Button>
        </div>
      </footer>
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
      .catch((reason) => mounted && setError(operationError(reason, "Couldn’t load this operation.")));
    return () => {
      mounted = false;
      unlisten?.();
    };
  }, []);

  return <WindowFrame>
    {payload && settings ? <OperationDialog payload={payload} settings={settings} /> : <>
      <TitleBar title="Operation" icon={<FileText strokeWidth={1.5} />} maximizable={false} minimizable={false} />
      <PageScroll className="tool-body">
        {error ? <p className="ctl-error" role="alert">{error}</p> : <p className="tool-note" role="status">Loading operation…</p>}
      </PageScroll>
    </>}
  </WindowFrame>;
}

installChromeGuards();
createRoot(document.getElementById("root")!).render(<OperationApp />);
