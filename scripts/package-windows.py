#!/usr/bin/env python3
"""Assemble the Entropy Windows x64 install tree (the PREFIX of `C:\\Program Files\\Entropy`).

Build-time only; never runs Windows tools, never discovers engines from PATH.
Layout (see docs/PACKAGING.md):
  bin/entropy.exe + transitive non-system DLL closure
  lib/gdk-pixbuf-2.0/2.10.0/loaders/*.dll + loaders.cache (prefix-relative paths)
  share/glib-2.0/schemas/gschemas.compiled, share/icons/{Adwaita,hicolor}
  engines/, lib/heif/plugins/, share/{entropy,licenses,ghostscript}  (engine stage, verbatim)
  share/licenses/entropy/{LICENSE,NOTICE.md,COPYING-ENGINES.md}
  share/entropy/windows-files.txt   ("<sha256>  <relative/path>" per installed file)

The tree is built in a sibling temp dir and renamed into place; an existing
output is refused. `--verify DIR` re-checks closure, manifest and file hashes.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
from typing import Dict, Iterable, List, Set

sys.path.insert(0, str(Path(__file__).resolve().parent))
import winpe  # noqa: E402

ROOT = Path(__file__).resolve().parents[1]
LOADER_REL = "lib/gdk-pixbuf-2.0/2.10.0/loaders"
FILES_LIST = "share/entropy/windows-files.txt"
MANIFEST_REL = "share/entropy/engine-manifest.json"
ENGINE_TREES = ("engines", "lib/heif", "share/entropy", "share/licenses", "share/ghostscript")
KEEP_LOADERS = ("png", "jpeg", "svg", "gif", "bmp", "ico")

# Always-present Windows DLLs the app/GTK stack imports that bundle.rs' engine allowlist omits.
EXTRA_SYSTEM_DLLS = frozenset({"combase.dll"})

# name -> (dll basename, cache block lines after the path line)
_LOADERS = {
    "png": ("libpixbufloader-png.dll", ['"png" 5 "gdk-pixbuf" "PNG" "LGPL"',
        '"image/png" ""', '"png" ""', '"\\211PNG\\r\\n\\032\\n" "" 100']),
    "jpeg": ("libpixbufloader-jpeg.dll", ['"jpeg" 5 "gdk-pixbuf" "JPEG" "LGPL"',
        '"image/jpeg" ""', '"jpeg" "jpe" "jpg" ""', '"\\377\\330" "" 100']),
    "gif": ("libpixbufloader-gif.dll", ['"gif" 4 "gdk-pixbuf" "GIF" "LGPL"',
        '"image/gif" ""', '"gif" ""', '"GIF8" "" 100']),
    "bmp": ("libpixbufloader-bmp.dll", ['"bmp" 4 "gdk-pixbuf" "BMP" "GPL"',
        '"image/bmp" "image/x-bmp" "image/x-MS-bmp" ""', '"bmp" ""', '"BM" "" 100']),
    "ico": ("libpixbufloader-ico.dll", ['"ico" 4 "gdk-pixbuf" "ICO" "GPL"',
        '"image/x-icon" "image/x-ico" "image/x-win-bitmap" "image/vnd.microsoft.icon" '
        '"application/ico" "image/ico" "image/icon" "text/ico" "image/vnd.microsoft.icon" ""',
        '"ico" "cur" ""', '"\\000\\000\\001\\000" "zz znz" 100', '"\\000\\000\\002\\000" "zz znz" 100']),
    "svg": ("pixbufloader_svg.dll", ['"svg" 6 "gdk-pixbuf" "Scalable Vector Graphics" "LGPL"',
        '"image/svg+xml" "image/svg" "image/svg-xml" "image/vnd.adobe.svg+xml" "text/xml-svg" '
        '"image/svg+xml-compressed" ""', '"svg" "svgz" "svg.gz" ""',
        '" <svg" "*    " 100', '" <!DOCTYPE svg" "*             " 100']),
}


def die(msg: str) -> "None":
    raise SystemExit(f"error: {msg}")


def sha256(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def walk_files(root: Path) -> Iterable[Path]:
    """Regular files under root, rejecting symlinks and special entries."""
    for dirpath, dirs, files in os.walk(root):
        dirs.sort()
        for name in sorted(dirs + files):
            p = Path(dirpath, name)
            if p.is_symlink():
                die(f"symlink not allowed: {p}")
        for name in sorted(files):
            p = Path(dirpath, name)
            if not p.is_file():
                die(f"special file not allowed: {p}")
            yield p


def copy_tree(src: Path, dst: Path) -> None:
    for f in walk_files(src):
        t = dst / f.relative_to(src)
        t.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(f, t)
        shutil.copymode(f, t)


def build_index(dirs: List[Path]) -> Dict[str, Path]:
    index: Dict[str, Path] = {}
    for d in dirs:
        if not d.is_dir():
            die(f"DLL directory missing: {d}")
        for p in sorted(d.iterdir()):
            if p.suffix.lower() == ".dll" and p.is_file() and not p.is_symlink():
                index.setdefault(p.name.lower(), p)
    return index


def closure(roots: List[Path], index: Dict[str, Path], system: frozenset) -> tuple[Dict[str, Path], Set[str]]:
    """Non-system DLLs reachable from roots; second value = unresolved names."""
    found: Dict[str, Path] = {}
    missing: Set[str] = set()
    pending = list(roots)
    seen_files: Set[Path] = set()
    while pending:
        pe_path = pending.pop()
        if pe_path in seen_files:
            continue
        seen_files.add(pe_path)
        info = winpe.parse_pe(pe_path.read_bytes())
        if info is None or not info.is_64 or info.machine != winpe.MACHINE_X86_64:
            die(f"not an x86-64 PE: {pe_path}")
        for imp in info.imports:
            low = imp.lower()
            if winpe.is_system_dll(imp, system) or low in found:
                continue
            if low in index:
                found[low] = index[low]
                pending.append(index[low])
            else:
                missing.add(imp)
    return found, missing


def loaders_cache() -> str:
    out = ["# GdkPixbuf Image Loader Modules file", "# Prefix-relative paths; resolved against the install prefix.", ""]
    for name in KEEP_LOADERS:
        dll, lines = _LOADERS[name]
        rel = (LOADER_REL + "/" + dll).replace("/", "\\\\")
        out.append(f'"{rel}"')
        out.extend(lines)
        out.append("")
    return "\n".join(out) + "\n"


def write_filelist(prefix: Path) -> None:
    lines = []
    for f in walk_files(prefix):
        rel = f.relative_to(prefix).as_posix()
        if rel != FILES_LIST:
            lines.append(f"{sha256(f)}  {rel}")
    lines.sort(key=lambda l: l.split("  ", 1)[1])
    (prefix / FILES_LIST).write_text("\n".join(lines) + "\n", encoding="utf-8")


def verify_manifest(prefix: Path) -> int:
    mpath = prefix / MANIFEST_REL
    if not mpath.is_file():
        die(f"missing {MANIFEST_REL}")
    m = json.loads(mpath.read_text(encoding="utf-8"))
    entries = {}
    for e in m.get("engines", {}).values():
        entries[e["path"]] = e["sha256"]
    for key in ("libraries", "resources"):
        for rel, e in m.get(key, {}).items():
            entries[rel] = e["sha256"]
    for rel, want in entries.items():
        p = prefix / rel
        if p.is_symlink() or not p.is_file():
            die(f"manifest file missing: {rel}")
        if sha256(p) != want:
            die(f"manifest hash mismatch: {rel}")
    return len(entries)


def verify(prefix: Path, llvm_bin: Path, sysroot_bin: Path | None = None) -> None:
    if not prefix.is_dir():
        die(f"not a directory: {prefix}")
    listed = {}
    for line in (prefix / FILES_LIST).read_text(encoding="utf-8").splitlines():
        digest, rel = line.split("  ", 1)
        listed[rel] = digest
    actual = {f.relative_to(prefix).as_posix(): f for f in walk_files(prefix)}
    actual.pop(FILES_LIST, None)
    if set(listed) != set(actual):
        die(f"file list mismatch: extra={sorted(set(actual) - set(listed))[:5]} missing={sorted(set(listed) - set(actual))[:5]}")
    for rel, f in actual.items():
        if sha256(f) != listed[rel]:
            die(f"hash mismatch: {rel}")
    n = verify_manifest(prefix)
    # Closure resolves only inside the tree: bin/ for the app, loaders import from bin/ too.
    system = winpe.load_system_dlls() | EXTRA_SYSTEM_DLLS
    index = build_index([prefix / "bin"])
    roots = [prefix / "bin" / "entropy.exe"] + sorted((prefix / LOADER_REL).glob("*.dll"))
    _, missing = closure(roots, index, system)
    if missing:
        die(f"unresolved imports: {sorted(missing)}")
    print(f"verified {len(actual)} files, {n} manifest entries, closure complete")


def build(args: argparse.Namespace) -> None:
    exe, sysroot, llvm, engines = (Path(a).resolve() for a in (args.exe, args.sysroot, args.llvm_mingw, args.engines))
    out = Path(args.output).resolve()
    final = out / "Entropy"
    if final.exists() or final.is_symlink():
        die(f"refusing to overwrite {final}")
    if exe.is_symlink() or not exe.is_file():
        die(f"entropy.exe missing or symlink: {exe}")
    ucrt = sysroot / "ucrt64"
    sbin = ucrt / "bin"
    lbin = llvm / "x86_64-w64-mingw32" / "bin"
    system = winpe.load_system_dlls() | EXTRA_SYSTEM_DLLS
    index = build_index([sbin, lbin])

    loader_src = ucrt / "lib/gdk-pixbuf-2.0/2.10.0/loaders"
    loaders = []
    for name in KEEP_LOADERS:
        p = loader_src / _LOADERS[name][0]
        if not p.is_file() or p.is_symlink():
            die(f"gdk-pixbuf loader missing: {p}")
        loaders.append(p)
    found, missing = closure([exe] + loaders, index, system)
    if missing:
        die(f"unresolved non-system imports: {sorted(missing)}")

    for need in (engines / MANIFEST_REL, ucrt / "share/icons/Adwaita/index.theme", ucrt / "share/icons/hicolor/index.theme",
                 ROOT / "LICENSE", ROOT / "NOTICE.md", ROOT / "COPYING-ENGINES.md"):
        if not need.is_file():
            die(f"required input missing: {need}")

    out.mkdir(parents=True, exist_ok=True)
    stage = Path(tempfile.mkdtemp(prefix=".Entropy-stage-", dir=out))
    try:
        prefix = stage / "Entropy"
        (prefix / "bin").mkdir(parents=True)
        shutil.copyfile(exe, prefix / "bin/entropy.exe")
        for src in found.values():
            shutil.copyfile(src, prefix / "bin" / src.name)
        ld = prefix / LOADER_REL
        ld.mkdir(parents=True)
        for p in loaders:
            shutil.copyfile(p, ld / p.name)
        (ld.parent / "loaders.cache").write_text(loaders_cache(), encoding="utf-8", newline="\n")

        # Schemas: compile everything the sysroot ships (GTK/libadwaita settings schemas).
        sch_src = ucrt / "share/glib-2.0/schemas"
        sch = prefix / "share/glib-2.0/schemas"
        sch.mkdir(parents=True)
        subprocess.run(["glib-compile-schemas", "--strict", f"--targetdir={sch}", str(sch_src)], check=True)
        if not (sch / "gschemas.compiled").is_file():
            die("glib-compile-schemas produced no gschemas.compiled")

        icons = prefix / "share/icons"
        ad_src = ucrt / "share/icons/Adwaita"
        (icons / "Adwaita").mkdir(parents=True)
        shutil.copyfile(ad_src / "index.theme", icons / "Adwaita/index.theme")
        for sub in ("symbolic", "scalable", "16x16"):
            if (ad_src / sub).is_dir():
                copy_tree(ad_src / sub, icons / "Adwaita" / sub)
        (icons / "hicolor").mkdir(parents=True)
        shutil.copyfile(ucrt / "share/icons/hicolor/index.theme", icons / "hicolor/index.theme")

        for tree in ENGINE_TREES:
            if (engines / tree).exists():
                copy_tree(engines / tree, prefix / tree)
        lic = prefix / "share/licenses/entropy"
        lic.mkdir(parents=True, exist_ok=True)
        for name in ("LICENSE", "NOTICE.md", "COPYING-ENGINES.md"):
            shutil.copyfile(ROOT / name, lic / name)

        verify_manifest(prefix)
        write_filelist(prefix)
        verify(prefix, lbin)
        if final.exists():
            die(f"refusing to overwrite {final}")
        os.rename(prefix, final)
    finally:
        shutil.rmtree(stage, ignore_errors=True)
    total = sum(f.stat().st_size for f in walk_files(final))
    print(f"wrote {final}: {len(found)} runtime DLLs, {total / 1e6:.1f} MB, 0 unresolved imports")


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--exe")
    ap.add_argument("--sysroot")
    ap.add_argument("--llvm-mingw")
    ap.add_argument("--engines")
    ap.add_argument("-o", "--output")
    ap.add_argument("--verify", metavar="DIR", help="re-check an existing Entropy tree")
    args = ap.parse_args()
    if args.verify:
        verify(Path(args.verify), Path())
        return
    for k in ("exe", "sysroot", "llvm_mingw", "engines", "output"):
        if not getattr(args, k):
            ap.error(f"--{k.replace('_', '-')} is required")
    build(args)


if __name__ == "__main__":
    main()
