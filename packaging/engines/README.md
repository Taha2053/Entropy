# Bundled Engine Packaging and Staging

This directory defines the configuration, licensing obligations, dependency policies,
manifest templates, and update procedures for all third-party processing engines and
companion libraries bundled with Entropy.

---

## 1. Architectural Principles and Security Invariants

Entropy is an offline, self-contained desktop utility. In accordance with `AGENTS.md`,
`docs/ARCHITECTURE.md`, and `docs/DEPENDENCIES.md`:

1. **Private Installation Closure:** All processing engines (`ffmpeg`, `ffprobe`, `qpdf`,
   `gs`, `jpegtran`, `heif-dec`, `heif-enc`, `bsdtar`, LibreOffice `soffice.bin`), `libpdfium.so`,
   their companion shared libraries, and HEIF plugins are installed exclusively under the
   private installation root.
2. **Never Search `PATH`:** Entropy never discovers or executes processing engines from system
   directories or via `PATH`. All invocations use absolute paths verified at runtime against
   `share/entropy/engine-manifest.json`.
3. **Native ELF RPATH Relocation (`patchelf`):** Staged ELF binaries and shared libraries have their
   `DT_RPATH` rewritten via build-time `patchelf` on independent copies (never mutating source binaries)
   to `$ORIGIN`-relative private directories only (`lib/engine-libraries`, `engines/libreoffice/program`).
   The exact per-directory RPATHs are listed in `docs/PACKAGING.md`.
4. **Symlink Rejection & Safe Permissions:** All bundled engines and libraries must be regular x86-64 ELF files.
   Symlinks and group- or world-writable files or ancestors (`mode & 0o022 != 0`) are rejected.
5. **Mandatory Resource & Font Staging:** Ghostscript requires `share/ghostscript`
   (`Resource/Init/gs_init.ps`, `Resource/Font/`, `iccprofiles/`); LibreOffice requires its
   `engines/libreoffice` tree and `share/entropy/fonts/` with `fonts.conf`.

---

## 2. Bundled Component Inventory & Build Configurations

- **FFmpeg / FFprobe:** GPL-3.0-or-later standalone executables (required).
- **qpdf:** Apache-2.0 lossless PDF optimizer (optional; `lopdf` fallback).
- **Ghostscript:** AGPL-3.0-or-later; ROM-resource build (`scripts/fetch-ghostscript.py`,
  `--disable-fontconfig`, drivers `pdfwrite,png16m,jpeg`) plus `share/ghostscript` (required).
- **PDFium:** BSD-3-Clause; required by the stager CLI but not called by any runtime backend.
- **jpegtran:** libjpeg-turbo, IJG AND BSD-3-Clause; lossless JPEG transforms (required).
- **heif-dec / heif-enc:** libheif CLIs (MIT; libheif LGPL-3.0-or-later) with plugins
  `aomdec`, `aomenc`, `x265`, `libde265` for HEIC/AVIF (required). Ubuntu's `heif-convert`
  is staged as `heif-dec`.
- **bsdtar:** libarchive, BSD-2-Clause; converts RAR input to a PAX tar for Rust validation (required).
- **LibreOffice:** MPL-2.0, 24.2 (`engines/libreoffice/program/soffice.bin`); presentation → PDF and
  PDF → PPTX/DOCX (required). Pulls in many system libraries whose licenses must be reviewed
  (see `docs/DEPENDENCIES.md`).

---

## 3. Staging Tooling (`scripts/stage-engines.py`)

### CLI Syntax
```bash
python3 scripts/stage-engines.py \
    --dest-dir /opt/entropy \
    --ffmpeg /path/to/ffmpeg \
    --ffprobe /path/to/ffprobe \
    --qpdf /path/to/qpdf \
    --gs /path/to/gs \
    --libpdfium /path/to/libpdfium.so \
    --jpegtran /path/to/jpegtran \
    --heif-dec /path/to/heif-dec \
    --heif-enc /path/to/heif-enc \
    --bsdtar /path/to/bsdtar \
    --libheif /path/to/libheif.so \
    --libarchive /path/to/libarchive.so \
    --heif-plugins /path/to/heif/plugins \
    --ghostscript-resources /path/to/gs-share \
    --libreoffice-root /path/to/libreoffice \
    --libreoffice-resource-source /usr/share/libreoffice \
    --office-fonts /path/to/noto-fonts \
    --component-metadata /path/to/metadata.json \
    --allow-dependency 'libfoo.so.*' \
    --patchelf /usr/bin/patchelf
```

