import { useEffect, useMemo, useRef, useState, type FormEvent } from "react";
import { createRoot } from "react-dom/client";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { GlowButton, PlainButton } from "./components/controls/Controls";
import { Input } from "./components/ui/input";
import { useAppearance } from "./hooks/useTheme";
import { api, errorMessage } from "./lib/api";
import type { Settings } from "./lib/types";
import "./styles/app.css";
import "./metadata.css";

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
      .catch((reason) => mounted && setError(errorMessage(reason)));
    return () => {
      mounted = false;
      void changed.then((off) => off());
    };
  }, []);

  // Reveal the native window only after the themed form has rendered.
  useEffect(() => {
    if (!payload || !settings || announced.current) return;
    announced.current = true;
    invoke("metadata_ready", { session: payload.session }).catch((reason) => setError(errorMessage(reason)));
  }, [payload, settings]);

  const cancel = () => {
    if (payload) invoke("metadata_cancel", { session: payload.session }).catch((reason) => setError(errorMessage(reason)));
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

  // Display-only mirror of the native rule: Rust decides what is actually sent.
  const changedAny = useMemo(
    () =>
      payload?.fields.some((field) => {
        const text = (values[field.key] ?? "").trim();
        return text !== field.value && !(payload.many && text === "");
      }) ?? false,
    [payload, values],
  );

  const submit = async (event?: FormEvent) => {
    event?.preventDefault();
    if (!payload || !changedAny || busy) return;
    setBusy(true);
    setError(null);
    try {
      await invoke("metadata_submit", {
        session: payload.session,
        fields: payload.fields.map((field) => ({ key: field.key, value: values[field.key] ?? "" })),
      });
    } catch (reason) {
      setError(errorMessage(reason));
      setBusy(false);
    }
  };

  return (
    <>
      {settings && <Appearance settings={settings} />}
      {!payload || !settings ? (
        error && (
          <div className="metadata-form">
            <p className="metadata-error" role="alert">
              {error}
            </p>
          </div>
        )
      ) : (
        <form className="metadata-form" onSubmit={submit}>
          <header className="metadata-head">
            <h1>{payload.heading}</h1>
            <p>{payload.description}</p>
          </header>
          <div className="metadata-fields">
            {payload.fields.map((field, index) => (
              <div className="field" key={field.key}>
                <label htmlFor={`metadata-${field.key}`}>{field.label}</label>
                <Input
                  id={`metadata-${field.key}`}
                  value={values[field.key] ?? ""}
                  maxLength={payload.max_chars * 2}
                  autoFocus={index === 0}
                  autoComplete="off"
                  spellCheck={false}
                  disabled={busy}
                  onChange={(event) => setValues((current) => ({ ...current, [field.key]: event.target.value }))}
                />
                {field.hint && <small>{field.hint}</small>}
              </div>
            ))}
          </div>
          {error && (
            <p className="metadata-error" role="alert">
              {error}
            </p>
          )}
          <div className="metadata-actions">
            <PlainButton onClick={cancel} disabled={busy}>
              Cancel
            </PlainButton>
            <GlowButton type="submit" disabled={!changedAny || busy}>
              Save
            </GlowButton>
          </div>
        </form>
      )}
    </>
  );
}

createRoot(document.getElementById("root")!).render(<MetadataApp />);
