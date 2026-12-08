# Bundled Engine Redistribution and Licensing Notices

Entropy bundles select third-party processing engines and shared libraries in its
distribution packages to ensure a reliable, self-contained, and reproducible execution
environment without relying on system-installed tools or network downloads.

These bundled engines are separate, independent works and retain their own respective
copyrights, licenses, and notices. Distribution of these engines within Entropy
packages is governed by their individual licenses. Nothing in the Entropy project license
(GNU Affero General Public License version 3 or later) alters, overrides, or expands the
licensing terms of these independent components.

Per-component license texts, package notices, and source distribution materials are
provided in package installations under `share/licenses/<component>/`; the pinned
upstream source or release URL, version and checksum of each component are recorded in
`packaging/engines/*.lock.json`, `packaging/windows/*.lock.json` and the installed
`share/entropy/engine-manifest.json`.

---

## 1. FFmpeg and FFprobe

- **Component:** FFmpeg / FFprobe (`ffmpeg`, `ffprobe`)
- **Upstream Project:** FFmpeg developers (https://ffmpeg.org); binaries are the pinned
  static GPL builds from FFmpeg-Builds (`packaging/engines/ffmpeg.lock.json`, variant
  `linux64-gpl-static`; the Windows bundle uses the `win64-gpl-shared` build pinned in
  `packaging/windows/engines.lock.json`).
- **License:** GNU General Public License version 3 or later (GPL-3.0-or-later). The
  builds are configured with `--enable-gpl --enable-version3`.
- **Distribution Notice:**
  FFmpeg and FFprobe are separate programs that Entropy starts as child processes by
  absolute path; they are not linked into Entropy. They are distributed alongside
  Entropy (AGPL-3.0-or-later) in the same package, each under its own license. The
  builds include GPL-licensed components, notably libx264 (H.264), libx265 (HEVC),
  libxvid, libdavs2, libxavs2, libvidstab, libdvdread and libdvdnav, together with many
  permissively and LGPL-licensed libraries. No non-free components are enabled.
- **License text:** the GPL-3.0 text ships as `share/licenses/ffmpeg/LICENSE` and
  `share/licenses/ffprobe/LICENSE`; the exact build configuration is printed by
  `engines/ffmpeg -version`. `engine-manifest.json` records the version, license and
  source URL of each executable.
- **Source:** the manifest `source` points to the FFmpeg-Builds release that produced
  the binaries. Corresponding source for FFmpeg and its bundled libraries is available
  from the FFmpeg-Builds build scripts and the upstream projects named there. The
  `engine-mirror` release of this repository stores a byte-identical copy of the pinned
  binary archive (it does not contain library source).

---

## 2. qpdf

- **Component:** qpdf (`qpdf`, `libqpdf`)
- **Upstream Project:** Jay Berkenbilt and qpdf contributors (https://qpdf.readthedocs.io)
- **License:** Apache License, Version 2.0 (Apache-2.0)
- **Distribution Notice:**
  Licensed under the Apache License, Version 2.0 (the "License"); you may not use this
  file except in compliance with the License. You may obtain a copy of the License at
  `http://www.apache.org/licenses/LICENSE-2.0`.
  Unless required by applicable law or agreed to in writing, software distributed under
  the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR CONDITIONS OF
  ANY KIND, either express or implied. See the License for the specific language governing
  permissions and limitations under the License.
- **Notices:**
  The original copyright notice and Apache-2.0 license text are retained in
  `share/licenses/qpdf/`; the pinned source release is recorded in
  `packaging/engines/qpdf.lock.json`.

---

## 3. PDFium

- **Component:** PDFium (`libpdfium.so`)
- **Upstream Project:** The PDFium Authors / Chromium project (https://pdfium.googlesource.com/pdfium/)
- **License:** BSD-3-Clause and third-party notices
- **Distribution Notice:**
  Copyright (c) 2014 The PDFium Authors. All rights reserved.
  Redistribution and use in source and binary forms, with or without modification, are
  permitted provided that the following conditions are met:
  1. Redistributions of source code must retain the above copyright notice, this list of
     conditions and the following disclaimer.
  2. Redistributions in binary form must reproduce the above copyright notice, this list
     of conditions and the following disclaimer in the documentation and/or other materials
     provided with the distribution.
  3. Neither the name of Google Inc. nor the names of its contributors may be used to endorse
     or promote products derived from this software without specific prior written permission.
- **Third-Party Notices:**
  PDFium incorporates third-party software including components licensed under BSD, MIT,
  Apache-2.0, zlib/libpng, and other permissive licenses. Comprehensive attribution and license
  notices are preserved under `share/licenses/pdfium/`; the pinned release is recorded in
  `packaging/engines/pdfium.lock.json`.

---

## 4. Ghostscript

- **Component:** Ghostscript (`gs`)
- **Upstream Project:** Artifex Software, Inc. (https://www.ghostscript.com)
- **License:** GNU Affero General Public License version 3.0 or later (AGPL-3.0-or-later)
- **Distribution Notice & Source Obligations:**
  Ghostscript is an independent program licensed under the AGPL-3.0-or-later. In accordance
  with the requirements of the GNU Affero General Public License:
  - Entropy bundles Ghostscript as an independent private executable invoked for explicit
    lossy PDF compression workflows.
  - Distribution packages providing the Ghostscript binary include or accompany the complete
    corresponding source code or a compliant written offer to provide such source code, in
    accordance with AGPL-3.0 Section 6.
  - The bundled Ghostscript is built from the upstream source archive pinned in
    `packaging/engines/ghostscript.lock.json` (URL and SHA-256), using
    `scripts/fetch-ghostscript.py`; the `engine-mirror` release holds a byte-identical
    copy of that archive.
  - Upstream copyright notices, warranty disclaimers, and the AGPL-3.0 license text are
    maintained under `share/licenses/ghostscript/`.

---

## Disclaimer

This document summarizes the redistribution arrangements and licensing intentions for
bundled third-party engines. It is provided for informational and compliance transparency
purposes and does not constitute formal legal advice or warranty.
