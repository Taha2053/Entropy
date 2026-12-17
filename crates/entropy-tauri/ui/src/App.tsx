import { useEffect, useState, type ReactNode } from "react";
import { listen } from "@tauri-apps/api/event";
import { ChartPie, CirclePause, House, Keyboard, ListTodo, Settings as SettingsIcon, SlidersHorizontal, SunMoon } from "lucide-react";
import { HistoryView, JobActions } from "@/components/app/HistoryView";
import { AppearancePage, GeneralPage, JobSettings, PAGE_FIELDS, ProcessingPage, WheelPage } from "@/components/app/PreferencesPages";
import { ShortcutsPage, useShortcutEditor } from "@/components/app/ShortcutsPage";
import { WelcomeView } from "@/components/app/WelcomeView";
import { Button, ConfirmPopover, PageScroll, SettingsRow, TitleBar, Toast, ToastStack, WindowFrame } from "@/components/ui";
import { useEntropy, type Job } from "@/hooks/useEntropy";
import { useLocalShortcuts } from "@/hooks/useLocalShortcuts";
import { useInstantSettings } from "@/hooks/useSettingsDraft";
import { cacheThemeMode, useAppearance } from "@/hooks/useTheme";
import { useToasts, type Notify } from "@/hooks/useToasts";
import { api } from "@/lib/api";
import { friendlyError } from "@/lib/errors";
import { SHORTCUT_SLOTS, shortcutText, withShortcut } from "@/lib/shortcuts";
import type { AppInfo, Settings } from "@/lib/types";

const PAGES = {
  welcome: { label: "Welcome", icon: House },
  general: { label: "General", icon: SettingsIcon },
  appearance: { label: "Appearance", icon: SunMoon },
  wheel: { label: "Wheel", icon: ChartPie },
  shortcuts: { label: "Shortcuts", icon: Keyboard },
  processing: { label: "Processing", icon: SlidersHorizontal },
  jobs: { label: "Jobs", icon: ListTodo },
} as const;
type Page = keyof typeof PAGES;
type SettingsPage = Exclude<Page, "welcome">;
const NAVIGATION = Object.entries(PAGES) as [Page, (typeof PAGES)[Page]][];

export function App() {
  const { toasts, push, dismiss } = useToasts();
  const { boot, jobs, clearJobs } = useEntropy(push);
  const wordmark = <span className="main-wordmark" data-tauri-drag-region><img src="/logo.png" alt="" draggable={false} />Entropy</span>;

  return <WindowFrame className="main-window">
    {boot.state === "ready" ? <Shell wordmark={wordmark} info={boot.info} backend={boot.settings} jobs={jobs} clearJobs={clearJobs} push={push} />
      : <>
        <TitleBar title={wordmark} maximizable={false} />
        <PageScroll className="main-scroll" aria-busy={boot.state === "loading"}>
          {boot.state === "failed" ? <p className="ctl-error" role="alert">{boot.message}</p> : <p className="main-hint" role="status">Starting Entropy…</p>}
        </PageScroll>
      </>}
    {toasts.length > 0 && <ToastStack>{toasts.map(({ id, message, tone }) => (
      <Toast key={id} title={tone === "error" ? "Action failed" : message}
        body={tone === "error" ? message : undefined} variant={tone} onClose={() => dismiss(id)} />
    ))}</ToastStack>}
  </WindowFrame>;
}