`--libreoffice-resource-source` is repeatable and names reviewed external roots that the
LibreOffice tree links into. `--component-metadata` supplies version, SPDX license, and source
for components/SONAMEs not covered by `manifest.template.json`. Run `--help` for the full list.

---

## 4. Windows x64 Bundle (`scripts/fetch-windows-engines.py`, `scripts/stage-windows-engines.py`)

The Windows bundle is pinned in `packaging/windows/engines.lock.json` (URL, version, SHA-256,
SPDX license per artifact; MSYS2 packages reference `packaging/windows/msys2.lock.json` and pin every
DLL). Nothing is discovered from `PATH` or the registry; the runtime verifier
(`crates/entropy-engine/src/bundle.rs`) accepts only x86-64 PE files whose DLL imports are Windows
system DLLs or verified DLLs in the *same directory* as the importer, and requires the install root
to be under Program Files.

| Engine kind | Source | Notes |
| --- | --- | --- |
| `ffmpeg`, `ffprobe` | BtbN `win64-gpl-shared` 8.1.x zip | GPL-3.0-or-later; both exes live in one `engines/ffmpeg/` directory beside a single copy of `avcodec/avdevice/avfilter/avformat/avutil/swresample/swscale` DLLs (190 MiB, versus 2 x 158 MiB for the static build) |
| `ghostscript` | Artifex `gs10050w64.exe` (NSIS, unpacked with `7z`) | `gswin64c.exe` + `gsdll64.dll`; Windows builds keep `Resource/` and `iccprofiles/` on disk (no ROM), staged under `share/ghostscript` |
| `qpdf` | upstream `qpdf-12.4.0-msvc64.zip` | ships its VC++ runtime |
| `libreoffice` | TDF `LibreOffice_26.8.3_Win_x86-64.msi` | manifest path `engines/libreoffice/program/soffice.exe`; tree rebuilt from the MSI File/Component/Directory tables, then pruned by the lock's `exclude`/`keep` lists (see below); 504 MiB staged (1.5 GiB unpruned) |
| `jpegtran`, `heif-dec`, `heif-enc`, `bsdtar` | MSYS2 UCRT64 sysroot | DLL closure pinned in the lock; libheif has its codecs built in, so `lib/heif/plugins` is not staged |

`pdfium` is not staged on Windows. The VC++ runtime DLLs come from the QPDF archive (newer than the
MSI copy) so every directory carries byte-identical runtime files.

Layout: each engine has its own directory (`engines/<kind>/`) with every non-system DLL it imports
copied beside it; DLLs are duplicated per engine on purpose. The exception is `ffmpeg` + `ffprobe`:
both lock entries name `"dir": "ffmpeg"`, so the stager puts both executables in `engines/ffmpeg/`
with one copy of the shared DLLs, and both manifest engines list those DLLs as `libraries`.
LibreOffice keeps its pruned tree under `engines/libreoffice/`: PE files are manifest `libraries`,
everything else `resources`.

### LibreOffice pruning

Entropy only starts `soffice.exe --headless` for presentation to PDF (`impress_pdf_Export`) and for
PDF to PPTX/DOCX (`impress_pdf_import`/`writer_pdf_import`, then a PDF export of the result to check
the page count; `crates/entropy-engine/src/office.rs`). Each job uses a fresh private profile, so
first-start work is paid every time. The lock's `libreoffice.exclude` is a list of
`{pattern, reason}` entries (fnmatch against paths under the install root; a pattern matches a path
or any parent directory), `keep` lists patterns that override an exclusion, and the stager fails if
a pattern matches nothing. Every exclusion states its reason in the lock; the groups are:

- **Locales:** every `program/resource/<locale>` gettext directory (en-US strings are compiled in;
  `resource/common` is kept), `share/registry/res/*` and `Langpack-*.xcd` except en-US,
  `share/autocorr` except `acor_en-US.dat`, `help`, `readmes`.
