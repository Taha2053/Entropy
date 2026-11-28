import {
  memo,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
  type CSSProperties,
  type DragEvent,
  type FormEvent,
  type KeyboardEvent as ReactKeyboardEvent,
  type MouseEvent as ReactMouseEvent,
} from "react";
import { createRoot } from "react-dom/client";
import { installChromeGuards } from "@/lib/platform";
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { CircleAlert, Copy, FileOutput, FilePlus, FileText, Info, ListPlus, Redo2, RotateCcw, RotateCw, Split, Trash2, Undo2 } from "lucide-react";
import { Button, IconButton, ProgressBar, Switch, TextField, TitleBar, WindowFrame } from "@/components/ui";
import { useAppearance } from "./hooks/useTheme";
import { api, errorMessage } from "./lib/api";
import type { Settings } from "./lib/types";
import { FAILED, observeVisible, thumbKey, thumbnails } from "./pdf-organizer-thumbs";
import type { EditAction, PageView, Payload, SelectAction, View, WriteKind } from "./pdf-organizer-types";
import "./styles/app.css";
import "./styles/pdf-organizer.css";

const pdfErrors: Record<string, string> = {
  "Wait for the current operation to finish.": "Wait for the current operation to finish.",
  "Wait for the export to finish before closing.": "Wait for the export to finish before closing.",
  "This PDF organizer is no longer active": "This PDF organizer has closed.",
  "No PDF organizer is active": "No PDF is open in the organizer.",
  "The password is too long": "Enter a shorter password.",
  "No password is being requested": "This file no longer needs a password.",
  "Select the page to insert after.": "Select the page to insert after.",
  "Select the pages to extract first.": "Select the pages to extract first.",
  "There are no pages to export.": "There are no pages to export.",
  "Choose a local output file.": "Choose a local output file.",
  "Choose an existing folder for the output file.": "Choose an existing folder for the output file.",
  "Choose a local output folder.": "Choose a local output folder.",
};

function pdfError(reason: unknown, fallback = "The PDF organizer could not complete this action.") {
  console.error("PDF organizer:", reason);
  const message = errorMessage(reason);
  if (Object.hasOwn(pdfErrors, message)) return pdfErrors[message];
  if (/^output file already exists:/.test(message)) return "A file with that name already exists. Choose a different name.";
  if (/^(page not found:|index \d+ out of bounds)/.test(message)) return "That page is no longer available.";
  if (/permission denied|access is denied/i.test(message)) return "You don’t have permission to access that file or folder.";
  if (/^export validation failed:/.test(message)) return "The exported PDF could not be verified.";
  return fallback;
}

function importFailure(message: string) {
  console.error("PDF import:", message);
  if (message === "A chosen file is not a local file") return "Choose a PDF stored on this device.";
  // Rust sends `name: reason`. Match known reason prefixes rather than splitting on a colon in the filename.
  const match = /^(.*?): (password entry was skipped|too many files are waiting|malformed PDF:|PDF input exceeds|path is missing|I\/O error:|lopdf error:)/s.exec(message);
  if (!match) return "A PDF could not be imported.";
  const [, name, reason] = match;
  if (reason === "password entry was skipped") return `${name} was skipped because no password was entered.`;
  if (reason === "too many files are waiting") return `${name} was not added because the import queue is full.`;
  if (reason === "PDF input exceeds") return `${name} is too large to open in the organizer.`;
  if (reason === "path is missing") return `${name} is no longer accessible or isn’t a supported local file.`;
  if (reason === "malformed PDF:" || reason === "lopdf error:") return `${name} could not be read as a PDF.`;
  return `${name} could not be opened.`;
}

function pdfNotice(message: string) {
  const saved = /^Validated PDF saved as (.+)$/s.exec(message);
  if (saved) return `Saved ${saved[1]}.`;
  const split = /^Created and validated (\d+) PDFs$/.exec(message);
  if (split) return `Created ${split[1]} ${split[1] === "1" ? "PDF" : "PDFs"}.`;
  const skipped = /^Skipped (\d+) waiting files?$/.exec(message);
  if (skipped) return `Skipped ${skipped[1]} ${skipped[1] === "1" ? "file" : "files"}.`;
  console.error("Unrecognized PDF organizer notice:", message);
  return "The PDF organizer finished the operation.";
}

