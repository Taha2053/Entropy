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
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { GlowButton, PlainButton } from "./components/controls/Controls";
import { Input } from "./components/ui/input";
import { useAppearance } from "./hooks/useTheme";
import { api, errorMessage } from "./lib/api";
import type { Settings } from "./lib/types";
import { FAILED, observeVisible, thumbKey, thumbnails } from "./pdf-organizer-thumbs";
import type { EditAction, PageView, Payload, SelectAction, View, WriteKind } from "./pdf-organizer-types";
import addIcon from "../../../../data/icons/ui/add-symbolic.svg";
import redoIcon from "../../../../data/icons/ui/redo-symbolic.svg";
import rotateLeftIcon from "../../../../data/icons/ui/rotate-left-symbolic.svg";
import trashIcon from "../../../../data/icons/ui/trash-symbolic.svg";
import undoIcon from "../../../../data/icons/ui/undo-symbolic.svg";
import duplicateIcon from "../../../../data/icons/wheel/duplicate-symbolic.svg";
import rotateRightIcon from "../../../../data/icons/wheel/rotate-symbolic.svg";
import "./styles/app.css";
import "./pdf-organizer.css";

/** Bundled symbolic icon, tinted by the surrounding text colour. */
function Icon({ src }: { src: string }) {
  return <span className="po-icon" style={{ "--icon": `url("${src}")` } as CSSProperties} aria-hidden="true" />;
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
      aria-label={`Page ${index + 1}, ${source} page ${page.source_page}`}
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
          <img src={preview} alt="" draggable={false} decoding="async" />
        ) : (
          <span className="po-thumb-note" title={preview === FAILED ? thumbnails.failure(key) : undefined}>
            {preview === FAILED ? "Preview unavailable" : ""}
          </span>
        )}
      </div>
      <div className="po-card-title">Page {index + 1}</div>
      <div className="po-card-detail" title={source}>
        {source} · source {page.source_page} · {page.rotation}°
      </div>
    </li>
  );
}, sameCard);

