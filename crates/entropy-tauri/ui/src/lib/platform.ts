export function isWindows(): boolean {
  return /\bWindows\b/i.test(navigator.userAgent);
}

export function applyPlatformAttrs(): void {
  document.documentElement.dataset.platform = isWindows() ? "windows" : "linux";
}

export function installChromeGuards(): void {
  applyPlatformAttrs();
  document.addEventListener("contextmenu", (event) => {
    if (event.target instanceof Element && event.target.closest("input, textarea, [contenteditable]:not([contenteditable='false'])")) return;
    event.preventDefault();
  });
}
