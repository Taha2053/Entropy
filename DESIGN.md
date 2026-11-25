# Entropy Tauri design system

## Authority

The current `../entropy-website/src/styles/tokens.css` is copied into `crates/entropy-tauri/ui/src/styles/tokens.css`. `design-tokens.json` exports its 252 effective light declarations, 23 dark overrides and ten font-face declarations verbatim, with a source SHA-256. Dark values override the light map. The supplied `../design-tokens.json` is retained under `suppliedReference` as historical context, not a second runtime theme.

`website-reference/` is absent. The available source is `../entropy-website/`; no replacement website or guessed design has been introduced. The supplied `../DESIGN.md` and `../ENTROPY_GLASS_SPEC.md` describe the approved components. Current website tokens explicitly override the historical steel-blue glow with royal blue and use Instrument Sans/DM Mono rather than the older lab's Geist. Preserve those source values; do not reinterpret them.

`docs/DESIGN.md` describes the retained GTK frontend. It is not the Tauri visual source of truth.

## Palette and material

Light canvas, surface, ink, lines, royal-blue accent, error colours, gradients and every shadow are exported as CSS expressions, not approximate sRGB conversions. `[data-theme="dark"]` changes surfaces, text and button/switch materials without recolouring the blue glass. Runtime appearance must preserve light/dark/system settings and explicitly apply saved accent and text customization.

Glass is painted: tinted gradients, an inner top highlight, blue rim and contact/drop shadows. No backdrop filter on the wheel. The category track alone uses the approved backdrop filter. Transparent wedge gaps have no disc, outer ring or seam. The selected light is drawn once through an SVG mask, never overlapping translucent fill and stroke.

## Typography and assets

Display: Instrument Serif 400 normal/italic. Body and controls: Instrument Sans 400/500. Keys and metadata: DM Mono 400/500. No serif inside the selector or wheel. Font sizes, line heights, tracking and fallback metrics are in the token export. All six woff2 files and their licences are bundled in `ui/public/fonts`; no runtime font requests to a CDN.

Typeface customization is the one deliberate extension of the copied `tokens.css`: it adds stable aliases `--font-stack-serif/-sans/-mono` (the website's exact stacks) and `:root[data-heading-font]` / `:root[data-body-font]` selectors that retarget `--font-display` / `--font-body`. Defaults are unchanged (serif headings, sans body). Settings fields `heading_font` (`serif|sans|mono`) and `body_font` (`sans|mono`) are applied by `useAppearance`; serif is not offered for body so the selector, wheel and buttons never use it. Only the bundled fonts are selectable.

The main frontend reuses the website's `Seg`, `GlowButton`, `PlainButton`, `ThemeSwitch` and shadcn-style `Input`. The wheel reuses `GlassWheel`, its SVG icons, geometry and glass stylesheet. All assets are local. Main-window content is settings, history and onboarding, not a conversion drop workspace.

## Geometry and motion

The website wheel has a −170…170 viewBox, inner/outer radii 58/152, label radius 109, hub radius 50, inset 4, tangential gap 5 and rounded stroke width 8. The highlight uses response 0.16 s, damping ratio 1 and no stretch. Opening uses response 0.18 s and scale 0.94 to 1. Selected lift is 3, plus 2 while pressed.

The selector uses response 0.28 s, damping ratio 0.82, maximum 5% stretch, vertical share 0.45, press scale 1.06, glow 0.6, transparency 0.35, rubber-band factor 0.55 and release lookahead 0.15 s. Retargeting retains position and velocity. The shared spring/RAF implementation is reused from the website; the frame loop must stop at rest. Reduced motion jumps to targets.

Native release selection remains immediate and independent of animated highlight position. Native and rendered geometry must be checked together before acceptance; copying the web SVG alone does not prove hit-zone equivalence.

Native placement and release mapping retain the WebView's fractional surface scale;
125%, 150% and 175% DPI are not rounded to integer multiples. Physical window
dimensions and origins are rounded only at the OS boundary. GTK supplies its
existing integer scale as a float, preserving the retained frontend's geometry.

On Windows, WebView2's native Copy-only file drop is forwarded to the armed Rust
session. Its client coordinates are converted using the actual physical window
origin, with non-finite/overflowing points rejected. The same bounded local-path
validation and exact armed-selection match used for XDND apply before dispatch.
Native Windows runtime acceptance is still required.

## Interaction states

Exact component recipes live in `ui/src/styles/glass.css` and `ui/src/components/controls/controls.css`, referencing the shared tokens:


The desktop wheel supplies a half-slice angular offset to the reused SVG component:
the retained native hit-test starts each clockwise interval at twelve o'clock,
whereas the website centers its first slice there. Labels, icons, slice paths
and the moving light all receive the same offset. Native hit-testing is unchanged;
this is an orientation adapter, not a change to the approved geometry or springs.
The wheel category bar now uses the shared `Seg` component, with enabled categories
and modifier badges from saved settings. Saved accent and motion settings apply
to both webviews; disabling animations also disables the shared spring loop's motion.
- Selector: white unselected label; dark selected label; approved blue modifier badge; keyboard roving tabs; visible focus ring; press/drag/release spring.
- Buttons: approved rest material and inset rim; hover lift; press scale; instant focus outline. Disabled controls cannot dispatch.
- Inputs: surface/line tokens, normal ink, visible focus ring; validation errors use the error token and accessible messages.
- Wheel: one moving selected light, selected label/icon state, press lift and reduced-motion fallback. The native window is created once, initially hidden and transparent.

## Acceptance still required

Source reuse is not visual approval. No screenshots, recordings, frame captures or agent visual verification are allowed. Human approval must cover website match, no first-show flash/box, contrast and smoothness. Native Windows runtime testing and X11 hold-to-visible measurements remain separate gates. GTK remains available until every migration acceptance check passes.
