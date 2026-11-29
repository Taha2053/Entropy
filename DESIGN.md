# Entropy design system

Extracted from every image in `design-refrence/` (1–37, 40, `wheel-light.png`, `wheel-dark.png`) and bound by the user's design decisions. The mockups are a **style** reference: features they show that Entropy lacks (CPU/GPU mode, hardware acceleration, sidebar density, tooltips toggle, highlight style, window material, reduce transparency, preview size, check for updates, play sounds, search shortcuts, Space-to-spin, folder breadcrumb popover, crop presets list beyond the real editor, date picker) are **not** built. macOS chrome in the mockups (traffic lights, menu bar, ⌘/⌥/⌃ glyphs, SF Pro) is replaced as listed under "Overrides".

All values live in `crates/entropy-tauri/ui/src/styles/tokens.css`. Components reference tokens only.

## Overrides (beat the mockups)

| Mockup | Entropy |
|---|---|
| SF Pro Display/Text | **Inter Variable** (one bundled woff2, weights 100–900; 650 used for page titles). DM Mono 400/500 for technical values only (sizes, paths, key badges, hex). |
| Traffic lights, macOS menu bar | Frameless window (`decorations: false`), custom title bar, neutral controls (minimize, maximize/restore, close) on the **right** on Linux and Windows. |
| ⌘ ⌥ ⌃ ⇧ glyphs | Text key badges: `Ctrl`, `Alt`, `Shift`, `Super`. |
| Back/forward arrows, layers/info icons in toolbar | Toolbar = page icon + page title, plus page actions only (Reset on settings pages, Clear/Cancel all/Refresh on Jobs). |
| Selected sidebar item in several styles (tint, solid) | One style everywhere: **solid accent pill, white text and icon**. |
| Save/Cancel on settings | Settings apply instantly; invalid input shows an inline red message and is not applied; Reset asks in a confirmation popover. |
| Tools shown as pages under Processing (21–29, 40) | Tools are their own small windows launched from the wheel; buttons fixed bottom-right. |
| Accent fixed blue | Every accent use follows the user's accent (default **#2447F5**). |

## Surfaces and material

Windows are one rounded slab: sidebar on the left, content on the right, separated by a 1px hairline. The mockups' frosted look is:

- **Linux:** transparent frameless window; the UI draws the slab with 12 px corners and a soft static CSS drop shadow inside a transparent ~14 px margin (margin, radius and shadow drop to 0 when maximized). Fill = static pre-composed gradient plus subtle noise (data-URI SVG `feTurbulence`, opacity ≈ 0.035, painted once). No backdrop blur.
- **Windows 11:** real Mica through `window-vibrancy`; the CSS base becomes translucent (`html[data-material="mica"]`); native shadow and system rounding, no CSS margin.
- **Windows 10:** no material; the same static gradient + noise as Linux, native shadow. No Acrylic.

### Light ("pearl")

| Token | Value | Source |
|---|---|---|
| `--win-bg` | `linear-gradient(160deg, #F1F1FC 0%, #E9EAFA 55%, #E4E7FB 100%)` | 1, 3, 13 content ≈ #E9E9F8 / #E5E9FD |
| `--sidebar-bg` | `rgba(226, 228, 250, 0.72)` over win-bg | 1 sidebar #E6E7FA |
| `--titlebar-bg` | transparent (part of content) with bottom hairline | 3 toolbar #DFE3FC |
| `--group-bg` | `rgba(255,255,255,0.55)` | 1 group #ECECFB |
| `--group-border` | `rgba(255,255,255,0.75)` outer + `rgba(24,28,64,0.06)` hairline | |
| `--group-shadow` | `0 1px 2px rgba(24,28,64,0.04)` | |
| `--field-bg` | `rgba(255,255,255,0.88)` | 40 inputs white |
| `--field-border` | `rgba(24,28,64,0.10)` | |
| `--hairline` | `rgba(24,28,64,0.08)` | 1 divider #E5E5F2 |
| `--ink` | `#1D1F2A` (graphite) | |
| `--ink-2` (secondary/hints) | `#5E6273` | |
| `--ink-3` (section headers, placeholders) | `#8A8E9F` | 1 header #808088 |
| `--track` (segmented/switch off/slider rail) | `rgba(24,28,64,0.07)` / switch off `#CFD0E2` | 1 #E0E0EC, #CECFE2, #D3D4E3 |
| `--seg-thumb` | `#FFFFFF` | 1 #F5F3FC |
| `--btn-secondary-bg` | `rgba(255,255,255,0.78)` | 1 Reset #E5E6F2 |
| `--popover-bg` | `rgba(250,250,255,0.97)` | 7, 18 |
| `--error` | `#E5484D`, text `#C8282E`, field bg `rgba(229,72,77,0.08)` | 4, 25, 40 |
| `--success` | `#2E9E62`, bg `#E2F6EA` | 30 |
| `--warning` | `#D98A00` | 7 (traffic yellow used only as hue) |
| `--running-bg` | accent 14% | 30 |

