# Entropy visual design

## Direction

The memorable element is the action wheel: a precise cobalt instrument that turns file intent into motion. The surrounding application stays quiet, flat, and spacious so the wheel is never competing with dashboard chrome.

## Tokens

| Token | Light | Dark | Role |
|---|---|---|---|
| `accent` | `#3157D5` | `#6D8BFF` | selected wedge, focus, primary action |
| `accent-strong` | `#1839A9` | `#9AAEFF` | pressed and high-contrast states |
| `surface` | `#F7F8FC` | `#17191F` | window field |
| `panel` | `#FFFFFF` | `#22252D` | drop surface and workspaces |
| `text` | `#171A23` | `#F5F6FA` | primary text |
| `muted` | `#646B7A` | `#AEB5C3` | secondary metadata |

Use the desktop UI font through GTK. File names and metadata use tabular figures where available. Do not bundle a display font or imitate terminal typography.

## Layout

The default window is one continuous workspace, not a grid of cards.

```text
┌─────────────────────────────────────────────────────────────┐
│ Entropy                              History   Settings      │
│                                                             │
│          Drop files or choose files                         │
│          Supported actions appear from the selection        │
│                                                             │
│                       ╭────────╮                            │
│                    ╭──┤ wheel  ├──╮                         │
│                    ╰──┤ focus  ├──╯                         │
│                       ╰────────╯                            │
│                                                             │
│ selection strip                                  jobs       │
└─────────────────────────────────────────────────────────────┘
```

Left-align instructional copy. Center only the drop target and wheel because their geometry is the interaction. Organizer pages use a wrapping thumbnail canvas with a narrow action rail; settings use a single readable column.

## Wheel behavior

- Maximum ten primary wedges (`MAX_WEDGES` in `wheel.rs`). Additional operations use one explicit “More actions” wedge.
- A center dead zone (the hub) cancels. The selected slice is one accent-coloured highlight that glides between slices, reaches 10 design units past the rim and carries a soft accent glow.
- Hold mode starts on shortcut press and commits on release outside the dead zone. Toggle mode commits with click or Enter; Escape cancels.
- Arrow keys rotate selection; Home clears; Enter confirms. Labels remain horizontal and never rotate with wedges.
- Motion duration: 120 ms open, 80 ms selection. Reduced-motion removes interpolation but preserves state changes.
- The wheel defaults to 320 logical px, adjustable from 240 to 440; explicit saved sizes remain unchanged. In the Tauri wheel window the setting scales the whole reference layout (`design-refrence/wheel-{light,dark}.png`): 320 draws a 340 px wheel, with the category bar and caption in the same proportions.
- Drawing, labels, hover, and pointer activation share the configured wheel geometry. Rectangular label bounds do not override wedge selection. X11 placement and drag targets account for display scale; sampled root coordinates map through the actual window origin into logical widget coordinates.
- Slices are separated rounded segments of 90%-opaque glass, slice 0 centred at twelve o'clock, each with a Lucide icon above its label; long labels wrap onto two lines. The hub shows a preview of the first file (or its file-type icon) with its name and size; a caption below names the action. The category bar above the ring shows an icon, label and modifier key per category.
- Drags show nothing until a fully validated local file selection with available actions exists. Sources that do not offer `text/uri-list` (browser text, tabs) release the target immediately.
- Share is platform-specific. Linux: Share opens the desktop Bluetooth sender (BlueDevil or GNOME Bluetooth). Windows: Share opens the system share sheet (icon: share), and a separate **Send via Bluetooth** wedge (Bluetooth icon; absent from the wheel and Settings → Actions on other platforms) shows the system device picker at the pointer, filtered to paired devices that offer OBEX Object Push, then sends each file over an encrypted RFCOMM link with the in-process OBEX client (`obex.rs`; folders are zipped first, files up to 4 GiB). Progress appears in the status line, success as a tray notification (when notifications are on), and failures as an error notification; one transfer runs at a time. Dismissing the picker sends nothing.
- Settings → Actions lets users hide individual wedges per file type; a mixed selection hides an action if any selected type hides it.
- Crop, Resize and Rotate on a single raster image open a small editor (`image_editor.rs`) showing the oriented picture with only that edit: a draggable crop box with handles, thirds guides and aspect presets; width/height with an aspect lock and 25/50/75 % shortcuts; quarter-turn buttons with a live preview. Every visual control has numeric fields. Multi-file selections, PDFs and formats without an in-process preview (HEIC/AVIF) keep the numeric dialog or direct action.
- Edit Metadata (Tools wheel, after Strip Metadata) opens a short form with only the fields the file can store: images (JPEG/PNG/TIFF EXIF: description, author, copyright, date), PDF (title, author, subject), audio (title, artist, album, date, comment, copyright) and video. Single files are prefilled where readable in-process (images, PDF); unchanged fields are kept, emptied fields are removed. Media tags are written with a stream copy, so audio/video and cover art are untouched.

## Output naming

Every produced file is named `<original>_<action>.<ext>`: `photo_converted_png.png`, `photo_compressed.jpg`, `clip_trimmed.mp4`, `doc_metadata_removed.pdf`, `report_split_part_2.pdf`, `notes_duplicated.txt`. Collisions append ` (2)`. The suffix comes from `OperationOptions::output_suffix` in `entropy-core`.

## Accessibility

Focus is always visible. All actions expose accessible names and loss classification. Accent and text customization is accepted only when contrast is at least 4.5:1 for normal text and 3:1 for large text and controls. Color is never the only selected-state cue. Errors state the failed file, operation, and corrective action.

## Self-critique

The initial concept used multiple rounded statistic panels and decorative gradients. Those patterns did not encode file work and diluted the signature interaction. They were removed. One restrained drop surface, one wheel, and one status strip make the product specific to fast file actions rather than a generic dashboard.
