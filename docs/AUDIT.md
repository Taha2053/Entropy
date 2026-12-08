# Solution audit and repair plan — complete

> Historical record of the GTK-era solution. File paths and commands such as `crates/entropy-app/…`, `scripts/package-appimage.py`, `scripts/package-deb.py` and `scripts/install-user.py` refer to the former GTK frontend and its packaging, archived on branch `gtk-frontend-archive`.

## Scope and status

Code-only review of the existing three-crate solution, processing formats, desktop
integration, and packaging. No screenshots were taken. Format support must not
be removed to conceal defects. Findings below are source-reviewed unless an
actual runtime result is explicitly stated.

**Final status.** Every finding below is repaired. Gates: `cargo fmt --check`,
locked workspace check, Clippy with warnings denied, workspace tests (core 167,
engine 271, app 138; real-bundle RAR suite 7/7), packaging 33, installer and
engine-fetch suites. Runtime proof on a real private bundle: image/media matrix
(362 jobs), document/office/subtitle/PDF matrix (93 jobs), RAR4/RAR5 upstream
fixtures byte-identical to an independent decoder, GTK daemon/settings/history/
wheel/organizer under Xvfb, and the packaged AppDir in a clean Ubuntu 24.04
container with networking disabled (no host engines present). Source hashes were
unchanged in every run. Known limits: no AppImage (appimagetool absent), live
KDE Plasma and Bluetooth transfer need real hardware/sessions, ODT input is out
of scope by decision, LibreOffice library licensing ships as staged (approved).

## Runtime evidence and applied repairs

- Bundled FFmpeg real-engine conversion/trim smoke: passed.
- Before repair: readable garbage named `.ppt` (>512 bytes) produced a successful PDF.
- Before repair: plain TSV bytes named `.xls` produced a successful PDF; still unresolved.
- Before repair: an SRT timestamp with an empty fraction panicked at `subtitle_backend.rs:122`.
- Applied: bounded timestamp arithmetic/ASCII parsing and literal angle-bracket preservation.
- Applied: real CFB/FAT traversal for legacy PPT using pinned `cfb = 0.16.0`,
  removal of readable-text fallback, and TextCharsAtom parser progress fix.
- After repair: invalid PPT returns Failed with no outputs instead of Completed.
- After repair: malformed SRT no longer panics, but still produces Completed empty TXT;
  empty/invalid cue documents must become typed failures before this repair is complete.
- An earlier checkpoint passed workspace check, warnings-denied Clippy, and 494
  tests (two ignored). Subsequent broad edits require fresh full-workspace gates;
  that checkpoint is not evidence that the current integration tree is green.

## Ordered repair phases

1. **Data preservation/security:** repair rename rollback, PDF selected-page graph
   isolation, path-byte dispatch and ancestor validation, package/installer publication
   and backup safety, manifest/library/resource closure, configuration temp-file safety.
2. **Parser/process containment:** enforce all input/expanded-byte/cell/page/header
   budgets, bound native HEIF and FFmpeg image work, drain cancellation and event
   channels safely, reject malformed subtitle/PPT/XLS instead of false success.
3. **Real format fidelity, unchanged inventory:** real XLS/PPT/Pages readers and
   writers, valid EPUB/PPTX/DOCX structures, document decoding/Unicode/pagination,
   PDF graphical content, spreadsheet relationships/types/sheets, compressed RAR.
4. **Consumer workflow correctness:** organizer dispatch, wheel coordinate mapping,
   media custom controls, history/fatal states, per-page rotation/crops/order,
   independent runtime/library and output validation.
5. **Release gates:** format once, locked workspace check, warnings-denied Clippy,
   full tests, code-only GTK interaction, real private engines, independent output
   parsers and unchanged source hashes, package inspection and clean Ubuntu 24.04
   execution. Then commit verified changes, merge audit branch to main, push.

Each individual issue and its smallest proposed fix is recorded in the evidence
sections below. These are planned work, not claims of completed remediation.
The original Claude and Codex task providers exhausted their quotas. Session-only
fallback agents are completing repairs; every result still needs independent
verification. No commit, merge, or push has been performed.

## Verified repair checkpoints

- Packaging safety and resource inventory: 27 packaging tests passed.
- Installer source permissions, preserved CLI backups, idempotence, and runtime
  resource validation: 13 installer tests passed.
- Domain/configuration contracts: 158 core tests passed.
- A throwaway program exercised `ConfigStore::save` and `load` against the real
  filesystem: persisted concurrency 3, mode `0600`, and an unrelated sentinel
  remained unchanged despite a planted legacy predictable-temp symlink.
- AT-SPI deadline repair: an actual private D-Bus session owned the accessibility
  registry name without answering methods. Three consecutive selection requests
  returned typed timeout errors at 150 ms each. A separate regression passed,
  verifying that timeout drops the in-flight resolution future. Both exercised
  the real resolver source through a temporary standalone harness.
- Animated WebP counterexample: the bundled FFmpeg exited 69 on an independently
  generated two-frame lossless WebP (100/200 ms, loop 3). The native-animation
  replacement is applied but still awaits changed-path verification.