function Appearance({ settings }: { settings: Settings }) {
  useAppearance(settings);
  return null;
}

type Modifiers = { shift: boolean; toggle: boolean };

type CardProps = {
  page: PageView;
  index: number;
  source: string;
  selected: boolean;
  focusable: boolean;
  dropping: boolean;
  disabled: boolean;
  onActivate: (id: number, modifiers: Modifiers) => void;
  onKey: (id: number, event: ReactKeyboardEvent<HTMLLIElement>) => void;
  onDragStart: (id: number, event: DragEvent<HTMLLIElement>) => void;
  onDragOver: (id: number, event: DragEvent<HTMLLIElement>) => void;
  onDrop: (id: number, event: DragEvent<HTMLLIElement>) => void;
  onDragEnd: () => void;
  register: (id: number, element: HTMLLIElement | null) => void;
};

const sameCard = (a: CardProps, b: CardProps) =>
  a.page.id === b.page.id &&
  a.page.rotation === b.page.rotation &&
  a.page.source_page === b.page.source_page &&
  a.index === b.index &&
  a.source === b.source &&
  a.selected === b.selected &&
  a.focusable === b.focusable &&
  a.dropping === b.dropping &&
  a.disabled === b.disabled &&
  a.onActivate === b.onActivate &&
  a.onKey === b.onKey &&
  a.onDragStart === b.onDragStart &&
  a.onDragOver === b.onDragOver &&
  a.onDrop === b.onDrop &&
  a.onDragEnd === b.onDragEnd &&
  a.register === b.register;

const Card = memo(function Card(props: CardProps) {
  const { page, index, source, selected, focusable, dropping, disabled } = props;
  const ref = useRef<HTMLLIElement>(null);
  const [visible, setVisible] = useState(false);
  const key = thumbKey(page.id, page.rotation);
  const preview = useSyncExternalStore(
    useCallback((listener: () => void) => thumbnails.subscribe(key, listener), [key]),
    () => thumbnails.snapshot(key),
  );

  useEffect(() => {
    const element = ref.current;
    if (!element) return;
    props.register(page.id, element);
    const stop = observeVisible(element, setVisible);
    return () => {
      stop();
      props.register(page.id, null);
    };
    // `register` is stable; the element only changes with the page id.
  }, [page.id]);

  // Only visible cards load a preview; leaving the viewport drops an unsent request.
  useEffect(() => {
    if (!visible || preview !== "") return;
    thumbnails.want(key, page.id, page.rotation);
    return () => thumbnails.unwant(key);
  }, [visible, preview, key, page.id, page.rotation]);

  const classes = ["po-card", selected && "selected", dropping && "dropping"].filter(Boolean).join(" ");
  return (
    <li
      ref={ref}
      className={classes}
      role="option"
      aria-selected={selected}
      aria-label={`Page ${index + 1}, ${source} page ${page.source_page}, ${page.rotation} degrees`}
      title={`${source} · source page ${page.source_page} · ${page.rotation}°`}
      tabIndex={focusable ? 0 : -1}
      draggable={!disabled}
      onClick={(event: ReactMouseEvent) =>
        props.onActivate(page.id, { shift: event.shiftKey, toggle: event.ctrlKey || event.metaKey })
      }
      onKeyDown={(event) => props.onKey(page.id, event)}
      onDragStart={(event) => props.onDragStart(page.id, event)}
      onDragOver={(event) => props.onDragOver(page.id, event)}
      onDrop={(event) => props.onDrop(page.id, event)}
      onDragEnd={props.onDragEnd}
    >
      <div className="po-thumb">
        {preview !== "" && preview !== FAILED ? (
          <img src={preview} alt="" draggable={false} decoding="async" loading="lazy" />
        ) : (
          <span className="po-thumb-note">
            {preview === FAILED ? "Preview unavailable" : ""}
          </span>
        )}
      </div>
      <span className="po-page-number" aria-hidden="true">{index + 1}</span>
      <span className="po-caption">{source} · source {page.source_page} · {page.rotation}°</span>
    </li>
  );
}, sameCard);

