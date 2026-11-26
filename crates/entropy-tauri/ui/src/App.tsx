import { useEffect, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { Seg, type SegTab } from "@/components/glass/Seg";
import { HistoryView } from "@/components/app/HistoryView";
import { SettingsView } from "@/components/app/SettingsView";
import { Toasts } from "@/components/app/Toasts";
import { WelcomeView } from "@/components/app/WelcomeView";
import { useEntropy, type Job } from "@/hooks/useEntropy";
import { cacheThemeMode, useAppearance } from "@/hooks/useTheme";
import { useLocalShortcuts } from "@/hooks/useLocalShortcuts";
import { useToasts } from "@/hooks/useToasts";
import { api, errorMessage } from "@/lib/api";
import type { AppInfo, Settings } from "@/lib/types";

type TabId = "welcome" | "history" | "settings";

const TABS: readonly SegTab<TabId>[] = [
  { id: "welcome", label: "Welcome", icon: "eye" },
  { id: "history", label: "History", icon: "layers" },
  { id: "settings", label: "Settings", icon: "wrench" },
];

export function App() {
  const { toasts, push } = useToasts();
  const { boot, jobs, clearJobs } = useEntropy(push);

  if (boot.state === "loading") return <div className="app" aria-busy="true" />;
  if (boot.state === "failed") {
    return (
      <div className="app">
        <main className="view fatal">
          <h1 className="wordmark">Entropy</h1>
          <p className="muted">The Entropy backend did not respond: {boot.message}</p>
        </main>
      </div>
    );
  }
  return <Shell info={boot.info} backend={boot.settings} jobs={jobs} clearJobs={clearJobs} toasts={toasts} push={push} />;
}

function Shell({
  info,
  backend,
  jobs,
  clearJobs,
  toasts,
  push,
}: {
  info: AppInfo;
  backend: Settings;
  jobs: Job[];
  clearJobs: () => void;
  toasts: ReturnType<typeof useToasts>["toasts"];
  push: ReturnType<typeof useToasts>["push"];
}) {
  const [tab, setTab] = useState<TabId>("welcome");
  // The unsaved Settings draft, previewed live; the saved settings otherwise.
  const [preview, setPreview] = useState<Settings | null>(null);
  useAppearance(preview ?? backend);
  useEffect(() => cacheThemeMode(backend.theme), [backend.theme]);
  useLocalShortcuts(backend.shortcuts, () => setTab("settings"), push);

  useEffect(() => {
    let mounted = true;
    let latest = 0;
    const navigate = () => {
      const request = ++latest;
      void api.requestedMainSection().then((section) => {
        if (mounted && request === latest && section !== null) setTab(section);
      }).catch((reason) => {
        if (mounted && request === latest) push(errorMessage(reason), "error");
      });
    };
    const subscription = listen("main:navigate", navigate);
    void subscription.then(navigate).catch((reason) => {
      if (mounted) push(errorMessage(reason), "error");
    });
    return () => {
      mounted = false;
      void subscription.then((off) => off(), () => undefined);
    };
  }, [push]);

  const dismissWelcome = () =>
    api.saveSettings({ ...backend, onboarding_completed: true }).catch((e) => push(errorMessage(e), "error"));

  const panel = `panel-${tab}`;

  return (
    <div className="app">
      <header className="app-header">
        <img className="wordmark-logo" src="/logo.png" alt="" width="28" height="28" />
        <h1 className="wordmark">Entropy</h1>
        <span className="mono muted">{info.version}</span>
      </header>

      <nav className="app-tabs" aria-label="Sections">
        <Seg tabs={TABS} value={tab} onChange={setTab} label="Sections" small controls={panel} />
      </nav>

      <main className="content">
        {tab === "welcome" && (
          <WelcomeView
            id={panel}
            info={info}
            settings={backend}
            onDismiss={dismissWelcome}
          />
        )}
        {tab === "history" && (
          <HistoryView id={panel} info={info} settings={backend} jobs={jobs} onCleared={clearJobs} notify={push} />
        )}
        {tab === "settings" && (
          <SettingsView id={panel} info={info} backend={backend} onPreview={setPreview} notify={push} />
        )}
      </main>
      <Toasts toasts={toasts} />
    </div>
  );
}
