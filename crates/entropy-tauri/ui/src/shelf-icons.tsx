import pin from "./assets/shelf/pin-symbolic.svg?raw";

/** The application's bundled symbolic icons (data/icons), inlined so they follow `currentColor`. */
const bundled = import.meta.glob("../../../../data/icons/{ui,format,wheel}/*.svg", {
  query: "?raw",
  import: "default",
  eager: true,
}) as Record<string, string>;

/** `data/icons/<group>/<name>-symbolic.svg` keyed by `<name>-symbolic`. */
const BY_NAME: Record<string, string> = { "pin-symbolic": pin };
for (const [path, svg] of Object.entries(bundled)) {
  const name = path.slice(path.lastIndexOf("/") + 1).replace(/\.svg$/, "");
  BY_NAME[name] = svg;
}

/**
 * Resolve a native icon name (`entropy-format-png-symbolic`) to its bundled
 * SVG, falling back to the generic file glyph.
 */
export function iconSvg(name: string): string {
  return BY_NAME[name.replace(/^entropy-/, "")] ?? BY_NAME["file-symbolic"];
}

/** A bundled symbolic icon sized by its container (see `.shelf-icon` in shelf.css). */
export function ShelfIcon({ name }: { name: string }) {
  return <span className="shelf-icon" aria-hidden="true" dangerouslySetInnerHTML={{ __html: iconSvg(name) }} />;
}