### Dark ("smoky navy")

| Token | Value | Source |
|---|---|---|
| `--win-bg` | `linear-gradient(160deg, #1E2236 0%, #1B1F31 55%, #1A1D2E 100%)` | 2 content #1B1F31 |
| `--sidebar-bg` | `rgba(36, 40, 72, 0.72)` | 2 #212443, 17 #333E5F |
| `--group-bg` | `rgba(255,255,255,0.035)` | 2 #202533 |
| `--group-border` | `rgba(255,255,255,0.08)` | |
| `--field-bg` | `rgba(255,255,255,0.06)` | 2 field #2B303F |
| `--field-border` | `rgba(255,255,255,0.10)` | |
| `--hairline` | `rgba(255,255,255,0.08)` | 2 #42445D |
| `--ink` | `#ECEEF5` | |
| `--ink-2` | `#A6ABBD` | |
| `--ink-3` | `#7E8397` | |
| `--track` | `rgba(255,255,255,0.08)`; switch off `#3A3E52` | 2 #3A3E49 |
| `--seg-thumb` | `#D9DAE4` with dark ink, per 2/4 ("selected = light pill") | 2 #CDCDD8 |
| `--btn-secondary-bg` | `rgba(255,255,255,0.10)` | 2 #424658 |
| `--popover-bg` | `rgba(44,49,68,0.98)` | 17 #49536D |
| `--error` | `#FF6369`, field bg `rgba(255,99,105,0.10)` | 17 |
| `--success` | `#4CC38A`, bg `rgba(76,195,138,0.16)` | |

Text colour is not user-selectable: dark ink (`--ink` `#1D1F2A`) on the light theme, light ink (`#ECEEF5`) on the dark theme, following System live. The stored `text_color` setting is kept for compatibility and is always written as the effective theme's ink so the backend contrast check never fails.

## Accent

Default `#2447F5`. Derived in JS (no `color-mix`, which rendered black in the wheel on WebKitGTK):

| Token | Derivation | Use |
|---|---|---|
| `--accent` | user value | primary buttons, switches on, slider fill, sidebar pill, selector text in bars, focus ring, wedge highlight, badges |
| `--accent-hover` | lighten 8% | hover |
| `--accent-pressed` | darken 12% | pressed |
| `--accent-soft` | accent at 14% alpha | running chip bg, selected list row tint, number badge |
| `--accent-ring` | accent at 45% alpha | 3px focus ring |
| `--accent-glow` | accent at 55% alpha | wedge glow, Get-started glow (dark) |
| `--on-accent` | `#FFFFFF` (or `#111` if accent luminance > 0.6) | text/icons on accent |

Preset dots (1, 13, 15, 18): blue `#2447F5`, purple `#9B5CF6`, pink `#E0559E`, red `#EF4A45`, orange `#F68A2C`, yellow `#F5C02B`, green `#35C759`, teal `#1FBFAE`, cyan `#2CC6E8`, graphite `#8E92A0`.

## Typography

Inter everywhere ("sans"). The heading/body font settings still switch families: heading serif → Instrument Serif, sans → Inter, mono → DM Mono; body sans → Inter, mono → DM Mono. Mono never changes control metrics: bars, badges, buttons and wheel labels keep fixed heights and use `text-overflow: ellipsis`.

| Role | Size / weight / line | Tracking | Mockup |
|---|---|---|---|
| App wordmark (sidebar) | 20 / 700 / 1.2 | -0.01em | "Entropy" |
| Page title (toolbar) | 17 / 650 / 1.2 | -0.01em | "Appearance", "Wheel" |
| Hero (Welcome) | 26 / 700 / 1.15 | -0.015em | 12 "Get started with Entropy" |
| Welcome lead lines | 18 / 500 / 1.45 | -0.005em | 3 |
| Section header (in-group, uppercase) | 11 / 600 / 1.2 | 0.06em, uppercase | 13–19 "THEME", "ACCENT" |
| Row label | 13 / 400 / 1.35 | 0 | |
| Row hint | 12 / 400 / 1.35, `--ink-2` | 0 | |
| Control text | 13 / 500 | 0 | |
| Sidebar item | 13 / 500 | 0 | |
| Button | 13 / 500 (large 14 / 600) | 0 | |
| Inline error | 12 / 500, `--error` | 0 | 4, 17, 40 |
| Key badge | DM Mono 11 / 500, height 18 | 0.01em | |
| Tech values (paths, sizes, hex, px/ms) | DM Mono 12 / 400 | 0 | |
| Wheel label | 13 / 600 | 0 | |