- **Extensions:** all of `share/extensions` (about 60 dictionary/thesaurus/hyphenation packs,
  Lightproof, NLP Solver, Wiki Publisher). Bundled extensions are registered into every fresh profile,
  which was the dominant start-up cost; with them gone a conversion takes a few seconds under Wine.
- **Content:** Gallery, AutoText, document/presentation/wizard templates (`share/template/common/internal`
  and `styles` are kept), `share/wizards`, sample macros, Base sample databases and `share/firebird`.
- **UI:** icon themes other than Colibre (`share/config/images_*.zip`), Base/Basic-IDE/scanner dialogs.
- **Scripting and Java:** Python-UNO (python-core, python313.dll, pyuno, `*.py`), all jars in
  `program/classes`, script-provider `.rdb` registrations, .NET assemblies.
- **Base/database and tools:** PostgreSQL and JDBC/HSQLDB connectors, Firebird engine
  (`Engine12.dll`, `intl`), `abplo`, `dbplo`, update checker/updater, crash-report uploader,
  shell extensions, module launcher stubs (`swriter.exe`, `scalc.exe`, ...), OpenCL/UNO developer
  tools, profile migration, Extension Manager UI, Presentation Minimizer, LanguageTool client.

Kept on purpose: Writer, Calc, Impress, Draw and Math (`smlo.dll` renders DOCX/PPTX equations), the
PDF importer (`xpdfimport.exe`, `share/xpdfimport/poppler_data`, `pdfiumlo.dll`) and the
`etonyek`, `mwaw`, `wps`, `wpd`, `wpg`, `CoinMP`, `lpsolve55`, `ifbclient` DLLs, which `mergedlo.dll`
imports statically (excluding them makes the runtime verifier reject the bundle).

```bash
python3 scripts/fetch-msys2.py --sysroot /tmp/entropy-win/sysroot --from-lock packaging/windows/msys2.lock.json
python3 scripts/fetch-windows-engines.py --cache /tmp/entropy-win/cache --sysroot /tmp/entropy-win/sysroot
python3 scripts/stage-windows-engines.py --dest-dir /tmp/entropy-win/engines-stage \
    --cache /tmp/entropy-win/cache --sysroot /tmp/entropy-win/sysroot
python3 scripts/stage-windows-engines.py --verify /tmp/entropy-win/engines-stage
```

`fetch` needs `7z` and `python3-olefile`; it verifies each archive hash before extraction and each
sysroot file against the lock. `fetch --refresh-msys2` recomputes the MSYS2 DLL closure into the lock.
`stage` refuses to overwrite `--dest-dir`, rejects symlinks and publishes nothing if `--verify` finds
a problem (`--allow-unsatisfied` publishes anyway). `--verify` checks every hash against the manifest,
that every file in the private trees is inventoried, that every PE is x86-64 and that each
non-system import resolves beside its importer.

Updating a pin: change the URL/version/`sha256` in the lock, rerun `fetch`, then `stage`. `heif-dec`
on Windows is libheif's own CLI (same name and `--quiet --strict <in> <out.png>` usage as the Linux
stage; it also accepts the encoder arguments used by `heif.rs`).

## Engine source mirror

Upstream autobuild hosts (FFmpeg-Builds) delete artifacts after about two weeks, so pinned URLs
go stale. The `engine-mirror` release of this repository holds byte-identical copies of every
pinned archive from `packaging/engines/*.lock.json` and the Windows `engines`, `llvm-mingw` and
`innosetup` locks (Ubuntu snapshot, rustup and MSYS2 hosts are durable and not mirrored).

- `.github/workflows/mirror-engines.yml` (manual + weekly) runs `scripts/ci/mirror-engines.py`, which
  downloads any missing archive, verifies the lock SHA-256, and uploads it. `--dry-run` lists the plan.
- `scripts/ci/prefetch-mirror.sh <cache-dir>` downloads the release into `<cache-dir>/mirror`; the
  release build scripts export it as `ENTROPY_ENGINE_MIRROR`.
- The fetch scripts use `$ENTROPY_ENGINE_MIRROR/<lock filename>` only when its SHA-256 matches the
  lock, otherwise they fall back to the upstream URL. The pin is always verified.
- When bumping a pin, run the mirror workflow before the old upstream artifact expires.