function PasswordPrompt({
  file,
  retry,
  onSubmit,
  onSkip,
}: {
  file: string;
  retry: boolean;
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
        <h2 id="po-password-title">PDF password required</h2>
        <p className="po-dialog-file">Enter the password for {file}</p>
        {retry && (
          <p className="po-error" role="alert">
            That password did not open the file. Try again.
          </p>
        )}
        <Input
          type={shown ? "text" : "password"}
          value={password}
          autoFocus
          autoComplete="off"
          spellCheck={false}
          aria-label={`Password for ${file}`}
          onChange={(event) => setPassword(event.target.value)}
        />
        <label className="po-peek">
          <input type="checkbox" checked={shown} onChange={(event) => setShown(event.target.checked)} />
          Show password
        </label>
        <div className="po-dialog-actions">
          <PlainButton onClick={onSkip}>Skip</PlainButton>
          <GlowButton type="submit">Open</GlowButton>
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
      .catch((reason) => mounted && setFatal(errorMessage(reason)));
    return () => {
      mounted = false;
      for (const listener of listeners) void listener.then((off) => off());
    };
  }, [applyView]);

  // Reveal the native window only after the themed organizer has committed.
  useEffect(() => {
    if (!payload || !settings || !view || announced.current) return;
    announced.current = true;
    invoke("pdf_organizer_ready", { session: payload.session }).catch((reason) => setFatal(errorMessage(reason)));
  }, [payload, settings, view]);

  /** Commands run strictly in order, so whole-document work sees every earlier edit. */
  const run = useCallback((command: string, args: Record<string, unknown> = {}) => {
    const task = chain.current.then(async () => {
      try {
        applyView(await invoke<View>(command, { session: session.current, ...args }));
        setCommandError(null);
      } catch (reason) {
        setCommandError(errorMessage(reason));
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

  if (!view || !payload || !settings) {
    return (
      <>
        {settings && <Appearance settings={settings} />}
        {fatal && (
          <p className="po-fatal po-error" role="alert">
            {fatal}
          </p>
        )}
      </>
    );
  }

  const selectedCount = view.selected.length;
  const hasSelection = selectedCount > 0;
  const progress = view.busy?.kind === "importing" ? view.busy : null;
  const importTotal = progress ? progress.done + progress.pending + 1 : 0;
  const error = fatal ?? commandError ?? view.error;
  const thumbStyle = {
    "--po-thumb-w": `${payload.thumbnail.width}px`,
    "--po-thumb-h": `${payload.thumbnail.height}px`,
  } as CSSProperties;

  return (
    <div className="po" style={thumbStyle}>
      <Appearance settings={settings} />
      <h1 className="sr-only">Organize PDF</h1>
      <div className="po-bar" role="toolbar" aria-label="Organizer">
        <PlainButton disabled={busy} onClick={() => void run("pdf_organizer_add", { afterSelection: false })}>
          <Icon src={addIcon} /> Add PDFs
        </PlainButton>
        <PlainButton
          disabled={busy || !hasSelection}
          title="Insert PDFs after the last selected page"
          onClick={() => void run("pdf_organizer_add", { afterSelection: true })}
        >
          Insert after selection
        </PlainButton>
        <PlainButton disabled={busy || !view.can_undo} title="Undo" aria-label="Undo" onClick={() => void edit("undo")}>
          <Icon src={undoIcon} />
        </PlainButton>
        <PlainButton disabled={busy || !view.can_redo} title="Redo" aria-label="Redo" onClick={() => void edit("redo")}>
          <Icon src={redoIcon} />
        </PlainButton>
        <span className="spacer" />
        <GlowButton disabled={busy || pages.length === 0} onClick={() => void write("document")}>
          Export PDF
        </GlowButton>
      </div>
      <div className="po-bar po-tools" role="toolbar" aria-label="Selected pages">
        <PlainButton disabled={busy || !hasSelection} title="Duplicate" aria-label="Duplicate" onClick={() => void edit("duplicate")}>
          <Icon src={duplicateIcon} />
        </PlainButton>
        <PlainButton disabled={busy || !hasSelection} title="Rotate left" aria-label="Rotate left" onClick={() => void edit("rotate_left")}>
          <Icon src={rotateLeftIcon} />
        </PlainButton>
        <PlainButton disabled={busy || !hasSelection} title="Rotate right" aria-label="Rotate right" onClick={() => void edit("rotate_right")}>
          <Icon src={rotateRightIcon} />
        </PlainButton>
        <PlainButton disabled={busy || !hasSelection} title="Delete" aria-label="Delete" onClick={() => void edit("delete")}>
          <Icon src={trashIcon} />
        </PlainButton>
        <PlainButton disabled={busy || !hasSelection} onClick={() => void write("selection")}>
          Extract selection
        </PlainButton>
        <PlainButton
          disabled={busy || pages.length === 0}
          title="A new PDF starts at every selected page except the first"
          onClick={() => void run("pdf_organizer_split")}
        >
          Split at selection
        </PlainButton>
      </div>

      <div className="po-scroll">
        {pages.length === 0 ? (
          <p className="po-empty muted">{busy ? "" : "No pages. Add PDF files to start organizing."}</p>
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

      <footer className="po-foot">
        {view.busy && (
          <div className="po-busy" role="status">
            <span className="po-busy-label">
              {view.busy.label}
              {progress && importTotal > 1 ? ` (${progress.done + 1} of ${importTotal})` : ""}
            </span>
            {progress && importTotal > 1 && (
              <span className="progress po-progress" aria-hidden="true">
                <i style={{ transform: `scaleX(${progress.done / importTotal})` }} />
              </span>
            )}
            {progress && progress.pending > 0 && (
              <PlainButton onClick={() => void run("pdf_organizer_skip_imports")}>Skip remaining</PlainButton>
            )}
          </div>
        )}
        {error && (
          <p className="po-error" role="alert">
            {error}
          </p>
        )}
        {view.failures.length > 0 && (
          <ul className="po-failures po-error" role="alert" aria-label="Files that could not be imported">
            {view.failures.map((failure, index) => (
              <li key={index}>{failure}</li>
            ))}
          </ul>
        )}
        <p className="po-status muted" role="status" aria-live="polite">
          {pages.length} page{pages.length === 1 ? "" : "s"} · {selectedCount} selected
          {view.notice ? ` · ${view.notice}` : ""}
        </p>
      </footer>

      {view.prompt && (
        <PasswordPrompt
          key={`${view.prompt.file}:${view.prompt.retry}`}
          file={view.prompt.file}
          retry={view.prompt.retry}
          onSubmit={(password) => void run("pdf_organizer_password", { password })}
          onSkip={() => void run("pdf_organizer_password", { password: null })}
        />
      )}
    </div>
  );
}

createRoot(document.getElementById("root")!).render(<OrganizerApp />);