## Spacing, size, radius

4-px base grid: `--sp-1` 4, `--sp-2` 8, `--sp-3` 12, `--sp-4` 16, `--sp-5` 20, `--sp-6` 24, `--sp-8` 32.

| Element | Value |
|---|---|
| Window radius (Linux, frameless) | 12 (Windows: system-rounded) |
| Title bar height | 48; drag region = whole bar minus controls; double-click toggles maximize |
| Window control buttons | 32×28, radius 6, icon 14, hover `--track`, close hover `--error` bg + white icon; on Windows 11 the maximize button reports its rect so hovering it opens Snap Layouts |
| Sidebar width | 208; padding 12; item height 34, radius 8, icon 18, gap 10 |
| Content padding | 24 horizontal, 20 top; max content width 640 for settings |
| Group | radius 12, padding 0 14, gap between groups 20 |
| Section header | inside the group top (13–19 style) at 12 top / 6 bottom padding; or above the group (1–4, 36–37 style). Entropy uses **above-group** headers: 11 uppercase, 0 4 6 |
| Row | min-height 44, padding 8 0, label left, control right, hairline between rows (inset 0) |
| Control height | 28 (fields, selects, segmented, small buttons); large buttons 34 |
| Control radius | 7 (fields/selects/buttons), segmented track 8 / thumb 6, pills 999 |
| Switch | 38×22, knob 18, travel 16 |
| Slider | rail 4, thumb 18, value field 64 wide |
| Stepper | field + 18-wide chevron column (up/down) |
| Color well | 22 circle with 2px ring when selected (ring = accent, gap 2) |
| Preset dot | 18, gap 10 |
| Key badge | height 18 (welcome table 24), padding 0 6, radius 5 |
| Popover | radius 12, padding 6 (menu) / 14 (confirm), arrow 8 |
| Toast | radius 12, 320 wide, icon 22 |
| Progress bar | height 6, radius 3 |
| Status chip (Jobs) | height 24, radius 999, icon 14 |

## Elevation

| Token | Light | Dark |
|---|---|---|
| `--sh-1` (groups, fields) | `0 1px 2px rgba(24,28,64,.05)` | `0 1px 2px rgba(0,0,0,.25)` |
| `--sh-thumb` (segmented thumb, switch knob) | `0 1px 3px rgba(24,28,64,.16), 0 0 0 .5px rgba(24,28,64,.06)` | `0 1px 3px rgba(0,0,0,.45)` |
| `--sh-btn` (secondary buttons) | `0 1px 1.5px rgba(24,28,64,.10), inset 0 .5px 0 rgba(255,255,255,.9)` | `0 1px 1.5px rgba(0,0,0,.35), inset 0 .5px 0 rgba(255,255,255,.08)` |
| `--sh-primary` | `0 1px 2px rgba(36,71,245,.30)` (accent-tinted) | same |
| `--sh-pop` (popover, toast, menu) | `0 12px 32px rgba(24,28,64,.16), 0 2px 6px rgba(24,28,64,.08)` | `0 16px 40px rgba(0,0,0,.45), 0 2px 6px rgba(0,0,0,.3)` |
| `--sh-window` (Linux frameless) | none; compositor shadow | |

Every raised element also carries a 0.5–1px inner top highlight (`inset 0 1px 0 rgba(255,255,255,.7)` light / `.06` dark) — the "glass edge".

## Components