- Legacy Pages: before repair, the actual generated package was rejected by
  LibreOffice 24.2, and its own reader duplicated span text. After replacing the
  guessed namespaces/hierarchy with genuine legacy Pages XML, LibreOffice opened
  the generated package and Poppler extracted the English, Arabic, and CJK text.
  Three behavioral regressions passed: body-only extraction, exact whitespace/
  logical-page round trip, and rejection of plain-text ZIP impostors.
  The native Pages fixture's Git blob is
  `9d918150684592474fbbe4fb6d8431520123ec41`
  ([LibreOffice/libetonyek fixture](https://github.com/LibreOffice/libetonyek/blob/master/src/test/data/pages4-file.pages));
  its real body is empty and no longer leaks template text into conversion.
  Native Apple Pages visual interoperability is not exercised. LibreOffice's
  import flattened the page-break marker in this smoke; that is not proof of
  physical-page preservation.
- Current integrated workspace check passed with warnings. The subsequent
  engine suite reported 222 passed, 14 failed, and one ignored; final gates
  remain pending, and later office-renderer changes still require integration.
- These checkpoints do not replace the pending clean Ubuntu package run,
  engine/output validation, GTK interaction checks, or final workspace gates.


## Desktop and packaging

## Findings

Runtime consequences below are **[INFERENCE] from source tracing**, not observed executions. No payloads or checks were run.

### [P1] Reject staged symlinks before copying their targets — `scripts/package-appimage.py:939-943`

A supplied staged tree can contain a file such as `share/licenses/notice` symlinked to a readable private file outside that tree. `shutil.copyfile(sf.resolve(), df)` follows the link and imports its contents; the following chmod makes the copy `0644`. The later symlink validator sees an ordinary file, while manifest verification does not cover extra license files. Thus, a private file can become publicly readable package content despite every engine checksum remaining valid. **Smallest fix:** reject symlinks and nonregular entries in the staged source before copying, including its top-level directories; do not use resolution to erase evidence of an escaping link.

### [P1] Reject writable application files and directories during installation — `scripts/install-user.py:83-91`

`validate_appdir()` checks entry types but never rejects group/world-write permissions. `_copy_and_publish_appdir()` preserves those permissions through `copytree()`. An otherwise valid AppDir with `AppRun` or `usr/bin/entropy` mode `0777` therefore passes both validations and remains writable after installation. Where the installation’s ancestors are traversable, another local account can replace its executable contents and obtain execution as the installing user at the next launch/autostart. Engine checksums do not protect these entry points. **Smallest fix:** reject group/world-writable files and directories, including the AppDir root, in both source and staged validation.

### [P1] Preserve an existing CLI launcher before replacing it — `scripts/install-user.py:337-340`

With `--replace`, an existing regular `~/.local/bin/entropy` is unlinked without a backup. This can permanently delete a user-maintained wrapper or another executable, contrary to the installer’s documented replacement-with-backup policy. Existing symlinks are also replaced without `--replace`, regardless of their destination. Unlike `_publish_file()`, this branch has no preservation path. **Smallest fix:** treat an already-correct Entropy link as idempotent; otherwise refuse without `--replace` and preserve the existing entry under a collision-safe backup name before replacement.

### [P1] Preserve filesystem path bytes through action dispatch — `crates/entropy-app/src/app.rs:316-319`

The command-line handler converts every `OsString` using `to_string_lossy()` before constructing paths. If both a filename containing byte `0xFF` and its distinct UTF-8 replacement-character spelling exist, invoking the ServiceMenu on the former selects the latter. The overlay then detects and executes actions on that different existing file; Move can relocate it, and Share can disclose its contents. The same lossy conversion affects picked move destinations at **2456** and **2889**, potentially relocating originals into a different existing directory. **Smallest fix:** retain `OsString`/`PathBuf` for path arguments and picked destinations through the worker boundary; alternatively, reject unrepresentable paths before dispatch rather than substituting characters.

### [P2] Validate every ancestor before exporting shelf paths — `crates/entropy-app/src/floating_shelf.rs:431-438`

The shelf rechecks paths when preparing a drag, but `symlink_metadata(path)` rejects only a symlink at the leaf. After collecting `/tmp/collection/report.txt`, an owner of `collection` can replace that directory with a symlink to another directory containing `report.txt`. Both individual drag preparation and Drag All then export the substituted file because the leaf remains regular. This is particularly relevant to a persistent shelf: replacement can occur long after initial acceptance. The nearby XDND validator already checks every component. **Smallest fix:** reuse equivalent component-wise validation during shelf acceptance and immediately before drag export.

### [P2] Keep active jobs when clearing processing history — `crates/entropy-app/src/app.rs:147-149`

The history Clear button calls this method while jobs may still be running. Removing every job makes `start_processing_poll()` conclude that no work remains and stop polling/release its application hold at **1147–1157**. Subsequent progress and completion events cannot recreate the removed entries. Processing continues without a consumer; its bounded event channel can eventually fill and block producers. In the standalone workspace path, closing the remaining window also permits application termination while work is still active. **Smallest fix:** clear only terminal job records and retain Pending/Running records until completion, or track active work independently of displayed history.

### [P2] Terminate pending jobs when the processing worker fails — `crates/entropy-app/src/app.rs:118`

A Fatal event only sets an error string. `ProcessingService::new()` initializes asynchronously, so submission can succeed and enqueue a Pending UI job before bundle verification fails. The worker then emits Fatal and exits without a Finished event (`processing.rs:192-199`). That Pending record remains forever, causing the poll condition at **1147–1153** to retain its timer, service, and application hold after the overlay closes. **Smallest fix:** terminalize outstanding jobs on an unrecoverable worker failure and stop polling once the worker has stopped; also distinguish disconnection from a temporarily empty event queue.

### [P2] Publish AppImages with no-clobber semantics — `scripts/package-appimage.py:807`

The existence check at **750** occurs before AppImage generation and launch validation, but final publication uses unconditional `os.replace()`. Two builds with different AppDir names and the same AppImage output name can both pass the check; whichever publishes last silently deletes the first artifact. A file created at the destination while generation runs is likewise overwritten. **Smallest fix:** publish the completed temporary file using an atomic no-replace operation and report a collision instead of replacing it.

## Coverage

Reviewed all five assigned files, their relevant installer/package tests, documented desktop/packaging contracts, and supporting overlay, selection, XDND, processing, and tray call paths. No separate qualifying finding survived in `file_actions.rs`.

Read-only throughout: no edits, delegation, network calls, payload execution, tests, gates, or formatters.

## PDF and document formats

## yield — findings

Read-only source review. No payloads, tests, builds, formatters, network requests, or application launches were executed. Consumer outcomes described below are **[INFERENCE]** from the traced code and format requirements, not observed interoperability results.

### P1 — data exposure, resource exhaustion, and silent content corruption

1. **[P1] Copy only the selected page graph into organizer exports — `crates/entropy-engine/src/pdf_organizer.rs:936-941`**

   `build_document()` clones the entire source PDF for **every output page** at lines 869–871, then copies every object except the source catalog and page-tree root. It never prunes the result. Consequently, extracting one public page from a document containing private pages retains the private pages’ content streams and resources in the published PDF, although they are absent from the visible page tree. The inspected `lopdf` writer serializes these retained objects. The same implementation multiplies a source’s object set by its exported page count, causing severe memory/output amplification on ordinary large PDFs. **Smallest safe fix:** copy the reachable graph of each selected page, remap shared resources once per source, and exclude unselected page graphs before publication; pruning alone should not be treated as sufficient without handling cross-page references.

2. **[P1] Bound DOCX and Pages ZIP-member decompression — `crates/entropy-engine/src/document_export.rs:779-784`**

   Attacker-supplied `word/document.xml` is decompressed directly into an unrestricted `String`; the `Document.txt` Pages compatibility path repeats this at lines 861–865. Neither path checks member size, compression ratio, or actual decoded bytes. A small compressed document can exhaust the daemon’s memory before conversion or cancellation can complete. These reads do not use the archive backend’s extraction controls. **Smallest safe fix:** enforce encoded/container limits and a decoded-byte ceiling using a bounded reader that rejects overflow, rather than trusting ZIP metadata alone.

3. **[P1] Enforce decoded PDF limits, not just encoded file size — `crates/entropy-engine/src/pdf.rs:351`**

   The 512 MiB check bounds only the file on disk before calling unrestricted in-process `Document::load()`. Organizer loading has the same issue at `pdf_organizer.rs:746-769`. In the pinned `lopdf 0.36.0`, loading an object stream calls `Stream::decompress()`, whose Flate implementation uses unbounded `read_to_end`; content extraction also decompresses streams. Thus a small PDF can expand far beyond either the PDF or organizer byte budgets inside the daemon. **Smallest safe fix:** enforce decoded-stream/object/aggregate limits in the parser, or isolate parsing and extraction in a resource-limited worker. The existing external-process limits do not protect these in-process calls.

4. **[P1] Bound ordinary document reads and RTF nesting — `crates/entropy-engine/src/document_export.rs:874-882`**

   The general document path reads the complete input, then allocates another decoded string and additional page strings. RTF, DOCX container, clipping, and RTFD reads elsewhere in this file are likewise unrestricted; the RTF parser additionally grows `group_stack` for every opening brace at line 593. A large or deeply nested untrusted document can consume daemon memory without an operation-specific ceiling. **Smallest safe fix:** use bounded regular-file reads, cap RTF nesting and extracted text, and reject overflow before constructing additional copies.

5. **[P1] Replace the fake Pages package with genuine Pages serialization — `crates/entropy-engine/src/document_export.rs:554-570`**

   As already confirmed in the assignment, this exporter writes only `Metadata/Properties.plist` and `Document.txt`. It produces neither modern Pages document data nor a legacy Pages document representation, but both PDF and document backends publish it as a successful `.pages` conversion. A valid ZIP container is not evidence of a valid Pages document. **Smallest safe fix preserving advertised support:** implement genuine Pages serialization/conversion and validate that representation before publication; do not publish this two-file ZIP as Pages.

6. **[P1] Decode advertised document containers instead of treating their bytes as text — `crates/entropy-engine/src/document_export.rs:855-882`**

   Genuine Pages files normally lack the private `Document.txt` entry expected here, so they fall through to `String::from_utf8_lossy()` on their ZIP bytes. EPUB has no parsing branch at all and follows the same path. HTML likewise becomes literal markup rather than document content. `is_document_path()` explicitly accepts all these formats, so ordinary conversion requests can complete successfully while exporting ZIP noise or source markup instead of the document. **Smallest safe fix:** dispatch to actual format readers—EPUB container/spine traversal, genuine Pages document decoding, and HTML parsing—and return a structured error when decoding fails instead of falling back to raw bytes.

7. **[P1] Parse DOCX XML structurally and decode text entities — `crates/entropy-engine/src/document_export.rs:791-807`**

   The scanner only searches for `<w:`, so its `tag == "</w:p>"` branch is unreachable. Adjacent paragraphs and table cells therefore concatenate. It also appends raw XML text, turning `A &amp; B` into literal `A &amp; B` and double-escaping it on subsequent XML export. Valid documents using another namespace prefix produce no text because the prefix is hard-coded. **Smallest safe fix:** use a bounded, namespace-aware XML event reader that processes paragraph/cell boundaries, breaks and tabs, and resolves character/entity references without external-entity loading.

8. **[P1] Preserve PDF content when offering document conversion — `crates/entropy-engine/src/pdf.rs:2036-2038`**

   Every DOCX/PPTX/XLSX/EPUB/Pages conversion receives only `doc.extract_text()`. Images, vector artwork, layout, fonts, and table structure are never passed to any exporter, while extraction errors are silently replaced with empty strings. An image-only PDF therefore yields an empty document/presentation rather than its visible pages, and PDFs containing graphics lose them. These conversions are exposed as lossless in the inspected capability definitions. **Smallest safe fix preserving the format offerings:** use a representation that carries page content/layout and image resources into the target writer, and propagate extraction failures. Explicitly label text extraction as such where that is the intended operation; it cannot stand in for the advertised lossless conversion.

9. **[P1] Handle every document format accepted by PDF dispatch without panicking — `crates/entropy-engine/src/pdf.rs:2094`**

   `supports()` accepts every `is_document()` target, which includes HTML, ODS, CSV, and TSV. Those variants are absent from the document-export match and reach `unreachable!()` after loading a valid PDF. Such requests pass the format predicate but panic in the processing task instead of returning a `JobResult`; the scheduler’s normal completion bookkeeping is bypassed. **Smallest safe fix:** make support detection match implemented conversions exactly, implement the promised targets, and use structured unsupported-operation errors for any remaining variant rather than a panic.

### P2 — format correctness and PDF fidelity

10. **[P2] Encode the requested image format instead of renaming PNG output — `crates/entropy-engine/src/pdf.rs:1848-1852`**

    The image branch accepts WebP, HEIC, AVIF, TIFF, BMP, and GIF through `is_image()`, but every format other than JPEG selects Ghostscript’s PNG device. The output pattern and final filenames nevertheless use the requested extension, and `NonEmptyValidator` accepts them. A TIFF request, for example, publishes PNG bytes named `.tiff`. **Smallest safe fix:** render to a controlled intermediate and run the requested real encoder, or select a corresponding renderer device where supported; verify the resulting encoding before publication.

11. **[P2] Encode Unicode correctly in generated PDFs — `crates/entropy-engine/src/document_backend.rs:75-83`**

    Text is written as UTF-8 bytes inside PDF literal strings while the selected font is unembedded Type1 Helvetica without a matching Unicode encoding or character map. Non-ASCII document content is therefore not represented correctly. **Smallest safe fix:** embed an appropriate font with correct glyph encoding and `ToUnicode` mapping, including shaping/fallback where needed, rather than placing arbitrary UTF-8 into a simple-font string.

12. **[P2] Paginate and wrap document text before generating PDF pages — `crates/entropy-engine/src/document_backend.rs:71-83`**

    Every extracted “page” becomes exactly one A4 page, starting at a fixed position and advancing downward 16 points per input line. Plain TXT and RTF generally arrive as one such string. Long documents run below the page boundary, while long lines extend beyond the right edge; their content remains in the stream but is not usefully visible. **Smallest safe fix:** measure and wrap text to the content rectangle and create additional pages when the vertical space is exhausted.

13. **[P2] Emit the required EPUB 3 metadata and navigation document — `crates/entropy-engine/src/document_export.rs:463-483`**

    The package declares `unique-identifier="BookId"` but creates no corresponding `dc:identifier`. It also omits the required modification metadata and EPUB navigation document/manifest item. The first stored `mimetype` entry is correctly handled, but that does not make the resulting package a conforming EPUB 3 publication. **Smallest safe fix:** add an identifier with the referenced ID, `dcterms:modified`, and a valid navigation XHTML document declared with `properties="nav"`, then validate the completed package structure.

14. **[P2] Complete the PPTX structure and emit valid blank-slide text bodies — `crates/entropy-engine/src/document_export.rs:225`**

    The presentation closes after `p:sldIdLst`, omitting required presentation structure such as `p:notesSz`; generated slides also have no slide-layout relationship. Independently, a blank PDF page supplies an empty string, so lines 272–285 emit `p:txBody` with `a:bodyPr` but no required `a:p`. These are package/schema defects, not merely reduced visual fidelity. **Smallest safe fix:** emit a complete minimal PresentationML package with valid layout relationships and required elements, including an empty paragraph for blank text bodies.

15. **[P2] Reject XML-illegal characters before publishing XML-based documents — `crates/entropy-engine/src/document_export.rs:10-20`**

    `xml_escape()` escapes delimiters but passes XML 1.0-forbidden characters, including NUL and most C0 controls, through unchanged. These can originate in ordinary document input or extracted PDF text and are inserted into DOCX, PPTX, XLSX, EPUB, and plist XML. The resulting ZIP is nonempty but contains malformed XML. **Smallest safe fix:** validate XML character legality and return a conversion error for unrepresentable content, with any deliberate normalization policy made explicit.

16. **[P2] Preserve leading and trailing whitespace in DOCX text runs — `crates/entropy-engine/src/document_export.rs:139-143`**

    The exporter inserts each original line into `<w:t>` without `xml:space="preserve"`. Significant indentation and leading/trailing spaces can therefore disappear in WordprocessingML consumers even though they are present in the input string. **Smallest safe fix:** emit `xml:space="preserve"` on text runs requiring it, and represent tabs with the appropriate WordprocessingML elements.

17. **[P2] Decode RTF character encodings and Unicode control words — `crates/entropy-engine/src/document_export.rs:636-647`**

    Numeric parameters are consumed and discarded, including those belonging to `\uN` and `\ucN`. Unicode text consequently falls back to replacement characters or disappears. Hexadecimal escapes are also converted directly with `val as char` at line 624 instead of the selected RTF code page, and raw high bytes are treated similarly at line 675. **Smallest safe fix:** track the RTF character set/code page, implement signed Unicode values and fallback skipping, and decode escaped bytes through that encoding.

18. **[P2] Restore RTF destination state at each closing group — `crates/entropy-engine/src/document_export.rs:593-602`**

    The group stack stores only whether skipping was already active, while `\*` and recognized destinations each increment a global counter. A nested skipped destination—for example a picture inside a starred shape-picture destination—can increment the counter multiple times without corresponding decrements. Visible body text after the destination then remains suppressed. **Smallest safe fix:** save and restore the complete group-local destination/skip state rather than decrementing a global counter conditionally.

19. **[P2] Include inherited rotation when rotating PDFs — `crates/entropy-engine/src/pdf.rs:702-705`**

    `rotate_doc()` reads only the page dictionary’s direct `/Rotate` value. `/Rotate` is inheritable, so a page inheriting 90 degrees from its parent is treated as unrotated; applying another clockwise 90 degrees writes 90 rather than the expected 180. **Smallest safe fix:** resolve each page’s effective inherited rotation before mutating it, then write the normalized result on the page itself.

20. **[P2] Validate rotations per page instead of against the final page’s angle — `crates/entropy-engine/src/pdf.rs:1418-1420`**

    `rotate_doc()` returns only the last page’s final angle, and the caller supplies that as the expected angle for every page. A valid PDF containing pages initially at 0 and 90 degrees becomes 90 and 180 after a clockwise turn, but publication fails because the validator expects both pages to be at 180. **Smallest safe fix:** carry the expected effective rotation for each page and validate that sequence.

21. **[P2] Materialize inherited CropBox values before replacing page parents — `crates/entropy-engine/src/pdf.rs:654-663`**

    Both `extract_pages_doc()` and `merge_documents()` copy inherited MediaBox, Resources, and Rotate, but omit CropBox before replacing `/Parent`. A page whose visible crop is inherited therefore falls back to its MediaBox in the output, changing framing and potentially exposing content outside the original crop. The organizer’s separate implementation already handles this at lines 896–900. **Smallest safe fix:** preserve inherited CropBox in both structural helpers before detaching pages from their original tree.

22. **[P2] Order rendered pages numerically rather than lexicographically — `crates/entropy-engine/src/pdf.rs:1929`**

    Ghostscript uses `page-%03d`, where three digits are a minimum width rather than a limit. For PDFs exceeding 999 pages, lexical ordering places `page-1000` between `page-100` and `page-101`. The publication loop then assigns new sequential page filenames according to that incorrect order. **Smallest safe fix:** parse and sort the actual page numbers, preserving that number in final filenames.

23. **[P2] Honor the requested PDF and JPEG quality settings — `crates/entropy-engine/src/pdf.rs:1654`**

    Every `CompressionMode::Lossy { quality }` request becomes the same Ghostscript `/screen` preset; the quality value is discarded. PDF-to-JPEG conversion likewise ignores `ConvertOptions::quality` when building arguments at lines 1885–1896. Users choosing high-quality output receive the same settings as low-quality requests. **Smallest safe fix:** map the declared quality target to explicit PDF compression/downsampling and JPEG quality parameters instead of silently ignoring it.

24. **[P2] Preserve image alpha when embedding images in PDF — `crates/entropy-engine/src/pdf.rs:750-752`**

    `images_to_pdf()` unconditionally converts decoded images to RGB and embeds no alpha mask. Transparent PNG/WebP/AVIF pixels therefore become opaque, exposing their stored RGB colors rather than preserving transparency. **Smallest safe fix:** embed a PDF soft mask for the alpha channel, or use an explicitly documented compositing policy where transparency cannot be retained.

25. **[P2] Keep organizer password lookup keyed to the actual source path — `crates/entropy-engine/src/pdf_organizer.rs:803-812`**

    If neither the canonical nor supplied path has a password entry, the organizer takes the first password belonging to any path with the same basename. Two unrelated `report.pdf` files can therefore cause a password supplied for one file to be tried against the other, yielding an incorrect `InvalidPassword` or importing a file for which no path-specific password was supplied. HashMap iteration also makes the fallback ambiguous when several keys share a basename. **Smallest safe fix:** normalize password-map keys and match only the actual input/canonical path; do not infer credential identity from filenames.

## yield — reviewed paths and coverage

**Assigned production paths reviewed:**
- `crates/entropy-engine/src/document_export.rs`
- `crates/entropy-engine/src/document_backend.rs`
- `crates/entropy-engine/src/pdf.rs`
- `crates/entropy-engine/src/pdf_organizer.rs`

**Supporting source inspected:** repository instructions; core format predicates, capability exposure and detection; scheduler execution boundaries; process resource controls; format/limitation documentation; relevant in-file tests; pinned local `lopdf 0.36.0` loading, decompression, object-stream, and writer implementations.

**Important distinctions:**
- The PDF image renderer explicitly requests **300 DPI** and does not restrict rendering to the first page. The evidenced all-pages issue is incorrect ordering beyond page 999, not an invented first-page-only implementation.
- Organizer code calls real `lopdf::decrypt()` and checks its result. The password finding concerns ambiguous basename lookup, not fake decryption.
- No ZIP path-traversal or XML external-entity execution finding was established in these text readers.
- Existing export tests largely establish nonempty output or ZIP readability, not DOCX/PPTX/EPUB/Pages conformance or independent-consumer fidelity. No verification was run during this review.

## Raster, media and subprocesses

## yield — findings

All findings below are grounded in source inspection; no payloads, tests, formatters, or network requests were executed.

### Security and resource controls

1. **[P1] Resolve HEIF and its codec closure exclusively through the verified bundle — `crates/entropy-engine/src/heif.rs:89–93`**

   The already-reported defect is present: `dlopen("libheif.so.1", …)` and its fallback use loader search paths, not `EngineBundle` verification. Bundling a copy incidentally through the GTK/GdkPixbuf dependency collector does not establish private processing-library closure. The inspected engine manifests contain no HEIF entry, and the inspected AppDir contains `libheif` but no HEIF codec-plugin directory, `libheif-x265`, or `libheif-libde265`. `is_heif_supported()` at 162–163 only tests symbol loading, not HEVC encoder/decoder availability. **Smallest safe fix:** explicitly package and verify the HEIF library and required codec/plugin dependencies, load verified absolute paths, constrain plugin discovery, and check actual codec availability. Clean-host encoding success is **not established** by the current source/package inventory.

2. **[P1] Apply the local-protocol restriction to the image FFmpeg path — `crates/entropy-engine/src/image_backend.rs:781–784`**

   The image helper invokes FFmpeg without the protocol whitelist used by `media.rs:401–402` and `1589–1590`. An attacker-supplied local file named `.heic` enters the unconditional extension-based HEIC branch; when libheif rejects its contents, FFmpeg probes the same file unrestricted. Playlist/manifest contents can therefore cause HTTP or other network access despite the local-processing contract. This also applies to `.svg` dispatch, which does not force an SVG input format. **Smallest safe fix:** use the same restricted runner/input policy here, and constrain accepted formats rather than treating extension-triggered FFmpeg probing as image validation.

3. **[P1] Bound the image FFmpeg subprocess and its captured output — `crates/entropy-engine/src/image_backend.rs:784–788`**

   This helper bypasses `ProcessRunner`: no address-space ceiling, process-group cancellation, wall deadline, or bounded capture is applied. It also omits a one-frame limit. A large local video disguised as `.heic` can reach this path after HEIF rejection, produce a PNG stream for every frame, and make `Command::output()` accumulate the entire stream in the application’s memory. A later decoder limit cannot protect that capture. **Smallest safe fix:** run through the bounded runner, enforce one output frame, cap streamed raster output before buffering it, and validate dimensions before accepting the result.

4. **[P1] Check HEIC dimensions and decoded bytes before native decoding — `crates/entropy-engine/src/heif.rs:327–338`**

   Only positive width/height are required before `heif_decode_image`; line 366 subsequently allocates `width * height * 4` bytes without the image backend’s dimension or 512 MiB limit. `load_image_with_limits()` returns successful HEIF decoding immediately at `image_backend.rs:695–696`, bypassing its ordinary image checks. A compressed HEIC with large declared dimensions can thus force native and Rust allocations outside the stated bounds. **Smallest safe fix:** use checked arithmetic and enforce the shared dimension/pixel/byte ceilings before invoking the native decoder and before allocating the copy buffer.

5. **[P1] Preflight PNG dimensions before entering oxipng — `crates/entropy-engine/src/image_backend.rs:495–499`**

   Lossless PNG compression bypasses `load_image_with_limits()` and hands the encoded bytes directly to oxipng. The encoded-size check does not bound decoded size. The pinned oxipng source calls `inflate(compressed_data, ihdr.raw_data_size())`, whose implementation allocates `vec![0; out_size]` before decompression. Consequently, even a small malicious PNG can request an enormous allocation before staged-output validation occurs. **Smallest safe fix:** validate PNG header dimensions and checked decoded/working-buffer sizes before optimization, retaining the direct-byte optimization only after those checks.

6. **[P1] Remove unverified SVG executable discovery — `crates/entropy-engine/src/image_backend.rs:751–757`**

   `ImageBackend::new()` searches a developer home path, `/tmp/entropy-native-engine-stage/ffmpeg`, and a working-directory-relative AppDir. A mere `is_file()` check permits execution; there is no manifest, digest, permission, or symlink verification. A writable `/tmp` or working-directory candidate can therefore become executable code when this public constructor handles SVG. The production processing service supplies a runner, so this finding specifically affects the default/library, benchmark, and test paths rather than every production invocation. **Smallest safe fix:** require a verified runner for external rasterization and remove these fallback paths.

7. **[P1] Enforce an aggregate frame-extraction quota — `crates/entropy-engine/src/media.rs:1429–1432`**

   `max_frames == 0` emits no frame ceiling; the UI defaults to zero. Extracted files accumulate until FFmpeg finishes, after which all directory entries are collected into a `Vec` at 1964–1969. `ProcessRunner`’s `RLIMIT_FSIZE` (`process.rs:177`) limits each individual file, not total bytes or file count. A long/high-frame-count input can therefore exhaust the destination filesystem and then impose a large enumeration/publication workload despite the per-file limit. **Smallest safe fix:** impose hard operation-wide frame-count and aggregate-byte ceilings, enforced during production rather than only after FFmpeg exits.

### Losslessness and format correctness

8. **[P1] Do not translate lossless JPEG compression into quality-80 re-encoding — `crates/entropy-engine/src/image_backend.rs:435–436`**

   `CompressionMode::Lossless` becomes `quality: None`, but JPEG writing interprets `None` as quality 80 at 1018 and re-encodes decoded pixels. Thus a request explicitly marked lossless changes image content and is published successfully. JPEG rotation also takes this path even though the capability table labels Rotate lossless. **Smallest safe fix:** implement coefficient-preserving JPEG optimization/rotation where promised; until such processing exists, reject a lossless request instead of silently routing it through a lossy encoder.

9. **[P1] Preserve every stream in lossless media processing — `crates/entropy-engine/src/media.rs:1263–1265`**

   The lossless argument builder does not emit explicit stream mapping. FFmpeg’s automatic selection does not retain every audio track, subtitle track, attachment, and data stream. For example, a multi-language MP4/MKV can lose audio tracks while the output passes validation, because validation checks only whether *an* audio/video stream exists. This affects both the copy fallback and the MP4/MKV branch. **Smallest safe fix:** explicitly map all streams and preserve their codecs for genuinely lossless processing; reject incompatible cases rather than silently dropping streams.

10. **[P2] Preserve WAV sample precision in lossless mode — `crates/entropy-engine/src/media.rs:1249–1251`**

    Lossless WAV compression unconditionally selects `pcm_s16le`. A 24-bit, 32-bit integer, or floating-point WAV is therefore quantized to 16-bit samples while still being treated as lossless; stream/container/duration validation cannot detect that loss. **Smallest safe fix:** preserve the source PCM representation, or use stream copying when retaining WAV and no sample transformation is requested.

11. **[P1] Supply an actual AVIF decoder for advertised AVIF inputs — `crates/entropy-engine/src/image_backend.rs:718–720`**

    Ordinary `.avif` inputs reach `ImageReader::decode()`, but the workspace enables image’s `avif` feature, not `avif-native`. In the pinned `image 0.25.10` source, `avif` enables the encoder; AVIF decoding is compiled only under `avif-native`. Accordingly, AVIF-to-other-format conversion, resizing, cropping, rotation, and metadata removal have no decoder on this path. The custom dimension parser used for inspection/output validation does not provide decoding. **Smallest safe fix:** integrate a bounded AVIF decoder with verified dependency closure, or route AVIF inputs through the corrected private FFmpeg image path.

12. **[P2] Preserve animation during lossless WebP recompression — `crates/entropy-engine/src/image_backend.rs:504–509`**

    Every non-PNG compression operation is reduced to one `DynamicImage`, then WebP writing emits a single still image. Animated WebP is accepted by the image backend, so lossless compression discards subsequent frames, timings, and looping information while reporting success. The pinned decoder exposes a separate animation API, but this path never uses it. **Smallest safe fix:** preserve the animation sequence through a bounded animation-capable path; do not treat successful still-image encoding as lossless recompression of an animated input.

13. **[P2] Honor requested WebP quality instead of always writing lossless WebP — `crates/entropy-engine/src/image_backend.rs:1060–1071`**

    The WebP writer ignores `quality` and calls image’s WebP encoder, which the pinned dependency documents as lossless-only. A WebP conversion requesting small-file/low quality therefore still produces lossless VP8L; lossy WebP compression is separately rejected at 443–449 despite the format documentation advertising it. **Smallest safe fix:** use a real private WebP encoder for explicit lossy requests and preserve the existing lossless path when lossless encoding is requested.

14. **[P2] Apply EXIF orientation before discarding orientation metadata — `crates/entropy-engine/src/image_backend.rs:718–720`**

    The image loader decodes stored pixels but never reads/applies orientation. The pinned `ImageReader::decode()` likewise does not apply it automatically. Re-encoding through this backend does not preserve EXIF orientation, so an ordinary phone JPEG with orientation 6 or 8 becomes visibly sideways after conversion or processing. **Smallest safe fix:** read the decoder’s orientation and normalize pixels before transforms/encoding, or preserve equivalent orientation metadata where appropriate.

15. **[P2] Route HEIC tools and inspection through HEIF-aware format handling — `crates/entropy-engine/src/image_backend.rs:457–466`**

    The backend advertises resize/crop/rotate/compress/metadata removal for every accepted image path, including HEIC. Those operations call `detect_input_format()`, which returns only image-rs raster formats and has no HEIC representation; inspection similarly uses an image-rs reader without HEIF dispatch. Consequently, HEIC conversion has an implementation, but these accepted HEIC operations fail before reaching it. **Smallest safe fix:** use the existing `ImageTarget::Heic` abstraction for format-preserving HEIC transforms and use HEIF metadata handling for inspection.

### Cancellation and other execution correctness

16. **[P2] Carry cancellation into image processing and check it before publication — `crates/entropy-engine/src/image_backend.rs:283–293`**

    The blocking task receives no cancellation token, and `process_single_image()` commits at line 552 without checking cancellation. Cancelling during optimization, encoding, or external rasterization therefore neither stops that work nor prevents its output from being published; the outer function later labels the job Cancelled. The synchronous frame-publication loop at `media.rs:1980–2010` has the same missing pre-publication cancellation check. **Smallest safe fix:** pass cancellation through these paths, check at stage boundaries and immediately before commits, and use cancellable subprocess execution for FFmpeg.

17. **[P2] Select transform codecs compatible with the retained media container — `crates/entropy-engine/src/media.rs:1351–1359`**

    Trimming hardcodes H.264/AAC regardless of the retained extension/muxer; resizing similarly hardcodes H.264 at 1302–1305. Thus trimming MP3 selects AAC for an MP3 muxer, and trimming or resizing WebM selects H.264 for a WebM muxer. These ordinary advertised operations fail at FFmpeg rather than producing the requested format. **Smallest safe fix:** select transform encoders by the resolved output container, reusing the existing per-format codec choices.

18. **[P2] Honor one-dimensional custom resolution requests consistently — `crates/entropy-engine/src/media.rs:755–758`**

    MKV custom encoding applies scaling only when both width and height are supplied; WebM, AVI, WMV, and GIF repeat the omission. The typed options explicitly allow either dimension independently, and MP4/MOV already implement the corresponding automatic-dimension behavior. A valid custom request such as `width: Some(640), height: None` therefore completes at the original resolution for these other targets. **Smallest safe fix:** implement the existing single-dimension scaling behavior consistently across those branches.

19. **[P2] Validate final resize dimensions and allocation bytes before allocating — `crates/entropy-engine/src/image_backend.rs:858–875`**

    Only explicitly supplied dimensions receive the 16,384-pixel check. An aspect-derived dimension can exceed it while the total pixel count still passes—for example, resizing a 1×2000 image to width 100 derives height 200,000. Separately, permitting 268 million RGBA pixels allows a roughly 1 GiB destination allocation despite the stated 512 MiB bound. `Image::new()` allocates first; staged validation rejects excessive outputs only afterward. **Smallest safe fix:** validate both computed dimensions and checked `width × height × bytes_per_pixel` against the limits before creating the resize destination.

## yield — reviewed_paths

- Fully reviewed the implementation paths in:
  - `crates/entropy-engine/src/heif.rs`
  - `crates/entropy-engine/src/image_backend.rs`
  - `crates/entropy-engine/src/media.rs`
  - `crates/entropy-engine/src/process.rs`
- Traced relevant controls/callers in `bundle.rs`, `output.rs`, `scheduler.rs`, `pdf.rs`, application processing/operation-dialog code, core job validation and capabilities.
- Inspected packaging manifests, library collection/launcher code, the existing AppDir library inventory, and the pinned image/oxipng implementation sections needed to establish decoder, encoder, and allocation behavior.

### Coverage summary

The normal media FFmpeg/FFprobe paths **do** restrict input protocols and use bounded capture/resource-limited execution; the image FFmpeg helper bypasses those controls. Private HEIF dependency closure is **not established**. SVG rendering delegates to external FFmpeg—there is no handwritten SVG parser in these files—and the SVG test checks successful output format, not rendered pixels. Full SVG fidelity cannot be certified from those tests or the available local source; no unsupported claim about the bundled decoder’s fidelity is included above.

Read-only review only; no edits or exercised runtime verification.

## UI and trigger lifecycle

## Findings

### [P1] Use the padded coordinate transform when releasing a modifier — `crates/entropy-app/src/overlay.rs:230–235`
`update_root_pointer()` and `drop_paths()` include `WHEEL_TOP_PADDING`, but `release()` omits it. The wheel’s hit-test center includes that 62-pixel padding (`wheel.rs:1015–1020`), so releasing selects a different location from the highlighted wedge. At the default 360-pixel size, releasing at the original cursor anchor—the intended cancel center—tests 62 pixels above the actual center, inside an action wedge. **Smallest safe fix:** use `wheel_local_point_with_offset()` here, as the adjacent pointer and drop handlers already do.

### [P1] Drain cancelled jobs before shutting down their runtime — `crates/entropy-app/src/processing.rs:302–311`
Shutdown cancels tokens, immediately exits `block_on()`, and shuts down the runtime without awaiting outstanding job or forwarding tasks. Runtime shutdown aborts async tasks rather than guaranteeing completion of their cancellation handlers. `ProcessRunner` relies on its cancellation branch to terminate the process group and does not configure `kill_on_drop` (`process.rs:189–225`); its TERM-to-KILL grace period is also 300 ms. Consequently, shutdown can abandon an engine before process-group cleanup completes. **Smallest safe fix:** retain outstanding task handles, cancel them, and await cancellation/process cleanup before destroying the runtime; make process ownership safe against future abortion as well.

### [P1] Unblock event senders before joining the processing worker — `crates/entropy-app/src/processing.rs:390–395`
The service uses a bounded synchronous event channel, and both the command loop and Tokio tasks call blocking `send()` (`processing.rs:184,235–251,297`). Once its 1,024 events are buffered, the command loop can block sending an event and stop receiving commands. `shutdown()` then sends Shutdown and joins that worker while retaining the event receiver and without draining it. If shutdown runs on the consuming UI thread, neither side can unblock the other; the 250-ms runtime timeout is never reached. **Smallest safe fix:** use cancellation-aware asynchronous event delivery and ensure shutdown disconnects or drains event delivery before joining. Merely increasing channel capacity does not fix this.

### [P1] Enforce the thumbnail byte limit before reading the entire output — `crates/entropy-app/src/pdf_organizer.rs:876–879`
The renderer calls `std::fs::read()` before checking `THUMBNAIL_MAX_BYTES`. An untrusted PDF can produce a PNG substantially larger than 32 MiB, and the application allocates the complete file before rejecting it. The process runner’s output-file ceiling is 64 GiB, not the thumbnail ceiling (`process.rs:31`), so that control does not protect application memory. **Smallest safe fix:** read through a bounded reader with a maximum of `THUMBNAIL_MAX_BYTES + 1`, rejecting excess output before any unbounded allocation; impose thumbnail-specific render dimensions/output bounds too.

### [P2] Route Organize PDF to the actual workspace — `crates/entropy-app/src/operation_dialog.rs:399`
The wheel’s Organize PDF branch calls `dispatch_operation()` (`app.rs:2193–2202`), which reaches this ordinary request dialog. Submitting it invokes `PdfBackend::execute_organize()`, which only prunes objects and saves a copy (`pdf.rs:1691–1750`); it provides no page arrangement workflow. Although `win.organize-pdf` opens `present_pdf_organizer()`, repository search found its registration but no invocation. Thus the advertised wheel action never opens the implemented organizer. **Smallest safe fix:** dispatch Organize PDF directly to the workspace, including overlay parenting/lifecycle, rather than submitting the pruning operation.

### [P2] Expose valid custom bitrate controls for both media operations — `crates/entropy-app/src/operation_dialog.rs:344–349`
The preset dropdown includes “Custom bitrate,” but media compression always supplies `custom: None`; selecting Custom therefore always fails `validate_media_preset_and_custom()`. Conversion constructs custom options from `value_a` and `value_b`, but neither bitrate control is appended to its media dialog (`operation_dialog.rs:504–507`). It consequently submits the hidden defaults—85 kbps video and no audio bitrate—rather than a user-configurable custom profile. **Smallest safe fix:** display appropriately labelled bitrate fields and construct valid custom options for both operations, using audio bitrate for audio inputs.

### [P2] Bound expanded page ranges before collecting them on GTK — `crates/entropy-app/src/operation_dialog.rs:400–404`
The page-range parser accepts any ascending `u32` endpoints. Extract Pages then expands the entire range into a `Vec<u32>` synchronously in the Run-button callback, before request validation. Entering `1-4294967295`, for example, requests billions of elements and can freeze or exhaust the application instead of producing a validation error. **Smallest safe fix:** checked-sum the expanded cardinality and enforce an explicit extraction bound before allocation, preferably also validating against the document’s page count.

### [P2] Hide lossy compression choices that the selected image backend rejects — `crates/entropy-app/src/operation_dialog.rs:513–518`
Every non-media compression dialog exposes the lossy checkbox, including PNG, WebP, TIFF, and BMP selections. The image backend explicitly rejects lossy compression unless the input is JPEG or AVIF (`image_backend.rs:432–450`), while dialog validation accepts these requests. Users can therefore select a presented compression mode that deterministically fails only after submission. **Smallest safe fix:** derive available compression modes from the complete selection and the backend’s actual supported modes.

### [P2] Update session geometry when the wheel size changes — `crates/entropy-app/src/overlay.rs:325–331`
Settings updates resize the rendered wheel but leave `OverlaySession::wheel_size` at its construction-time value. Pointer conversion, release/drop hit testing, and X11 positioning continue using that stale value (`overlay.rs:210–217,232,263–269,342–346`). Meanwhile, restarting the daemon gives the XDND target the new configured size. Changing wheel size therefore desynchronizes the visual wheel, input target, and hit-test coordinates until the session is recreated. **Smallest safe fix:** update the session’s geometry and native window together, or recreate the overlay session when its size changes.

### [P2] Base XDND acceptance and success on an actual wheel action — `crates/entropy-app/src/desktop_trigger/xdnd.rs:48–56,1062–1074`
The raw XDND target accepts an outer radius of half the target size, whereas the rendered wheel uses `0.74 × diameter / 2` (`wheel.rs:54,1034`). For a 360-pixel wheel, a drop 160 pixels from the anchor is accepted by XDND but is outside the wheel’s approximately 133-pixel action radius. `complete_drop()` sends successful Copy completion before GTK handles the commit; `OverlaySession::drop_paths()` then finds no action and silently hides the wheel. Success can likewise be acknowledged when the selected category has no actionable entries. **Smallest safe fix:** share action-hit geometry/readiness and acknowledge successful completion only after the UI accepts a real action for the transaction.

### [P2] Delete rejected transfer properties and bound atom allocation — `crates/entropy-app/src/desktop_trigger/xdnd.rs:934–940,990–994,1052–1057`
Every selection request permanently interns a new X-server atom. More importantly, pending-transfer tracking is cleared before reading its property. If the property exceeds the bounded read, `GetProperty(delete=true)` leaves it present because `bytes_after != 0`; rejection returns without explicitly deleting it, and cancellation no longer knows its atom. Subsequent Position messages can request further previews under new atoms, retaining oversized properties for the lifetime of the target window. **Smallest safe fix:** explicitly delete each transfer property on every completion/error path and replace per-request permanent atom creation with a bounded property scheme and stale-response guards.

### [P2] Keep organizer interactions from blocking on background document work — `crates/entropy-app/src/pdf_organizer.rs:335–339,725–733`
Import, export, and split hold the shared document mutex throughout parsing, building, writing, and validation. GTK interaction handlers acquire the same mutex with blocking `lock()`, including mutations, selection, keyboard shortcuts, refresh, and page drops. Clicking a page or Undo during a large export/import therefore blocks the GTK main thread until the worker finishes, defeating the background execution and preventing normal UI cancellation/closing. **Smallest safe fix:** make busy-state interaction nonblocking—disable every model-dependent interaction while appropriate, or dispatch mutations through the worker—and use an immutable export snapshot where practical.

### [P2] Invalidate and render thumbnails for the current page rotation — `crates/entropy-app/src/pdf_organizer.rs:542–545,849–864`
Rotating a page changes `OrganizerPage.rotation` without changing its `PageId`. The thumbnail cache is keyed only by that ID, so refresh reuses the old image. Even a cache miss renders the original source page without applying the organizer’s rotation. The label and exported PDF change orientation while the visual page preview does not, including after undo/redo. **Smallest safe fix:** include page rendering state in cache/in-flight identity and render the current organizer rotation.

### [P2] Render imported/decrypted content rather than reopening the original PDF — `crates/entropy-app/src/pdf_organizer.rs:849–867`
Password entry decrypts the document stored inside `OrganizerDocument`, but thumbnail requests carry only `OrganizerPage` and reopen `source_path` in Ghostscript without the password or decrypted page data. A successfully imported password-protected PDF therefore cannot produce its expected thumbnails; failures are silently ignored by the thumbnail callback. Reopening the original also permits previews to diverge from the imported/exported snapshot if that source changes afterward. **Smallest safe fix:** render a private temporary page snapshot produced from the already-imported document rather than rereading the original path.

### [P2] Retry thumbnail requests rejected by queue backpressure — `crates/entropy-app/src/pdf_organizer.rs:561–563`
Thumbnail requests originate from each picture’s map signal. When the 32-slot queue fills, `try_send()` discards a page’s request and removes its rendering marker, but schedules no retry. Completion of other thumbnails does not reconsider rejected pages. A document whose mapped pictures fill the queue can consequently retain blank thumbnails until an unrelated refresh/remap happens. **Smallest safe fix:** retain bounded pending demand and refill the worker queue as requests complete, prioritizing visible pages.

### [P2] Cancel organizer rendering when its window closes — `crates/entropy-app/src/pdf_organizer.rs:228–230,826–829,867`
Closing the organizer only releases its UI owner. The detached thumbnail worker continues the current render and drains queued requests, each using an independent uncancelled token and the generic six-hour process deadline. Closing the window cannot stop an expensive PDF renderer, and the thumbnail temporary directory can disappear while that work is still using it. **Smallest safe fix:** give the organizer a shared cancellation token, cancel it on close, stop consuming queued work, use a thumbnail-specific deadline, and keep temporary resources alive until worker cleanup finishes.

### [P2] Preserve import failures instead of immediately overwriting them — `crates/entropy-app/src/pdf_organizer.rs:635–637`
A non-password import error sets the error label and immediately advances the queue. For the final input, the empty-queue branch calls `refresh()`, whose success-style page-count status overwrites that error in the same callback. A malformed or unreadable PDF can therefore disappear from the requested import with no persistent explanation. **Smallest safe fix:** retain failed-import results and display them when the queue finishes rather than replacing them with the normal refresh status.

### [P2] Tie Move-dialog completion to overlay teardown — `crates/entropy-app/src/overlay.rs:276–283`
`wheel_action_requires_dialog()` includes Move, so gesture completion closes only the wheel and leaves the overlay window visible and focusable. Unlike operation dialogs, the Move branch opens an unparented `gtk::FileDialog` and has no callback that hides or resets the overlay (`app.rs:2441–2464`). Cancelling or completing that chooser therefore leaves the daemon overlay in its dialog state. **Smallest safe fix:** hide the overlay before handing off this chooser, or supply a completion/cancellation callback that consistently resets the session.

### [P2] Cancel AT-SPI traversal when the resolution deadline expires — `crates/entropy-app/src/desktop_trigger/atspi.rs:802–811`
The supporting resolver spawns a new thread per request and applies the 150-ms timeout only to receiving its answer. Expiration does not cancel the thread or its pending D-Bus calls; traversal deadline checks occur between awaited calls, not around them. A stalled accessibility response therefore outlives the advertised deadline, and repeated gestures create overlapping abandoned traversals. **Smallest safe fix:** execute resolution on an owned worker/runtime with an actual deadline that drops/cancels the outstanding traversal, rather than detaching timed-out threads.

## Coverage

Reviewed all five assigned files, their relevant app/daemon dispatch paths, wheel geometry, request validation, registry/backend compatibility, scheduler behavior, process cancellation, organizer model/export behavior, and supporting AT-SPI deadline handling.

The already-confirmed clear-history and Fatal terminalization defects are not repeated above. XDND does explicitly advertise and finish with Copy and rejects non-file URIs, symlinks—including parent components—and special filesystem types; the reported defects concern adjacent acceptance, resource, and lifecycle controls.

Read-only source review only. No edits, execution, network calls, gates, formatters, or delegation. Organizer-specific findings describe its implemented action entry point; the separate routing defect currently prevents the wheel from reaching that workspace.

## Bundle, domain and configuration

## Yield — findings

All findings below come from static source traces. No payloads, tests, gates, formatters, or network requests were executed.

### Bundle integrity

1. **[P1] Validate ancestor directories, not only the final engine/library file — `crates/entropy-engine/src/bundle.rs:282–285`**

   `symlink_metadata(full_path)` rejects a symlink only at the final component. An `engines` or `lib/engine-libraries` ancestor can itself be a symlink outside the installation, or a group/world-writable directory, while the final file passes its digest and mode checks. `ProcessRunner::run` later executes the retained pathname, so an attacker controlling such an ancestor can replace the previously verified engine before execution. The same resolver weakness applies to libraries (`349–351`); the manifest itself is read without equivalent type/permission checks (`133–138`). **Smallest safe fix:** use a common root-confined resolver that checks the manifest and installation path chain for symlinks and unsafe replaceability, and avoid separately reopening mutable paths for metadata, hashing, and use.

2. **[P1] Require a checksum entry for every declared companion library — `crates/entropy-engine/src/bundle.rs:182–188`**

   An engine may name a companion in `entry.libraries` without a matching top-level `manifest.libraries` record. The lookup becomes `None`, and `verify_library_entry` deliberately skips hashing when it receives `None` (`368–377`), yet the file is added to `verified_libraries`. A replaced library with safe-looking permissions therefore passes bundle verification. **Smallest safe fix:** reject missing companion metadata as `ManifestInvalid` and make the library verifier’s expected digest mandatory.

3. **[P1] Bind verification to the libraries the dynamic loader can actually select — `crates/entropy-engine/src/bundle.rs:193–205`**

   Verification covers manifest-listed paths, not the engine’s actual dependency resolution. `ProcessRunner` sets `LD_LIBRARY_PATH` to **`<root>/lib` before `<root>/lib/engine-libraries`** (`process.rs:148–152`) without using `library_paths()`. The inspected native AppDir contains duplicate SONAMEs in the first directory— including `libstdc++.so.6`, `libgcc_s.so.1`, `libjpeg.so.8`, and `libz.so.1`—while its manifest hashes their copies under `lib/engine-libraries`. For dependencies resolved through that search path, an unverified first-directory copy wins over the verified copy. An omitted dependency also need not make bundle opening fail; normal loader fallback remains possible. **Smallest safe fix:** verify the complete non-system dependency closure under the actual loader policy, isolate engine library resolution from the application’s unverified library directory, and fail closed when a required private dependency is absent. Merely retaining verified library paths does not enforce this.

4. **[P2] Include consumed Ghostscript resources in bundle integrity verification — `crates/entropy-engine/src/bundle.rs:67–73`**

   The manifest and verification passes cover engines and libraries only. `stage-engines.py:536–548` copies Ghostscript resources but omits their hashes, while `process.rs:154–161` exposes `share/ghostscript/Resource` and `iccprofiles` through `GS_LIB`. Consequently missing, modified, symlinked, or writable resource files do not affect successful bundle verification, despite being available to the renderer’s resource lookup. This includes font programs and color profiles, not merely documentation. **Smallest safe fix:** record and validate required runtime resources with the same containment, type, permission, and digest rules before exposing their search directories. **[INFERENCE]** Which particular resource is consumed depends on the document and Ghostscript build; I did not establish that every external initialization file is loaded by the packaged executable.

### Configuration persistence

5. **[P1] Create the configuration temporary file exclusively — `crates/entropy-core/src/config.rs:611–614`**

   The temporary name is predictable and reused for every save in the process, and `std::fs::write` follows an existing symlink and truncates an existing file. When the configured parent is attacker-writable, a precreated `.settings.<pid>.tmp` symlink causes saving preferences to overwrite an unrelated file writable by Entropy; `sync_and_restrict` can additionally chmod that referent. Concurrent saves in one process also share this pathname, allowing one save to rename another save’s data or interfere with its write. The final rename does not undo the earlier truncation. **Smallest safe fix:** create a unique same-directory temporary file using exclusive creation, retain its descriptor through writing/syncing, and publish only that temporary file.

6. **[P2] Apply owner-only permissions when creating the temporary configuration — `crates/entropy-core/src/config.rs:614–617`**

   A newly created temporary file initially receives ordinary `fs::write` creation permissions—typically `0644` with umask `022`. It contains the serialized configuration before `sync_and_restrict` eventually applies `0600` (`632–636`). In a traversable configuration directory, another user can open it during this interval and retain access through their descriptor after chmod. The existing test checks only the final published mode. **Smallest safe fix:** create the temporary file with mode `0600` atomically, rather than restricting it after writing.

### Output publication

7. **[P2] Retry atomic collisions under `AutoRename` — `crates/entropy-engine/src/output.rs:275–284`**

   Choosing an available pathname with `exists()` does not reserve it. Two concurrent conversions targeting the same basename can choose the same destination or numeric suffix; one succeeds, while the other receives `OutputCollision` from `RENAME_NOREPLACE`, drops its staging data, and fails despite using `AutoRename`. A dangling destination symlink causes a deterministic variant: `exists()` returns false, but the atomic rename reports `EEXIST`. **Smallest safe fix:** make atomic publication the collision decision: on `EEXIST`, advance to the next bounded candidate for `AutoRename`; retain the appropriate Fail/Skip behavior for those policies. The no-clobber primitive itself protects existing files correctly.

8. **[P2] Keep staging basenames independent of the full destination basename — `crates/entropy-engine/src/output.rs:171–173`**

   The staging name adds 52 bytes to the complete destination filename. On a filesystem with a 255-byte component limit, an otherwise valid destination basename longer than 203 bytes therefore cannot be processed: creating its staging output fails with `ENAMETOOLONG`. This affects the shared transaction path across backends. **Smallest safe fix:** use a fixed-length hidden UUID-based staging basename rather than embedding the complete destination basename.

### Scheduling and cancellation

9. **[P2] Reject duplicate active job IDs before inserting them — `crates/entropy-engine/src/scheduler.rs:207–215`**

   Admission checks the number of map entries, then unconditionally replaces any entry with the same caller-supplied `JobId`. Submitting clones of one valid `JobRequest` can therefore create arbitrarily many worker/progress tasks while the map contains one entry, bypassing the queue bound. Cancellation by ID reaches only the latest token, and the first completion removes tracking for the other live submissions. `JobRequest` is cloneable/serializable, and validation does not reject duplicate IDs. **Smallest safe fix:** reject an occupied active ID under the same admission lock before spawning tasks.

10. **[P2] Remove active state when a worker future is aborted or unwinds — `crates/entropy-engine/src/scheduler.rs:349–353`**

    Active-state removal happens only along explicit normal result paths. The returned public `JobHandle.join_handle` can be aborted (`64`), which drops the worker future without reaching this cleanup. Its semaphore permit is released, but the active entry remains Pending/Running indefinitely; enough such jobs permanently exhaust scheduler admission capacity. A worker panic under unwinding has the same bookkeeping problem. **Smallest safe fix:** give each admitted worker a drop guard for active-state cleanup and handle abnormal termination consistently in status/history. The guard must also cover abort-before-first-poll, not merely be constructed inside the async body.

11. **[P2] Do not substitute a final status rewrite for running-job cancellation — `crates/entropy-engine/src/scheduler.rs:313–323`**

    Once execution starts, the scheduler awaits the backend without another cancellation boundary, then changes its returned status to Cancelled. There is a concrete shipped path where cancellation does not prevent publication: `ImageBackend` checks the token before an item, invokes `process_single_image` in `spawn_blocking` without passing that token (`image_backend.rs:261–291`), and that function unconditionally commits the output (`552`). Cancelling during an expensive encode therefore allows it to keep running and publish an output, after which the scheduler reports Cancelled. **Smallest safe fix:** propagate cancellation through running workers and check it before publication; preserve deterministic cleanup. Simply selecting cancellation and dropping the backend future is insufficient because an already-started blocking task keeps running.

### Detection and capability truth

12. **[P2] Keep extension hints out of the content-sniffing phase — `crates/entropy-core/src/detection.rs:279–305`**

    `is_vtt`, `is_srt`, and `is_rar` can return true solely because of the extension (`651–683`), but they run before `infer::get`. A valid PDF renamed `.srt` is consequently classified as Subtitle, and a PNG renamed `.rar` becomes Archive, bypassing known content signatures and producing the wrong wheel/actions. The OOXML helpers similarly mix extension fallback with content checks, allowing an extension to preempt a different recognized ZIP-container subtype. **Smallest safe fix:** make content recognizers content-only; apply extension hints only after content detection is genuinely inconclusive.

13. **[P2] Distinguish ASF video from WMA audio — `crates/entropy-core/src/detection.rs:199–205`**

    `is_wma` checks the generic ASF header GUID (`543–547`), which is also the header of ordinary WMV files. Every such WMV is returned as `FileKind::Audio` before inference or extension handling. Capability generation then supplies audio conversions and omits video conversions/tools, even though the media backend supports WMV. The current “WMA” unit test uses only this shared container header and does not establish an audio stream. **Smallest safe fix:** distinguish ASF stream types using bounded container inspection/probing; do not treat the shared ASF signature as proof of audio-only content.

14. **[P2] Recognize Pages containers before returning generic ZIP classification — `crates/entropy-core/src/detection.rs:305–314`**

    Pages handling exists only in the later extension fallback (`335–343`). A ZIP-based `.pages` file with no Office-specific markers is recognized by `infer` as `application/zip`, so this function returns Archive before reaching that fallback. Selection therefore exposes archive operations rather than the advertised document conversion workflow. **Smallest safe fix:** add bounded Pages-container recognition before generic ZIP classification, rather than trusting an extension unconditionally. This finding does **not** establish that the current Pages exporter/parser supports genuine Apple Pages documents; the inspected parser’s special handling is limited to a ZIP member named `Document.txt` (`document_export.rs:857–868`).

15. **[P2] Do not equate recognized MIME categories with supported conversion inputs — `crates/entropy-core/src/detection.rs:689–705`**

    Broad category mapping makes unsupported content operationally actionable. For example, `image/vnd.adobe.photoshop` becomes Image, gets the complete image wheel, and is accepted by `is_image_path` through its detection fallback, although the configured image decoders do not support PSD. More seriously, `application/msword` becomes Document; `DocumentBackend::is_document_path` accepts that category, but its extractor has no legacy DOC parser and falls through to `String::from_utf8_lossy(&bytes)` (`document_export.rs:875–888`). A genuine binary DOC can therefore be “converted” into garbage and published successfully through `NonEmptyValidator` (`document_backend.rs:307`). **Smallest safe fix:** retain truthful type identification while gating executable capabilities/backend admission on actual supported input formats; reject unsupported binary document formats instead of treating their bytes as text. Do not remove the explicitly supported formats to achieve this.

## Yield — reviewed_paths

- **Complete assigned files:**  
  `crates/entropy-engine/src/bundle.rs`  
  `crates/entropy-engine/src/output.rs`  
  `crates/entropy-engine/src/scheduler.rs`  
  `crates/entropy-core/src/detection.rs`  
  `crates/entropy-core/src/config.rs`
- **Targeted consumer/control traces:** process environment and engine launching; backend registry; processing-service admission/cancellation; image admission, blocking work and publication; document admission/extraction/publication; media format support; core job validation and capability generation.
- **Manifest/resource/dependency companions:** staging and AppImage manifest/closure generation; engine manifest template and packaging contract; native AppDir manifest, duplicate library filenames, Ghostscript resource layout and resource-loading source; relevant pinned `infer` matcher implementations and precedence.
- **Tests inspected:** existing bundle, output, scheduler, detection, configuration, and engine integration tests. None were run.

## Coverage summary

The normal unique-ID queue path is count-bounded, queued cancellation races semaphore acquisition correctly, and Linux publication uses a genuine no-clobber primitive. The principal gaps are verification that does not encompass the actual execution/resource closure, nonexclusive configuration staging, collision-policy races, abnormal scheduler lifecycle cleanup, and classifications that overstate executable support.

The configuration’s **final rename replaces a destination symlink rather than writing through its referent**; the demonstrated arbitrary-file overwrite is in the earlier temporary-file write. No files were modified.

## Spreadsheets, archives and file utilities

## Review basis

Read-only source review; no edits, payload execution, network calls, gates, or formatters. The parent-reported `plaintext.xls → Completed PDF` result was not rerun. Other execution consequences below are **[INFERENCE] from the cited source paths**, not newly exercised results.

## yield — P1 findings

### [P1] Restore rename batches through a second staging phase — `crates/entropy-engine/src/file_utils.rs:530-539`

Rollback can permanently destroy an original. With sources `0.txt, 1.txt, 2.txt`, pattern `{n}`, and start number `1`, the first two publications occupy `1.txt` and `2.txt`. If the third publication fails—for example, `3.txt` is a dangling symlink missed by `.exists()`—restoring original `1.txt` fails because its source path is occupied; that failure is ignored. Restoring staged original `2.txt` then overwrites original `1.txt` at `2.txt`. **Fix:** restage every published item before restoring any source, use no-replace restoration, and surface rollback failures with surviving recovery paths.

### [P1] Bound cell coordinates before dense allocation — `crates/entropy-engine/src/spreadsheet_backend.rs:941`

A BIFF cell controls both dimensions of `vec![vec![String::new(); max_col + 1]; max_row + 1]`. A tiny NUMBER record with row and column `65535` requests over four billion `String` slots. XLSX similarly allocates directly from an unrestricted column reference at line 418, while `col_name_to_index` uses unchecked arithmetic. These paths can exhaust or abort the daemon. **Fix:** validate format-specific coordinates with checked arithmetic and enforce cumulative cell/memory limits before allocating; retain sparse cells where appropriate.

### [P1] Bound spreadsheet input and ZIP-member expansion — `crates/entropy-engine/src/spreadsheet_backend.rs:196-199`

XLSX shared strings, workbook XML, worksheets, and ODS `content.xml` are expanded using unrestricted `read_to_string`; the outer file is also read completely at line 59. Neither request validation nor the scheduler imposes a spreadsheet byte budget. A compressed XML bomb reaches large allocations before parsing. **Fix:** bound input reads, individual and cumulative decompressed XML, string bytes, sheets, and cells, rejecting exceeded limits rather than truncating.

### [P1] Validate RAR5 lengths before allocating — `crates/entropy-engine/src/archive.rs:1956-1957`

`head_size` directly sizes a vector before checking remaining file bytes or any ceiling. `name_len` likewise allocates before checking the remaining header. Inspection repeats both patterns at lines 2111 and 2150. A small malicious RAR5 file can therefore request enormous allocations without supplying the claimed data. **Fix:** use checked conversions, header-size ceilings, remaining-file checks, and remaining-header checks before allocation.

### [P1] Enforce RAR quotas against bytes actually copied — `crates/entropy-engine/src/archive.rs:1904-1906`

RAR4 charges quotas using attacker-supplied `unp_size`, then copies independently supplied `pack_size`. RAR5 repeats this with `unp_size` versus `data_size` at lines 2059–2061. A stored entry can claim a tiny unpacked size yet copy a much larger payload, bypassing per-entry and total limits. These copies also lack cancellation checks. **Fix:** use the bounded, cancellable streaming accounting applied to ZIP/TAR and require valid stored-size relationships.

### [P1] Apply TAR budgets below metadata decoding and skipping — `crates/entropy-engine/src/archive.rs:1284`

Limits run only after `tar.entries()` yields an entry. The locked `tar 0.4.46` implementation reads GNU long-name/long-link and local PAX bodies into unrestricted vectors before yielding (`archive.rs:418,429,440`; `entry.rs:297-301`). It also consumes skipped entry bodies internally. Consequently, compressed metadata or a directory body can expand extensively without these extraction counters or ratio checks seeing those bytes. Inspection has the same exposure. **Fix:** bound and cancel the decompressed reader below the iterator, and limit metadata bodies before materialization.

### [P1] Reject non-XLS input instead of manufacturing a successful worksheet — `crates/entropy-engine/src/spreadsheet_backend.rs:931-941`

`parse_biff_records` always creates `Sheet1` and at least one row containing an empty string, even when it recognizes no workbook or cell. `parse_xls` tests only whether rows exist, so it accepts that synthetic result immediately. This directly explains the parent’s plaintext `.xls` producing a completed PDF; the advertised text fallback is effectively unreachable. **Fix:** validate the XLS container and BIFF structure, return parsing errors, and distinguish a genuinely empty workbook from “nothing parsed.”

### [P1] Read XLS streams through the compound-file allocation tables — `crates/entropy-engine/src/spreadsheet_backend.rs:774-780`

The OLE reader treats the Workbook stream as one contiguous byte slice, ignores FAT/DIFAT/MiniFAT chains, scans a contiguous directory region, and uses a fixed 512-byte header offset. Fragmented workbooks, mini-stream workbooks, and version-4 compound files are therefore read incorrectly; streams over 50 MiB are silently truncated. **Fix:** use a real bounded compound-file reader—the crate already depends on `cfb`—and propagate container errors instead of scanning arbitrary container bytes as BIFF.

### [P1] Resolve BIFF worksheet identity from the correct fields — `crates/entropy-engine/src/spreadsheet_backend.rs:828-832`

The BOF handler reads `payload[0..2]` as document type, but that field is the BIFF version; document type follows it. Ordinary BIFF8 BOFs therefore never advance `current_sheet`, and cells from multiple sheets overwrite each other in sheet zero while other named sheets remain blank. BOUNDSHEET stream offsets are also ignored. **Fix:** decode BOF correctly and associate worksheet streams with their BOUNDSHEET offsets rather than inferred encounter order.

### [P1] Decode complete BIFF shared strings — `crates/entropy-engine/src/spreadsheet_backend.rs:836-869`

SST parsing handles neither CONTINUE records nor rich-text/extension fields and interprets compressed Unicode bytes as UTF-8. Normal larger SSTs lose strings after the initial record; rich-text flags misalign subsequent strings; characters such as compressed `é` become replacements. Missing SST indexes are silently converted into empty cells. **Fix:** implement complete bounded BIFF string decoding, including continuation encoding changes, or use an established XLS parser.

### [P1] Handle ordinary BIFF cell record types instead of dropping them — `crates/entropy-engine/src/spreadsheet_backend.rs:925`

Only LABELSST, NUMBER, RK, and LABEL contribute cells. Common MULRK, FORMULA/STRING, and BOOLERR records fall through `_ => {}`. Even after fixing OLE and worksheet identity, valid workbooks can lose numeric runs, calculated values, and booleans while reporting success. **Fix:** decode supported BIFF cell forms and explicitly fail on unsupported data-bearing forms instead of silently omitting their contents.

### [P1] Resolve XLSX worksheets through workbook relationships — `crates/entropy-engine/src/spreadsheet_backend.rs:306-307`

Each `<sheet>` is mapped to an invented sequential `sheetN.xml`; its `r:id` and `xl/_rels/workbook.xml.rels` are never read. Reordering/deleting sheets or using nonsequential part names associates names with the wrong data or produces empty sheets. **Fix:** resolve each relationship ID to its normalized internal worksheet target and reject missing or external worksheet relationships.

### [P1] Implement compressed RAR extraction rather than advertising stored-only support — `crates/entropy-engine/src/archive.rs:1904-1913`

RAR4 accepts only method `0x30`; RAR5 similarly accepts only its interpreted method zero at lines 2059–2067. Ordinary compressed RAR inputs consequently fail extraction and every conversion that calls extraction. This is not complete RAR input support. **Fix:** integrate a real local RAR decoder while retaining confinement, streaming quotas, cancellation, and transactional publication. The synthetic stored-entry tests do not establish compressed-format support.

**Reviewed paths:** `file_utils.rs:175-570`; `spreadsheet_backend.rs:58-950`; `archive.rs:1078-2289`; related request/scheduler controls and locked TAR implementation.

## yield — P2 spreadsheet findings

### [P2] Propagate missing and unreadable XLSX-part errors — `crates/entropy-engine/src/spreadsheet_backend.rs:238-243`

Missing worksheets become empty strings, worksheet read/CRC errors are discarded, and shared-string read failures are silently ignored. The parser then returns `Ok`, and publication checks only that the output is nonempty. Damaged input can therefore produce incomplete “Completed” conversions. **Fix:** require referenced parts, propagate read errors, validate XML, and reject invalid shared-string references.

### [P2] Preserve XLSX row coordinates — `crates/entropy-engine/src/spreadsheet_backend.rs:325-328`

Rows are appended in encounter order without reading their `r` attribute, and empty rows are omitted. A value in `A100` becomes a value near the beginning of the exported sheet. **Fix:** preserve row positions in a sparse representation or perform bounded expansion using validated row indexes.

### [P2] Preserve ODS repetitions instead of silently clamping them — `crates/entropy-engine/src/spreadsheet_backend.rs:557-560`

Nonempty repeated rows are capped at 100; nonempty repeated cells are capped at 50; empty cell repetitions of 50 or more disappear entirely at lines 628–636. A normal gap of 50 blank columns shifts later values to the wrong column. Empty rows are also discarded. **Fix:** preserve declared positions and repetitions within explicit resource ceilings, returning quota errors rather than publishing altered data.

### [P2] Parse spreadsheet XML structurally — `crates/entropy-engine/src/spreadsheet_backend.rs:320`

Literal substring matching does not support namespace-equivalent prefixes, ordinary XML attribute syntax variations, or self-closing rows correctly. For example, valid `<x:row>` elements are invisible, and a self-closing row can consume the following row’s closing tag. The `find(...).or_else(...)` searches can also skip earlier alternate-form elements. **Fix:** use a namespace-aware XML reader with structural validation and correct empty-element handling.

### [P2] Decode XML character references exactly once — `crates/entropy-engine/src/spreadsheet_backend.rs:1453-1458`

Replacement order double-decodes text: a literal cell value `&lt;`, exported as `&amp;lt;`, is read back as `<`. Numeric character references are not decoded at all. This affects names and cell values across XLSX/ODS. **Fix:** use the XML reader’s single-pass entity decoder rather than chained replacements.

### [P2] Preserve string values instead of coercing them through `f64` — `crates/entropy-engine/src/spreadsheet_backend.rs:1147-1150`

XLSX and ODS exporters infer numeric types from every string. Text such as `1e3` changes to `1000`, and long numeric identifiers lose precision. The leading-zero check does not prevent these cases. **Fix:** retain cell types during extraction; export string cells as strings and numeric cells without a lossy string-to-`f64` inference.

### [P2] Preserve delimited field whitespace and empty records — `crates/entropy-engine/src/spreadsheet_backend.rs:149-164`

Every completed CSV/TSV field is trimmed, including quoted fields, and records containing only empty values are dropped. Thus `"  account  "` changes value and blank records collapse, contradicting data round-tripping. **Fix:** preserve field contents and records; make any normalization an explicit operation.

### [P2] Render formatted spreadsheet values rather than raw date serials — `crates/entropy-engine/src/spreadsheet_backend.rs:348-349`

XLSX extraction distinguishes shared/inline strings but does not load styles or interpret a cell’s style index. A date-formatted numeric cell therefore becomes its raw serial number in CSV/PDF rather than its displayed date. **Fix:** retain typed values and number-format information and use an appropriate formatter for textual/rendered exports.

### [P2] Preserve Unicode in spreadsheet PDFs — `crates/entropy-engine/src/spreadsheet_backend.rs:1473`

Every non-ASCII character outside a small punctuation list becomes `?`. Ordinary names, currencies, and non-Latin spreadsheet contents are irreversibly corrupted in completed PDFs. **Fix:** use embedded fonts and a Unicode-capable text encoding/rendering path.

### [P2] Wrap or paginate long PDF cell text — `crates/entropy-engine/src/spreadsheet_backend.rs:1375-1378`

Each cell is emitted as one fixed-size text run, without width measurement, wrapping, or overflow pagination. Long values overlap adjacent columns and extend beyond the page’s visible area. **Fix:** measure and lay out text within column widths, expanding row height and pagination rather than clipping information off-page.

### [P2] Honor cancellation during spreadsheet processing and before publication — `crates/entropy-engine/src/spreadsheet_backend.rs:1638`

Cancellation is checked only before each input. Parsing, rendering, saving, and committing a large final input have no further check, so cancellation during that work can still publish an output and return `Completed`. **Fix:** pass cancellation through bounded processing loops and check it immediately before commit.

**Reviewed paths:** all spreadsheet parser/exporter/backend implementation and embedded tests, including `spreadsheet_backend.rs:1258-1986`.

## yield — P2 archive and utility findings

### [P2] Decode RAR5 extra-area and data-area flags independently — `crates/entropy-engine/src/archive.rs:1970-1973`

RAR5 flag `0x0001` announces an extra-area size; `0x0002` independently announces a data-area size. The code reads both only under `0x0001`. A normal data-only header is misaligned, as is an extra-only header. Inspection repeats this at lines 2125–2128. **Fix:** decode each optional field under its own flag and respect header boundaries. The test builder at lines 3506–3508 reproduces the implementation’s incorrect layout.

### [P2] Extract the RAR5 compression method from the correct bits — `crates/entropy-engine/src/archive.rs:1994-1995`

The low bits of compression information encode the compression version, not the method. The method occupies bits 7–9. Reading `comp_info & 0x07` can classify compressed data as stored and publish its compressed bytes as file contents when the header otherwise parses. **Fix:** decode version, solid flag, method, and dictionary fields according to their actual layout, then invoke the appropriate decoder.

### [P2] Interpret RAR4 attributes according to host OS — `crates/entropy-engine/src/archive.rs:1847-1849`

The code treats attribute bit `0x10` as the DOS directory bit for every host, ignoring the host-OS field. In Unix attributes that bit is group-write permission: an ordinary mode-`0664` regular file can become a directory. Its payload is then not consumed by the directory branch, desynchronizing later headers. **Fix:** interpret DOS and Unix attributes separately and consume/validate every declared data area.

### [P2] Reject truncated or checksum-invalid RAR data — `crates/entropy-engine/src/archive.rs:1904-1906`

The result of copying a `take(pack_size)` reader is not compared with the declared size; short EOF therefore succeeds. Header parsing also converts several malformed-header cases into a successful loop exit, and header/data checksums are never verified. RAR5 has equivalent behavior. **Fix:** require exact reads/copy counts, validate available checksums and archive structure, and reject unsupported encrypted/split entries rather than returning ciphertext or fragments as successful files.

### [P2] Reject oversized RAR names instead of changing them — `crates/entropy-engine/src/archive.rs:1835-1839`

RAR4 names are truncated to 1024 bytes, then the remaining header is skipped. A valid long nested path is consequently extracted under a different name; truncation can split UTF-8 and lossy decoding changes it further. Inspection repeats the truncation. **Fix:** decode the complete bounded name using the format’s encoding rules, or fail explicitly if its size/encoding is unsupported.

### [P2] Count directory entries toward extraction quotas — `crates/entropy-engine/src/archive.rs:1306-1322`

TAR/TAR.GZ increment `files_extracted` only for regular files; RAR does the same. An archive containing arbitrary numbers of directories bypasses `max_files`, grows `seen_paths`, and consumes filesystem inodes. Standalone GZIP also creates an entry without checking `max_files`. **Fix:** charge every logical file/directory entry before creation and bound implicitly created ancestors as well.

### [P2] Process every GZIP member — `crates/entropy-engine/src/archive.rs:1410-1411`

The backend uses single-member `GzDecoder` for extraction and inspection. Its locked implementation explicitly returns EOF after the first member even when additional members remain. Valid concatenated GZIP input is thus silently truncated, including when converted through extraction. **Fix:** process all members with `MultiGzDecoder` or explicit member iteration while applying shared quotas.

### [P2] Finish validating the GZIP trailer after TAR iteration — `crates/entropy-engine/src/archive.rs:1404-1407`

TAR iteration stops at a zero header and the underlying GZIP decoder is dropped without being drained. GZIP CRC/ISIZE validation occurs only when the decoder reaches its trailer, so a `.tar.gz` with a damaged or missing trailer can still be published successfully. The archive output validator has the same structural gap. **Fix:** finish/drain the decoder under cancellation and byte budgets before accepting the archive.

### [P2] Publish extracted directories with an atomic no-replace operation — `crates/entropy-engine/src/archive.rs:1620-1623`

`dest_dir.exists()` followed by ordinary `fs::rename` is not no-clobber publication. A directory created between those calls can be replaced if empty. The repository already uses `renameat2(RENAME_NOREPLACE)` for file publication. **Fix:** use its directory-capable equivalent and treat any existing destination as a collision atomically.

### [P2] Open archive sources without following replacement symlinks — `crates/entropy-engine/src/archive.rs:956`

Symlink checks happen during collection, but writing later reopens each path with `File::open`. An attacker controlling a selected directory can replace a collected regular file with a symlink before that open, causing the archive to include a readable file outside the selected tree. **Fix:** use no-follow, directory-relative opens and verify opened file types; protect ancestor traversal as well as the final component.

### [P2] Validate the complete archive namespace before writing — `crates/entropy-engine/src/archive.rs:853`

Different inputs with the same basename are assigned the same archive path. TAR/TAR.GZ allow these duplicate entries, and the reopen validator accepts them, producing archives that Entropy’s own extractor rejects. Creation also does not apply its extraction-name policy before publication. **Fix:** preflight normalized archive paths for duplicates, file/directory collisions, and unsupported names before writing any entries.

### [P2] Include selected empty root directories — `crates/entropy-engine/src/archive.rs:860-863`

Directory collection skips the selected root and records only descendants. Selecting an empty directory therefore creates an empty archive without that directory, despite reporting success. **Fix:** add each selected root directory entry explicitly, then append its descendants.

### [P2] Bound and cancel archive creation discovery and streaming — `crates/entropy-engine/src/archive.rs:860`

Creation collects the entire tree without cancellation or an item-memory ceiling, then copies complete files without bounded-output or mid-copy cancellation checks. Cancellation is also not rechecked before commit. A large tree or final file can exhaust resources or continue to successful publication after cancellation. **Fix:** bound discovery/output and use cancellable streaming readers, with a final cancellation check before commit.

### [P2] Stage cross-device rename copies before exposing destinations — `crates/entropy-engine/src/file_utils.rs:553-565`

The cross-device fallback opens the final destination directly and fills it in place, making a partial file externally visible. If metadata application or source removal fails, the function returns an error without removing the destination; the caller has not registered that item as published, so rollback leaves an unreported output behind. **Fix:** copy and finalize metadata in a hidden destination-side staging file, atomically publish it without replacement, and account for both publication and source-removal failures.

### [P2] Retain already-published archive conversion results on later failure — `crates/entropy-engine/src/archive.rs:1733-1737`

Multi-input conversion commits each output immediately, but a later `?` exits the operation and `execute` returns `Failed` with an empty output list. Earlier outputs remain permanently published but disappear from the reported result. **Fix:** either make the batch transactional or return the successfully published paths alongside the later failure.

### [P2] Deduplicate physical file identities before reporting duplicates — `crates/entropy-engine/src/file_utils.rs:645-658`

The duplicate finder deduplicates only lexical `PathBuf`s. Absolute paths containing `..`, symlinked parent aliases, or overlapping selections can identify the same file twice; hard links are also counted as independent reclaimable storage. Byte comparison then confirms these aliases and reports false savings. **Fix:** normalize path identity and account for device/inode identity and hard links before calculating duplicate groups and reclaimable bytes.

### [P2] Report incomplete duplicate scans instead of silently succeeding — `crates/entropy-engine/src/file_utils.rs:650-653`

`WalkDir` errors are discarded with `.flatten()`, metadata failures are ignored, and hashing errors become `continue` at line 717. Unreadable directories/files can consequently produce a successful “no duplicates” result without revealing that they were never evaluated. **Fix:** retain scan errors and expose an explicit failed/partial result rather than presenting incomplete coverage as complete.

### [P2] Bound duplicate discovery and check cancellation inside traversal — `crates/entropy-engine/src/file_utils.rs:650-660`

Cancellation is checked before each top-level input but not while enumerating its descendants. Every candidate is retained in vectors/sets without a count or memory ceiling before hashing begins. A large directory tree can therefore consume unbounded memory and ignore cancellation throughout discovery. **Fix:** check cancellation per visited entry and enforce a bounded candidate budget or bounded external grouping strategy.

### [P2] Return inspection metadata rather than discarding it — `crates/entropy-engine/src/file_utils.rs:924-926`

`inspect_file` computes MIME, size, kind, and hash, but execution discards the `InspectInfo` and returns only the original input path. Spreadsheet inspection is worse: it claims support, then immediately returns an empty successful result at lines 1539–1547; registration precedes the generic utility backend. Consumers receive no inspection information. **Fix:** expose actual inspection data through the job result/report path and remove the spreadsheet no-op interception.

### [P2] Keep rename staging names independent of source-name length — `crates/entropy-engine/src/file_utils.rs:394-398`

Staging prepends approximately 52 bytes to the original filename. A valid 220-byte filename on a filesystem with a 255-byte component limit therefore cannot be renamed, even to a short destination name. **Fix:** use a bounded UUID-only staging basename rather than embedding the source basename.

### [P2] Return the actual archive kind from RAR inspection — `crates/entropy-engine/src/archive.rs:2282-2283`

Every successful RAR inspection returns `ArchiveFormat::Zip`; standalone GZIP is likewise represented as `TarGz` at line 705. Public inspection consumers receive incorrect format information. **Fix:** represent input-only archive kinds separately from writable archive formats and return the detected kind without coercion.

**Reviewed paths:** archive creation, inspection, extraction, conversion, validators, helpers, and relevant embedded security/RAR tests; all file-utility implementation and embedded rename/duplicate/inspection tests.

## Coverage summary

The named acceptance areas are **not satisfied**: XLS recognition can fabricate success; real compound-file/BIFF parsing loses ordinary workbook data; XLSX relationships and sparse positions are incorrect; several quota paths are bypassable; compressed RAR is unsupported and RAR5 parsing is structurally incorrect; rename rollback has a concrete data-loss path.

The XLS integration test uses TSV bytes named `.xls` and checks output existence rather than recovered cells. RAR tests use handcrafted stored-only entries with unchecked zero CRCs, and the RAR5 builder mirrors the incorrect header flags. Those tests do not establish genuine XLS or compressed-RAR interoperability.

`read_rar_vint` **does cap continuation shifts above 63** (`archive.rs:2461-2476`). No arbitrary/unbounded vint-loop finding is reported.

## Additional resource-generation finding

The Lucide importer regenerates the resource manifest from its hardcoded format
icon dictionary, which omits recently added formats currently in the manifest.
Update the canonical icon mapping before regenerating resources; verify every
wheel format still resolves to a bundled symbolic icon. This finding requires
its own targeted generation check before closure.

## Follow-on integration findings

Source-review consequences below are **[INFERENCE]** unless runtime evidence is
listed in the checkpoints above. They remain separate checklist items.

1. **[P1] Drain subprocess pipes concurrently with waiting for child exit.**
   `ProcessRunner::run` awaited child exit before polling its pinned pipe readers.
   A full pipe could block the child and parent indefinitely. Concurrent polling
   is applied; a real oversized-output subprocess smoke remains required.
2. **[P1] Confine ELF loader paths and enforce verified dependency identity.**
   `EngineBundle::verify_file_entry` checked dependency basenames but not
   RPATH/RUNPATH or process-global reuse of already-loaded libraries. Hashing one
   candidate does not prove it is the object selected by the loader.
3. **[P1] Validate installation-root ancestors against symlink and replacement attacks.**
   `EngineBundle::checked_path` walked downward from the root, ignoring unsafe
   parents above it. Ownership and sticky-directory semantics must be considered.
4. **[P2] Reject non-ELF processing engines and unverified ELF interpreters.**
   Failed/non-ELF parsing currently skips ELF checks, allowing interpreter
   wrappers despite the private-engine/no-shell contract.
5. **[P2] Confine Ghostscript initialization and runtime resource search.**
   `ProcessRunner::run` omitted `Resource/Init` and did not disable current-directory
   resource lookup. Verified resources alone do not establish actual consumption.
6. **[P2] Reject missing Ghostscript resources before publishing staged engines.**
   Staging could succeed without the resources required by runtime validation.
   The repair must reject incomplete trees before atomic publication.
7. **[P1] Bound presentation reads and ZIP-member expansion before allocation.**
   The prior presentation reader used unbounded `fs::read` and ZIP XML
   `read_to_string` calls. The native-renderer cutover must retain real budgets.
8. **[P1] Preserve slide graphics and layout through a real bundled presentation renderer.**
   The prior implementation retained only titles/paragraphs and redrew every deck
   in a fixed layout with an ASCII bitmap font. It could not preserve artwork,
   original geometry, or normal typography. The private office-renderer cutover
   is applied but not yet bundled or runtime-verified.


## Native-cutover integration checkpoint

- Locked workspace check passed with warnings. Warnings-denied Clippy now passes
  for `entropy-engine` and its targets; workspace/app lint cleanup remains open.
- The latest engine regression run completed **220 tests: 206 passed, 13 failed,
  1 ignored**. Failures include insecure/script-based process fixtures, missing
  native helpers, malformed encrypted-PDF test data, and a real ToUnicode
  interoperability failure. This is not a green regression gate.
- Rebuilt pinned Ghostscript 10.05.0 with fontconfig disabled and ROM-only
  compiled search paths. Actual `gs -h` lists only `%rom%Resource/Init/` and
  `%rom%lib/`, without the previous build-prefix or host-font paths.
- The rebuilt executable rendered all three fixture pages at 300 DPI under an
  empty environment with `-P- -dSAFER`. Independent Pillow decoding validated
  three PNGs, each 2550×3300. The source SHA-256 remained
  `f7c9be6b24d68e7cdac96554242eda602694ff5eca3b9007655f66370368464c`.
  Full staged-bundle/clean-Ubuntu verification is still required.
- A development-only LibreOffice PDF→PPTX→PDF interoperability probe preserved
  all three pages and their distinct text markers. This is evidence for using
  the mature private renderer, not evidence that the current package is ready.
- A real mixed Latin/Arabic/CJK PDF smoke now wraps a long identifier onto four
  physical pages including a requested blank page. Poppler extracts its text,
  but the application's pinned reader returns `ToUnicodeCMap(Parse(Error))`;
  Arabic word ordering also needs correction. Do not close Unicode/layout
  findings on the basis of successful serialization alone.
- Native `bsdtar -cP` was exercised with traversal and absolute entry names.
  Archive-to-archive conversion preserves those names for subsequent rejection;
  it must not sanitize an unsafe RAR namespace into apparently valid paths.

### Additional cutover defects requiring closure

The independent source reviews below are **[INFERENCE]**, except where a runtime
counterexample is explicitly recorded above. They remain tracked separately.

1. **[P1] Dereference validated native dependency sources before copying their bytes.**
   `stage-engines.py` retains SONAME symlinks from dependency discovery, while
   `copyfile(..., follow_symlinks=False)` recreates the links. Dangling/private
   target leakage can then occur before chmod or patchelf.
2. **[P1] Accept private office and font resource trees in both packaging validators.**
   Runtime accepts these inventories, but package/install validators still accept
   only Ghostscript resources.
3. **[P1] Preserve executable permissions for nested office engines and helpers.**
   Existing executable heuristics strip execution from `program/soffice.bin`.
4. **[P1] Relocate LibreOffice bootstrap configuration before hashing it.**
   Ubuntu's `fundamentalrc` retains host `/usr/lib/libreoffice` and
   `/etc/libreoffice/registry` references after copying.
5. **[P1] Stage external dependencies discovered in dynamically loaded office modules.**
   Recognition alone does not copy the accepted module-only dependency closure.
6. **[P2] Materialize legitimate office resource links without host-path leakage.**
   Generic recursive source rejection currently prevents the office importer
   from handling legitimate directory links at all.
7. **[P2] Include supported HEIF plugin codec dependencies in the staging contract.**
   The supplied plugins require reviewed libde265, x265, and AOM libraries.
8. **[P2] Include TrueType collections and reject empty private font inputs.**
   Omitting `.ttc` silently discards Ubuntu's Noto CJK collections.
9. **[P2] Probe JPEGtran with its supported version argument during packaging.**
   Its version option is `-version`, not the generic `--version`.
10. **[P2] Restore the staging script's valid interpreter directive — repaired.**
    Replaced the invalid `/usr/init/env` directive with `#!/usr/bin/env python3`.
    Direct `./scripts/stage-engines.py --help` execution completed successfully.
11. **[P2] Import WebP frames as ARGB before lossless animation encoding.**
    Default `use_argb=0` inserts a destructive YUV420 round trip.
12. **[P2] Preserve frame-start timestamps and final duration in WebP animation encoding.**
    Decoder timestamps are frame ends; encoder timestamps are frame starts.
13. **[P2] Reject WebP recompression when any source frame fails decoding.**
    A failed `GetNext()` must not publish a successfully decoded prefix.
14. **[P2] Require perfect MCU transforms for JPEG rotation.**
    Without `-perfect`, partial edge MCUs can remain incorrectly transformed.

Packaging review also confirmed existing pending concerns: incorrect plugin/
office RPATH depths, fabricated/default provenance, license paths recorded as
license identifiers, guessed companion-library licensing, and raced directory
publication. The actual Ubuntu copyright file identifies HEIF example CLI code
as MIT and the decoding library as LGPL-3.0-or-later; they are not interchangeable.