function PasswordPrompt({
  file,
  retry,
  error,
  onSubmit,
  onSkip,
}: {
  file: string;
  retry: boolean;
  error: string | null;
  onSubmit: (password: string) => void;
  onSkip: () => void;
}) {
  const [password, setPassword] = useState("");
  const [shown, setShown] = useState(false);
  const dialog = useRef<HTMLFormElement>(null);

  const submit = (event: FormEvent) => {
    event.preventDefault();
    const entered = password;
    // The password is never kept: clear the field before it leaves the form.
    setPassword("");
    onSubmit(entered);
  };

  // Keep Tab inside the dialog and let Escape skip the file.
  const onKeyDown = (event: ReactKeyboardEvent) => {
    if (event.key === "Escape") {
      event.preventDefault();
      onSkip();
      return;
    }
    if (event.key !== "Tab" || !dialog.current) return;
    const items = Array.from(dialog.current.querySelectorAll<HTMLElement>("input, button:not(:disabled)"));
    const first = items[0];
    const last = items[items.length - 1];
    if (event.shiftKey && document.activeElement === first) {
      event.preventDefault();
      last.focus();
    } else if (!event.shiftKey && document.activeElement === last) {
      event.preventDefault();
      first.focus();
    }
  };

  return (
    <div className="po-scrim">
      <form
        ref={dialog}
        className="po-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="po-password-title"
        onSubmit={submit}
        onKeyDown={onKeyDown}
      >
        <div className="po-dialog-body">
          <h2 id="po-password-title">PDF password required</h2>
          <p className="po-dialog-file">Enter the password for {file}.</p>
          <TextField
            type={shown ? "text" : "password"}
            value={password}
            autoFocus
            autoComplete="off"
            spellCheck={false}
            aria-label={`Password for ${file}`}
            error={error ?? (retry ? "That password did not open the file. Try again." : undefined)}
            onChange={(event) => setPassword(event.target.value)}
          />
          <label className="po-peek">
            <Switch checked={shown} onChange={setShown} />
            Show password
          </label>
        </div>
        <div className="po-dialog-actions">
          <Button onClick={onSkip}>Skip</Button>
          <Button variant="primary" type="submit">Open</Button>
        </div>
      </form>
    </div>
  );
}