function Shell({ wordmark, info, backend, jobs, clearJobs, push }: {
  wordmark: ReactNode; info: AppInfo; backend: Settings; jobs: Job[]; clearJobs: () => void; push: Notify;
}) {
  const [page, setPage] = useState<Page>("welcome");
  const [resetting, setResetting] = useState<SettingsPage | null>(null);
  const [formVersion, setFormVersion] = useState<Partial<Record<SettingsPage, number>>>({});
  const model = useInstantSettings(backend);
  const { settings, saved, errors, showError, save } = model;
  useAppearance(settings);
  useEffect(() => cacheThemeMode(saved.theme), [saved.theme]);
  const shortcutResolution = useLocalShortcuts(saved.shortcuts, () => setPage("general"), push);
  const shortcutEditor = useShortcutEditor(model);

  useEffect(() => {
    let mounted = true;
    let latest = 0;
    const navigate = () => {
      const request = ++latest;
      void api.requestedMainSection().then((section) => {
        if (mounted && request === latest && section !== null) setPage(section === "settings" ? "general" : section);
      }).catch((reason) => {
        if (mounted && request === latest) push(friendlyError(reason, "Entropy could not open the requested page."), "error");
      });
    };
    const subscription = listen("main:navigate", navigate);
    void subscription.then(navigate).catch((reason) => {
      if (mounted) push(friendlyError(reason, "Entropy could not listen for page requests."), "error");
    });
    return () => {
      mounted = false;
      void subscription.then((off) => off(), () => undefined);
    };
  }, [push]);

  async function resetPage(target: SettingsPage) {
    const row = `reset-${target}`;
    setResetting(target);
    showError(row);
    if (target === "shortcuts") shortcutEditor.discard();
    setFormVersion((versions) => ({ ...versions, [target]: (versions[target] ?? 0) + 1 }));
    try {
      const defaults = await api.defaultSettings();
      save(row, (current) => {
        const fields = Object.fromEntries(PAGE_FIELDS[target].map((key) => [key, defaults[key]]));
        if (target === "shortcuts") {
          fields.shortcuts = SHORTCUT_SLOTS.reduce((map, { slot }) => withShortcut(map, slot, shortcutText(defaults.shortcuts, slot)), current.shortcuts);
        }
        return fields;
      }, { onDone: (ok) => {
        if (ok) {
          for (const key of PAGE_FIELDS[target]) showError(key);
          if (target === "shortcuts") for (const { slot } of SHORTCUT_SLOTS) showError(`shortcut-${slot}`);
          if (target === "wheel") for (const key of Object.keys(errors)) {
            if (key.startsWith("action-visibility:")) showError(key);
          }
        }
        setResetting(null);
      } });
    } catch (reason) {
      showError(row, friendlyError(reason, "Entropy could not load default settings."));
      setResetting(null);
    }
  }

  const { label, icon: PageIcon } = PAGES[page];
  const reset = page === "welcome" ? undefined : <ConfirmPopover key={page} trigger={<Button size="sm">Reset</Button>}
    title={`Reset ${label} to defaults?`} body="Only settings on this page will change." confirmLabel="Reset"
    disabled={resetting !== null} onConfirm={() => void resetPage(page)} />;
  let content;
  switch (page) {
    case "welcome":
      content = <WelcomeView settings={settings} error={errors.onboarding_completed} onStart={() => {
        if (saved.onboarding_completed) setPage("general");
        else if (!settings.onboarding_completed) save("onboarding_completed", { onboarding_completed: true }, {
          onDone: (ok) => { if (ok) setPage((active) => active === "welcome" ? "general" : active); },
        });
      }} />;
      break;
    case "general": content = <GeneralPage model={model} info={info} />; break;
    case "appearance": content = <AppearancePage model={model} />; break;
    case "wheel": content = <WheelPage model={model} />; break;
    case "shortcuts": content = <ShortcutsPage model={model} editor={shortcutEditor} savedIssues={shortcutResolution} />; break;
    case "processing": content = <ProcessingPage model={model} />; break;
    case "jobs":
      content = <div className="main-form">
        <JobSettings model={model} reset={reset} />
        <HistoryView info={info} jobs={jobs} historyEnabled={settings.history_enabled} notify={push} />
      </div>;
      break;
  }

  return <>
    <TitleBar left={wordmark} maximizable={false} title={label} icon={<PageIcon strokeWidth={1.5} />}
      actions={page === "jobs" ? <JobActions info={info} jobs={jobs} onCleared={clearJobs} notify={push} /> : reset} />
    <div className="main-body">
      <nav className="main-sidebar" aria-label="Settings pages">
        {NAVIGATION.map(([id, { icon: Icon, label: name }]) => <button key={id} type="button"
          className="main-nav-item" aria-current={page === id ? "page" : undefined} onClick={() => setPage(id)}>
          <Icon strokeWidth={1.5} aria-hidden="true" /><span className="ctl-ellipsis">{name}</span>
        </button>)}
      </nav>
      <PageScroll key={page} className="main-scroll">
        <main aria-label={label} key={page === "welcome" ? page : formVersion[page] ?? 0}>
          {settings.triggers_paused && <SettingsRow className="main-pause-banner"
            label={<span className="main-icon-label" role="status"><CirclePause aria-hidden="true" />Wheel triggers are paused</span>}
            error={page === "general" ? undefined : errors.triggers_paused}>
            <Button variant="primary" onClick={() => model.set("triggers_paused", false)}>Resume</Button>
          </SettingsRow>}
          {errors[`reset-${page}`] && <p className="ctl-error main-reset-error" role="alert">{errors[`reset-${page}`]}</p>}
          {content}
        </main>
      </PageScroll>
    </div>
  </>;
}
