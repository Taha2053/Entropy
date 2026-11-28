import { invoke, isTauri } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { Copy, Minus, Square, X } from "lucide-react";
import { useEffect, useRef, useState, type ReactNode } from "react";
import { isWindows } from "@/lib/platform";
import { IconButton } from "./Buttons";

export interface TitleBarProps {
  left?: ReactNode;
  title?: ReactNode;
  icon?: ReactNode;
  actions?: ReactNode;
  maximizable?: boolean;
  minimizable?: boolean;
}

export function TitleBar({ left, title, icon, actions, maximizable = true, minimizable = true }: TitleBarProps) {
  const [maximized, setMaximized] = useState(false);
  const [nativeHover, setNativeHover] = useState(false);
  const maximizeButton = useRef<HTMLButtonElement>(null);
  const header = useRef<HTMLElement>(null);
  const native = isTauri();

  useEffect(() => {
    if (!maximizable || !native) return;
    const win = getCurrentWindow();
    let active = true;
    let unlisten: (() => void) | undefined;
    const refresh = () => void win.isMaximized().then((value) => { if (active) setMaximized(value); }, () => {});
    refresh();
    void win.onResized(refresh).then((unsub) => { if (active) unlisten = unsub; else unsub(); }, () => {});
    return () => { active = false; unlisten?.(); };
  }, [maximizable, native]);

  useEffect(() => {
    const button = maximizeButton.current;
    if (!native || !isWindows()) return;
    const clear = () => { void invoke("titlebar_maximize_rect", { x: 0, y: 0, width: 0, height: 0 }).catch(() => {}); };
    if (!maximizable || !button) { clear(); return; }
    const win = getCurrentWindow();
    let active = true;
    let unlisten: (() => void) | undefined;
    const report = () => {
      const { x, y, width, height } = button.getBoundingClientRect();
      void invoke("titlebar_maximize_rect", { x, y, width, height }).catch(() => {});
    };
    const observer = new ResizeObserver(report);
    observer.observe(button);
    if (header.current) observer.observe(header.current);
    window.addEventListener("resize", report);
    void win.listen<boolean>("titlebar:max-hover", ({ payload }) => { if (active) setNativeHover(payload); })
      .then((remove) => { if (active) unlisten = remove; else remove(); }, () => {});
    report();
    return () => {
      active = false;
      observer.disconnect();
      window.removeEventListener("resize", report);
      unlisten?.();
      clear();
    };
  }, [maximizable, native]);

  const toggle = () => { if (native) void getCurrentWindow().toggleMaximize().catch(console.error); };
  return <header className="ctl-titlebar" ref={header} data-tauri-drag-region onMouseDown={(event) => {
    if (event.button !== 0 || event.detail !== 2 || !(event.target instanceof HTMLElement) || !event.target.hasAttribute("data-tauri-drag-region")) return;
    // Tauri also handles second presses in its document listener; dispatch only once.
    event.stopPropagation();
    if (maximizable) toggle();
  }}>
    {left != null && <div className="ctl-titlebar-left" data-tauri-drag-region>{left}</div>}
    <div className="ctl-titlebar-title" data-tauri-drag-region>
      {icon && <span className="ctl-icon" data-tauri-drag-region aria-hidden="true">{icon}</span>}
      {title != null && <span className="ctl-ellipsis" data-tauri-drag-region>{title}</span>}
    </div>
    {actions && <div className="ctl-titlebar-actions" data-no-drag>{actions}</div>}
    <div className="ctl-titlebar-buttons" data-no-drag>
      {minimizable && <IconButton label="Minimize" disabled={!native} icon={<Minus strokeWidth={1.5} />} onClick={() => void getCurrentWindow().minimize().catch(console.error)} />}
      {maximizable && <IconButton ref={maximizeButton} label={maximized ? "Restore" : "Maximize"} disabled={!native}
        data-native-hover={nativeHover} icon={maximized ? <Copy strokeWidth={1.5} /> : <Square strokeWidth={1.5} />} onClick={toggle} />}
      <IconButton label="Close" disabled={!native} className="ctl-window-close" icon={<X strokeWidth={1.5} />} onClick={() => void getCurrentWindow().close().catch(console.error)} />
    </div>
  </header>;
}
