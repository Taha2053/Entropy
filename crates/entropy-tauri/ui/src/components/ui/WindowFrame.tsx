import { useEffect, useState, type ReactNode } from "react";
import { isTauri } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { useWindowMaterial } from "@/hooks/useTheme";
import { cn } from "@/lib/utils";

export function WindowFrame({ className, children }: { className?: string; children: ReactNode }) {
  const [maximized, setMaximized] = useState(false);
  useWindowMaterial();

  useEffect(() => {
    if (!isTauri()) return;
    const win = getCurrentWindow();
    let active = true;
    let unlisten: (() => void) | undefined;
    let revision = 0;
    const refresh = () => {
      const request = ++revision;
      void win.isMaximized().then((value) => { if (active && request === revision) setMaximized(value); }, () => {});
    };
    refresh();
    void win.onResized(refresh).then((remove) => {
      if (active) { unlisten = remove; refresh(); } else remove();
    }, () => {});
    return () => { active = false; unlisten?.(); };
  }, []);

  return <div className="ctl-window-frame" data-maximized={maximized}>
    <div className={cn("ctl-window-slab", className)}>{children}</div>
  </div>;
}
