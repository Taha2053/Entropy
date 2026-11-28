import { getCurrentWindow } from "@tauri-apps/api/window";
import { Copy, Minus, Square, X } from "lucide-react";
import { useEffect, useState, type ReactNode } from "react";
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

  useEffect(() => {
    if (!maximizable) return;
    const win = getCurrentWindow();
    let active = true;
    let unlisten: (() => void) | undefined;
    const refresh = () => void win.isMaximized().then((value) => { if (active) setMaximized(value); }, () => {});
    refresh();
    void win.onResized(refresh).then((unsub) => { if (active) unlisten = unsub; else unsub(); }, () => {});
    return () => { active = false; unlisten?.(); };
  }, [maximizable]);

  const toggle = () => { void getCurrentWindow().toggleMaximize().catch(console.error); };
  return <header className="ctl-titlebar" data-tauri-drag-region onMouseDown={(event) => {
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
      {minimizable && <IconButton label="Minimize" icon={<Minus strokeWidth={1.5} />} onClick={() => void getCurrentWindow().minimize().catch(console.error)} />}
      {maximizable && <IconButton label={maximized ? "Restore" : "Maximize"} icon={maximized ? <Copy strokeWidth={1.5} /> : <Square strokeWidth={1.5} />} onClick={toggle} />}
      <IconButton label="Close" className="ctl-window-close" icon={<X strokeWidth={1.5} />} onClick={() => void getCurrentWindow().close().catch(console.error)} />
    </div>
  </header>;
}