| Component | Spec (states: hover, pressed, focus-visible, disabled, error) |
|---|---|
| **Sidebar item** | Icon 18 (1.5 stroke) + label. Hover `--track`. Selected: solid `--accent` pill, `--on-accent` text and icon. Focus-visible: accent ring. |
| **Primary button** | `--accent` fill, white 500 text, optional leading icon 16. Hover lighter, pressed darker + scale .98, disabled = 45% opacity accent with white 70% text (25), focus ring 3px `--accent-ring` (12 dark shows glow ring). |
| **Secondary button** | `--btn-secondary-bg`, `--ink`, `--sh-btn`, 1px `--field-border`. Hover +4% ink tint, pressed inset. |
| **Destructive button** | `--error` fill, white text (confirm popovers for Clear/Reset all). |
| **Icon button** | 28×28 transparent, hover `--track`. |
| **Switch** | track `--track-off` → `--accent`; knob white with `--sh-thumb`; knob slides with transform. |
| **Segmented control** | track `--track`, radius 8, 2px inset; thumb `--seg-thumb` + `--sh-thumb` slides (transform) via the shared spring; optional icons (13 Light/Dark/Auto with Monitor/Moon/Sun). Divider hairlines between unselected segments (2, 13). |
| **Popup select** | field look, value left, up/down chevron (`ChevronsUpDown`) right. Opens an in-app list popover: rows 28 tall, radius 6, selected row has a check on the left (7) and accent fill + white text on hover/active (17, 22). |
| **Text field** | `--field-bg`, 1px `--field-border`, radius 7, 28 tall. Focus: border accent + 3px ring. Error: border `--error`, bg error tint, trailing `CircleAlert` icon (25), message below in red (4, 40). |
| **Stepper field** | text field + compact chevron column; DM Mono value with unit suffix ("320 px", "200 ms", "90 %"). |
| **Slider** | rail `--track`, fill `--accent`, thumb white 18 + `--sh-thumb`; paired value stepper field to the right (1, 7, 15). |
| **Path field** | read-only field showing the path in DM Mono, ellipsised at the start, trailing folder icon button (1, 4); empty state "Beside the original file". |
| **Color well + presets + picker** | presets row of dots, separator, custom well (1). Picker popover (18): presets, hue slider, saturation/value square, hex field (DM Mono). No eyedropper. |
| **Key badge** | `Shift`, `Ctrl`, `Alt`, `Super` text, mono 11, field-like bg + `--sh-btn`. On accent surfaces: white 18% bg. |
| **Tooltip** | dark-in-light (`#1D1F2A` 92%) / light-in-dark, 12 text, radius 6, appears after 500 ms, opacity only. |
| **Popover / confirm popover** | `--popover-bg`, `--sh-pop`, radius 12, arrow. Confirm: title 13/600, body 12 `--ink-2`, buttons Cancel (secondary) + Reset (primary or destructive) bottom-right (7, 18, 27). |
| **Toast** | bottom-right stack, glass card, leading status icon (success `CircleCheck` green, error `CircleAlert` red, progress icon), title 13/600, body 12, close X; progress variant with bar + percent (7, 31). |
| **Progress bar** | rail `--track`, fill `--accent`, 6 tall; indeterminate = travelling 30% segment (transform only). |
| **Status chip** | Queued: `--track` bg, Clock icon, `--ink-2`. Running: `--accent-soft` bg, Play/Loader icon, accent text. Completed: success bg, Check, success text. Failed: error tint bg, X, error text (30). |
| **Job row** | file icon or thumbnail 40, name 13/600, sub-line 12 `--ink-2` (status, size, reason), progress bar + % when running, trailing actions (Open, Cancel, ⋯). |

## Window layouts

**Main window** (980×720, min 780×560): `[sidebar 208 | content]`. The title bar row spans both: the sidebar part shows the wordmark "Entropy"; the content part shows page icon + title on the left, page actions then window controls on the right. Sidebar items in order with fixed icons:

| Page | Lucide icon |
|---|---|
| Welcome | `House` |
| General | `Settings` |
| Appearance | `SunMoon` |
| Wheel | `ChartPie` |
| Shortcuts | `Keyboard` |
| Processing | `SlidersHorizontal` |
| Jobs | `ListTodo` |

Settings pages that host a live wheel preview (Wheel, Appearance) use two columns ≥ 900 px wide (form 1fr, preview 320) and stack below that.

**Tool windows** (operation, metadata, image editor, PDF organizer): same frameless slab without sidebar; title bar = tool icon + title (e.g. `Crop` "Crop", `File` "photo.png") + window controls; body scrolls; footer is a fixed bar with hairline top, buttons right-aligned (Cancel secondary, primary action) — never clipped (footer is `flex: none`, body `min-height: 0; overflow: auto`).

**Shelf**: floating glass panel, toolbar icons (Pin, PanelRight, Trash2) at top, rows/tiles of thumbnails with remove X; confirmation popover for Clear (27).

**Empty states** (Jobs, Shelf): centred Lucide icon 32 in `--ink-3`, title 14/600, one-line hint 12 `--ink-2`, no illustration.

