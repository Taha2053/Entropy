import { useEffect, useMemo, useRef, useState, type FormEvent } from "react";
import { createRoot } from "react-dom/client";
import { installChromeGuards } from "@/lib/platform";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { Tags } from "lucide-react";
import { Button, PageScroll, SettingsGroup, SettingsRow, TextField, TitleBar, WindowFrame } from "@/components/ui";
import { useAppearance } from "./hooks/useTheme";
import { api, errorMessage } from "./lib/api";
import type { Settings } from "./lib/types";
import "./styles/app.css";
import "./styles/operation.css";
import "./styles/metadata.css";

/** Mirrors `MetadataPayload` in metadata_editor.rs; never contains a path. */
type FieldView = { key: string; label: string; value: string; hint: string | null };
type MetadataPayload = {
  session: string;
  heading: string;
  description: string;
  many: boolean;
  max_chars: number;
  fields: FieldView[];
};

function metadataError(reason: unknown, fallback: string) {
  console.error(reason);
  const message = errorMessage(reason);
  if (message.includes("editor is no longer active") || message.includes("No metadata editor is active")) return "This editor has closed. Open it again to make changes.";
  if (message.includes("selection no longer matches")) return "The selected files changed. Select them again before editing.";
  if (message.includes("Change at least one field")) return "Change at least one field before saving.";
  if (message.includes("Permission denied") || message.includes("permission denied")) return "Entropy doesn’t have permission to change these files.";
  return fallback;
}

function Appearance({ settings }: { settings: Settings }) {
  useAppearance(settings);
  return null;
}

function MetadataApp() {
  const [settings, setSettings] = useState<Settings | null>(null);
  const [payload, setPayload] = useState<MetadataPayload | null>(null);
  const [values, setValues] = useState<Record<string, string>>({});
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const announced = useRef(false);

  useEffect(() => {
    let mounted = true;
    const changed = listen<Settings>("settings:changed", (event) => setSettings(event.payload));
    void changed
      .then(() => Promise.all([api.getSettings(), invoke<MetadataPayload>("metadata_payload")]))
      .then(([saved, loaded]) => {
        if (!mounted) return;
        setSettings((current) => current ?? saved);
        setValues(Object.fromEntries(loaded.fields.map((field) => [field.key, field.value])));
        setPayload(loaded);
      })
      .catch((reason) => mounted && setError(metadataError(reason, "Couldn’t load the metadata editor.")));
    return () => {
      mounted = false;
      void changed.then((off) => off(), () => {});
    };
  }, []);

  // Reveal the native window only after the themed form has rendered.
  useEffect(() => {
    if (!payload || !settings || announced.current) return;
    announced.current = true;
    invoke("metadata_ready", { session: payload.session }).catch((reason) => setError(metadataError(reason, "Couldn’t show the metadata editor.")));
  }, [payload, settings]);

  const cancel = () => {
    if (payload) invoke("metadata_cancel", { session: payload.session }).catch((reason) => setError(metadataError(reason, "Couldn’t cancel metadata editing.")));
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

  // Display-only mirror of the native rule: Rust decides what is actually sent.
  const changedAny = useMemo(
    () =>
      payload?.fields.some((field) => {
        const text = (values[field.key] ?? "").trim();
        return text !== field.value && !(payload.many && text === "");
      }) ?? false,
    [payload, values],
  );

  const fieldErrors: Record<string, string> = {};
  if (payload) {
    for (const field of payload.fields) {
      const text = (values[field.key] ?? "").trim();
      if (text.length > payload.max_chars && [...text].length > payload.max_chars) {
        fieldErrors[field.key] = `Use at most ${payload.max_chars} characters.`;
      }
    }
  }
  const invalid = Object.keys(fieldErrors).length > 0;

  const submit = async (event?: FormEvent) => {
    event?.preventDefault();
    if (!payload || !changedAny || invalid || busy) return;
    setBusy(true);
    setError(null);
    try {
      await invoke("metadata_submit", {
        session: payload.session,
        fields: payload.fields.map((field) => ({ key: field.key, value: values[field.key] ?? "" })),
      });
    } catch (reason) {
      setError(metadataError(reason, "Couldn’t save the metadata. Try again."));
      setBusy(false);
    }
  };

  return (
    <WindowFrame>
      {settings && <Appearance settings={settings} />}
      <TitleBar title={payload?.heading || "Edit Metadata"} icon={<Tags strokeWidth={1.5} />} maximizable={false} minimizable={false} />
      {!payload || !settings ? (
        <PageScroll className="tool-body">
          {error ? <p className="ctl-error" role="alert">{error}</p> : <p className="tool-note" role="status">Loading metadata…</p>}
        </PageScroll>
      ) : (
        <form className="tool-form" onSubmit={submit}>
          <PageScroll className="tool-body metadata-body">
            <p className="tool-note">{payload.description}</p>
            <SettingsGroup title="Metadata">
              {payload.fields.map((field, index) => {
                const id = `metadata-${field.key}`;
                return <SettingsRow key={field.key} label={field.label} htmlFor={id}
                  hint={field.hint && <span id={`${id}-hint`}>{field.hint}</span>} control={
                    <TextField id={id} value={values[field.key] ?? ""} maxLength={payload.max_chars * 2}
                      aria-describedby={field.hint ? `${id}-hint` : undefined} error={fieldErrors[field.key]}
                      autoFocus={index === 0} autoComplete="off" spellCheck={false} disabled={busy}
                      onChange={(event) => {
                        const value = event.target.value;
                        setValues((current) => ({ ...current, [field.key]: value }));
                      }} />
                  } />;
              })}
            </SettingsGroup>
          </PageScroll>
          <footer className="tool-footer">
            {error && <p className="ctl-error tool-error" role="alert">{error}</p>}
            <div className="tool-actions">
              <Button onClick={cancel} disabled={busy}>Cancel</Button>
              <Button variant="primary" type="submit" disabled={!changedAny || invalid || busy}>Save</Button>
            </div>
          </footer>
        </form>
      )}
    </WindowFrame>
  );
}

installChromeGuards();
createRoot(document.getElementById("root")!).render(<MetadataApp />);