function OrganizerApp() {
  const [settings, setSettings] = useState<Settings | null>(null);
  const [payload, setPayload] = useState<Payload | null>(null);
  const [view, setView] = useState<View | null>(null);
  const [fatal, setFatal] = useState<string | null>(null);
  const [commandError, setCommandError] = useState<string | null>(null);
  const [focusId, setFocusId] = useState<number | null>(null);
  const [dragId, setDragId] = useState<number | null>(null);
  const [dropId, setDropId] = useState<number | null>(null);
  const announced = useRef(false);
  const session = useRef("");
  const chain = useRef<Promise<unknown>>(Promise.resolve());
  const cards = useRef(new Map<number, HTMLLIElement>());

  const applyView = useCallback((next: View) => {
    setView((current) => (current === null || next.revision > current.revision ? next : current));
  }, []);

  useEffect(() => {
    let mounted = true;
    // Listeners first: the native side publishes imports only after it is told we are ready.
    const listeners: Promise<UnlistenFn>[] = [
      listen<Settings>("settings:changed", (event) => setSettings(event.payload)),
      listen<View>("pdf-organizer:view", (event) => applyView(event.payload)),
    ];
    void Promise.all(listeners)
      .then(() => Promise.all([api.getSettings(), invoke<Payload>("pdf_organizer_payload")] as const))
      .then(([saved, loaded]) => {
        if (!mounted) return;
        session.current = loaded.session;
        thumbnails.configure(loaded.session);
        setSettings((current) => current ?? saved);
        applyView(loaded.view);
        setPayload(loaded);
      })
      .catch((reason) => mounted && setFatal(pdfError(reason, "The PDF organizer could not load.")));
    return () => {
      mounted = false;
      for (const listener of listeners) void listener.then((off) => off(), () => {});
    };
  }, [applyView]);

  // Reveal the native window only after the themed organizer has committed.
  useEffect(() => {
    if (!payload || !settings || !view || announced.current) return;
    announced.current = true;
    invoke("pdf_organizer_ready", { session: payload.session }).catch((reason) => setFatal(pdfError(reason, "The PDF organizer could not open.")));
  }, [payload, settings, view]);

  /** Commands run strictly in order, so whole-document work sees every earlier edit. */
  const run = useCallback((command: string, args: Record<string, unknown> = {}) => {
    const task = chain.current.then(async () => {
      try {
        applyView(await invoke<View>(command, { session: session.current, ...args }));
        setCommandError(null);
      } catch (reason) {
        setCommandError(pdfError(reason));
      }
    });
    chain.current = task;
    return task;
  }, [applyView]);

  const busy = view !== null && (view.busy !== null || view.prompt !== null);
  const pages = view?.pages ?? [];
  // Callbacks read the live values here so their identity (and the memoised cards) stays stable.
  const live = useRef({ pages, busy });
  live.current = { pages, busy };
  const dragRef = useRef<number | null>(null);
  const selectedIds = useMemo(() => new Set(view?.selected ?? []), [view?.selected]);

  useEffect(() => {
    thumbnails.setPaused(busy);
  }, [busy]);

  // Keep a focus target while pages come and go.
  useEffect(() => {
    if (pages.length === 0) {
      setFocusId(null);
    } else if (focusId === null || !pages.some((page) => page.id === focusId)) {
      setFocusId(view?.selected[0] ?? pages[0].id);
    }
  }, [pages, focusId, view?.selected]);

  const select = useCallback((action: SelectAction) => run("pdf_organizer_select", { action }), [run]);
  const edit = useCallback((action: EditAction) => run("pdf_organizer_edit", { action }), [run]);
  const write = useCallback((kind: WriteKind) => run("pdf_organizer_export", { kind }), [run]);

  const register = useCallback((id: number, element: HTMLLIElement | null) => {
    if (element) cards.current.set(id, element);
    else cards.current.delete(id);
  }, []);

  const focusCard = useCallback((id: number) => {
    setFocusId(id);
    cards.current.get(id)?.focus();
  }, []);

  const activate = useCallback(
    (id: number, modifiers: Modifiers) => {
      if (live.current.busy) return;
      setFocusId(id);
      void select({ mode: modifiers.shift ? "range" : modifiers.toggle ? "toggle" : "replace", page: id });
    },
    [select],
  );

  /** Move focus (and selection) between cards; Up/Down follow the rendered rows. */
  const onCardKey = useCallback(
    (id: number, event: ReactKeyboardEvent<HTMLLIElement>) => {
      const { pages, busy } = live.current;
      if (busy) return;
      const index = pages.findIndex((page) => page.id === id);
      if (index < 0) return;
      if (event.key === " " || event.key === "Enter") {
        event.preventDefault();
        void select({ mode: event.ctrlKey || event.metaKey ? "toggle" : "replace", page: id });
        return;
      }
      let target: number | undefined;
      if (event.key === "ArrowLeft") target = pages[index - 1]?.id;
      else if (event.key === "ArrowRight") target = pages[index + 1]?.id;
      else if (event.key === "Home") target = pages[0]?.id;
      else if (event.key === "End") target = pages[pages.length - 1]?.id;
      else if (event.key === "ArrowUp" || event.key === "ArrowDown") {
        const here = cards.current.get(id)?.getBoundingClientRect();
        if (!here) return;
        const down = event.key === "ArrowDown";
        let best: { id: number; row: number; gap: number } | undefined;
        for (const page of pages) {
          const box = cards.current.get(page.id)?.getBoundingClientRect();
          if (!box) continue;
          const row = down ? box.top - here.top : here.top - box.top;
          if (row <= 1) continue;
          const gap = Math.abs(box.left + box.width / 2 - (here.left + here.width / 2));
          if (!best || row < best.row - 1 || (Math.abs(row - best.row) <= 1 && gap < best.gap)) {
            best = { id: page.id, row, gap };
          }
        }
        target = best?.id;
      } else return;
      event.preventDefault();
      if (target === undefined) return;
      focusCard(target);
      void select({ mode: event.shiftKey ? "range" : "replace", page: target });
    },
    [select, focusCard],
  );

  const onDragStart = useCallback(
    (id: number, event: DragEvent<HTMLLIElement>) => {
      if (live.current.busy) {
        event.preventDefault();
        return;
      }
      event.dataTransfer.effectAllowed = "move";
      // Some engines refuse to start a drag without payload; the id is the only data.
      event.dataTransfer.setData("text/plain", String(id));
      dragRef.current = id;
      setDragId(id);
    },
    [],
  );
  const onDragOver = useCallback(
    (id: number, event: DragEvent<HTMLLIElement>) => {
      if (dragRef.current === null || live.current.busy) return;
      event.preventDefault();
      event.dataTransfer.dropEffect = "move";
      setDropId((current) => (current === id ? current : id));
    },
    [],
  );
  const onDrop = useCallback(
    (target: number, event: DragEvent<HTMLLIElement>) => {
      const page = dragRef.current;
      if (page === null) return;
      event.preventDefault();
      dragRef.current = null;
      setDragId(null);
      setDropId(null);
      if (page !== target && !live.current.busy) void run("pdf_organizer_move", { page, target });
    },
    [run],
  );
  const onDragEnd = useCallback(() => {
    dragRef.current = null;
    setDragId(null);
    setDropId(null);
  }, []);

  // Reject external drops (including URLs); only native-owned page drags apply.
  useEffect(() => {
    const over = (event: globalThis.DragEvent) => {
      if (dragRef.current === null) {
        event.preventDefault();
        if (event.dataTransfer) event.dataTransfer.dropEffect = "none";
      }
    };
    const drop = (event: globalThis.DragEvent) => {
      event.preventDefault();
    };
    window.addEventListener("dragover", over);
    window.addEventListener("drop", drop);
    return () => {
      window.removeEventListener("dragover", over);
      window.removeEventListener("drop", drop);
    };
  }, []);

  // Retained document shortcuts; Escape clears the current selection.
  useEffect(() => {
    const onKey = (event: globalThis.KeyboardEvent) => {
      if (!view || busy || event.defaultPrevented) return;
      const target = event.target as HTMLElement | null;
      if (target && (target.tagName === "INPUT" || target.tagName === "TEXTAREA")) return;
      const command = event.ctrlKey || event.metaKey;
      const key = event.key.toLowerCase();
      if (event.key === "Delete" || event.key === "Backspace") {
        event.preventDefault();
        void edit("delete");
      } else if (command && key === "a") {
        event.preventDefault();
        void select({ mode: "all" });
      } else if (command && key === "z") {
        event.preventDefault();
        void edit(event.shiftKey ? "redo" : "undo");
      } else if (event.key === "Escape" && view.selected.length > 0) {
        event.preventDefault();
        void select({ mode: "clear" });
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [view, busy, edit, select]);

  const viewError = useMemo(() => view?.error ? pdfError(view.error, "The PDF organizer could not finish this operation.") : null, [view?.error]);
  const failures = useMemo(() => view?.failures.map(importFailure) ?? [], [view?.failures]);
  const notice = useMemo(() => view?.notice ? pdfNotice(view.notice) : null, [view?.notice]);
  const close = () => {
    void getCurrentWindow().close().catch((reason) => setCommandError(pdfError(reason, "The PDF organizer could not close.")));
  };
  const selectedCount = view?.selected.length ?? 0;
  const hasSelection = selectedCount > 0;
  const progress = view?.busy?.kind === "importing" ? view.busy : null;
  const importTotal = progress ? progress.done + progress.pending + 1 : 0;
  const error = fatal ?? (view?.prompt ? null : commandError) ?? viewError;
  const pageStyle = payload ? {
    "--po-page-ratio": `${payload.thumbnail.width} / ${payload.thumbnail.height}`,
  } as CSSProperties : undefined;

  return (
    <WindowFrame className="po-frame">
      {settings && <Appearance settings={settings} />}
      <div className="po" style={pageStyle} inert={Boolean(view?.prompt)}>
        <TitleBar title={<h1>Organize PDF</h1>} icon={<FileText strokeWidth={1.5} />} maximizable={false} />
        {view && payload && settings && (
          <div className="po-bar" role="group" aria-label="PDF organizer actions">
            <Button icon={<FilePlus strokeWidth={1.5} />} disabled={busy} onClick={() => void run("pdf_organizer_add", { afterSelection: false })}>
              Add PDFs
            </Button>
            <IconButton label="Insert PDFs after the last selected page" variant="secondary" icon={<ListPlus strokeWidth={1.5} />} disabled={busy || !hasSelection}
              onClick={() => void run("pdf_organizer_add", { afterSelection: true })} />
            <IconButton label="Undo" variant="secondary" icon={<Undo2 strokeWidth={1.5} />} disabled={busy || !view.can_undo} onClick={() => void edit("undo")} />
            <IconButton label="Redo" variant="secondary" icon={<Redo2 strokeWidth={1.5} />} disabled={busy || !view.can_redo} onClick={() => void edit("redo")} />
            <IconButton label="Rotate left" variant="secondary" icon={<RotateCcw strokeWidth={1.5} />} disabled={busy || !hasSelection} onClick={() => void edit("rotate_left")} />
            <IconButton label="Rotate right" variant="secondary" icon={<RotateCw strokeWidth={1.5} />} disabled={busy || !hasSelection} onClick={() => void edit("rotate_right")} />
            <IconButton label="Duplicate" variant="secondary" icon={<Copy strokeWidth={1.5} />} disabled={busy || !hasSelection} onClick={() => void edit("duplicate")} />
            <IconButton label="Delete" variant="secondary" icon={<Trash2 strokeWidth={1.5} />} disabled={busy || !hasSelection} onClick={() => void edit("delete")} />
            <Button icon={<FileOutput strokeWidth={1.5} />} disabled={busy || !hasSelection} onClick={() => void write("selection")}>Extract selection</Button>
            <Button icon={<Split strokeWidth={1.5} />} disabled={busy || pages.length === 0}
              title="A new PDF starts at every selected page except the first" onClick={() => void run("pdf_organizer_split")}>
              Split at selection
            </Button>
          </div>
        )}
        <main className="po-scroll">
          {error && <p className="po-banner po-error" role="alert"><CircleAlert strokeWidth={1.5} aria-hidden="true" />{error}</p>}
          {failures.length > 0 && (
            <div className="po-banner po-error" role="alert" aria-label="Files that could not be imported">
              <CircleAlert strokeWidth={1.5} aria-hidden="true" />
              <ul className="po-failures">
                {failures.map((failure, index) => <li key={index}>{failure}</li>)}
              </ul>
            </div>
          )}
          {notice && <p className="po-banner" role="status"><Info strokeWidth={1.5} aria-hidden="true" />{notice}</p>}
          {view?.busy && (
            <div className="po-banner po-busy" role="status">
              <span>
                {view.busy.label}
                {progress && importTotal > 1 ? ` (${progress.done + 1} of ${importTotal})` : ""}
              </span>
              {progress && importTotal > 1 && <ProgressBar className="po-progress" value={progress.done / importTotal} label="PDF import progress" />}
              {progress && progress.pending > 0 && (
                <Button onClick={() => void run("pdf_organizer_skip_imports")}>Skip remaining</Button>
              )}
            </div>
          )}
          {view ? (
            <div className="po-page-panel">
              {pages.length === 0 ? (
                <p className="po-empty">{busy ? "No pages yet." : "No pages. Add PDF files to start organizing."}</p>
              ) : (
                <ul className="po-grid" role="listbox" aria-multiselectable="true" aria-label="Pages" aria-busy={busy}>
                  {pages.map((page, index) => (
                    <Card
                      key={page.id}
                      page={page}
                      index={index}
                      source={view.sources[page.source] ?? "PDF"}
                      selected={selectedIds.has(page.id)}
                      focusable={page.id === focusId}
                      dropping={dropId === page.id && dragId !== page.id}
                      disabled={busy}
                      onActivate={activate}
                      onKey={onCardKey}
                      onDragStart={onDragStart}
                      onDragOver={onDragOver}
                      onDrop={onDrop}
                      onDragEnd={onDragEnd}
                      register={register}
                    />
                  ))}
                </ul>
              )}
            </div>
          ) : !fatal && <p className="po-empty" role="status">Loading PDFs…</p>}
        </main>
        <footer className="po-foot">
          {view && <p className="po-status" role="status">{pages.length} page{pages.length === 1 ? "" : "s"} · {selectedCount} selected</p>}
          <Button size="lg" onClick={close}>Cancel</Button>
          <Button variant="primary" size="lg" disabled={busy || pages.length === 0} onClick={() => void write("document")}>
            Export PDF
          </Button>
        </footer>
      </div>
      {view?.prompt && (
        <PasswordPrompt
          key={`${view.prompt.file}:${view.prompt.retry}`}
          file={view.prompt.file}
          retry={view.prompt.retry}
          error={commandError}
          onSubmit={(password) => void run("pdf_organizer_password", { password })}
          onSkip={() => void run("pdf_organizer_password", { password: null })}
        />
      )}
    </WindowFrame>
  );
}

installChromeGuards();
createRoot(document.getElementById("root")!).render(<OrganizerApp />);