**Chrome behaviour** (all windows): thin overlay scrollbars (8 px, transparent track, `--scroll-thumb` light/dark, radius 4); no default webview context menu (allowed only in text inputs); UI labels are not selectable (inputs, paths and error text are); arrow cursor on every control, text cursor only in text fields.

## Wheel window

The Size setting **is** the wheel diameter in logical px: default 300, range 240–400. The layout below is drawn at 300 and scaled by `unit = size / 300`, but never with `zoom` or a CSS scale: `components/wheel/layout.ts` multiplies the tokens by `unit` and rounds to whole px (`--wls-*` variables, even sizes so centred boxes land on integer lefts), the SVG gets real `width`/`height` (viewBox stays in design units), label/icon anchors are snapped to whole px, and the wedge pop offset is rounded to whole px. Native layout (window size, centre, hit-testing) stays in Rust.

| Part | Value |
|---|---|
| Wheel diameter | 300 (outer radius 150) |
| Hub | 108 diameter frosted disc; thumbnail 64 radius 14, file size only (DM Mono 11/500, never below 11 px) below it — the name is in the chip under the wheel |
| Wedge ring | inner radius 60, outer 150; gap 3.5 between wedges (parallel-sided), corner fillets 10 outer / 6 inner |
| Frosted surfaces | wedges, hub, bar track and filename chip are flat translucent fills. Alpha = `max(floor, base × Opacity setting)`; compositor blur on (`data-blur="on"`): base .75 / floor .60; off (default until `wheel:blur` arrives, and in settings previews): base .94 / floor .88. Text, icons and badges never take opacity. The native side blurs the circle (r = 157·unit, wedge pop included) and the two pills the UI reports with `wheel_blur_shapes` |
| Borders | one crisp neutral 1 px hairline (real px, `vector-effect: non-scaling-stroke` on SVG): white 50 % light, white 12 % dark. No accent ring, glow, halo, hub-ring gradient or drop shadow |
| Wedge hover | accent fill only (radial: accent-hover at outer edge → accent), white icon + label, and a 7 px outward pop along its bisector with the wheel spring (offset rounded to whole px). **No glow element** and no blur filters anywhere in the wheel window |
| Wedge content | Lucide icon 22 (1.5 absolute stroke) above label Inter 13/600 (≥ 11 px); two-line wrap for long labels ("Add to / Shelf") |
| Bar | 392×44 pill at size 300 (315×36 at 240, 523×58 at 400; width = one 128-wide slot per enabled category plus 3 padding and 1 hairline each side), 15 above the wheel; per tab: icon 16 + label 13/500 + key badge (Inter 11/500, 18 tall, subtle neutral chip, plain text, identical on the selected tab); 6 px tab padding, no divider lines; labels never truncate. Selector = clean raised neutral pill (white light / light glass dark) sliding with the spring; only the selected tab's icon and label turn accent |
| Filename chip | 26 tall frosted pill centred 14 below the wheel (no action label under the wheel), 12/500, max-width 240, ellipsis, tooltip with the full name |
| Text rendering | `-webkit-font-smoothing: antialiased`; Inter Variable 500/600 only; no text-shadow; no transform on text containers at rest |
| Window | transparent, created at startup, hidden; no backdrop-filter |

Dark wheel: wedges smoky glass on navy, hub glass ring with light edge, bar dark glass with light selector (33).

## Motion

- Only `transform` and `opacity` animate. No animated blur, shadow, size, or layout.
- One shared rAF loop (`lib/glassLoop.ts`) drives the segmented thumb, bar selector, wedge pop and highlight; it stops at rest.
- Springs: segmented/bar selector critically damped, settle 350–450 ms, no overshoot; wedge pop/highlight settle 120–160 ms.
- Popovers/menus/tooltips: opacity 0→1 + translateY(4→0)/scale(.98→1), 140 ms ease-out; out 100 ms.
- Toasts: translateY(8→0) + opacity, 180 ms.
- Switch knob: transform 160 ms.
- Hover/pressed colour changes: 120 ms `background-color`/`color` transitions (no layout).
- Reduced motion (OS preference or `animations_enabled = false`): all of the above jump instantly.
- No idle animation in the main window.

## Iconography

Lucide (`lucide-react`), stroke 1.5, 16–20 px (sidebar 18, row icons 18, buttons 16, wheel 22). Icon sheet (5): navigation House, Settings, SunMoon, ChartPie, Keyboard, SlidersHorizontal, ListTodo; conversion FileImage, Image, FileText; editing Crop, RotateCcw, Maximize2, Pencil, Tags; shelf Pin, PanelRight, Trash2; jobs Clock, LoaderCircle, CircleCheck, CircleAlert.
