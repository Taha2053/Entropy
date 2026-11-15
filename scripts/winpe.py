"""Minimal PE import-table reader shared by the Windows engine fetch/stage scripts.

Build-time only. Mirrors the checks in crates/entropy-engine/src/bundle.rs
(`verify_pe`, `is_windows_system_dll`): the system-DLL allowlist is read from that
Rust source so the scripts cannot drift from the runtime verifier.
"""

from __future__ import annotations

from pathlib import Path
import re
import struct
from typing import List, NamedTuple, Optional

BUNDLE_RS = Path(__file__).resolve().parents[1] / "crates" / "entropy-engine" / "src" / "bundle.rs"
MACHINE_X86_64 = 0x8664


class PeInfo(NamedTuple):
    machine: int
    is_64: bool
    is_dll: bool
    imports: List[str]  # static + delay-load imports, original case


def parse_pe(data: bytes) -> Optional[PeInfo]:
    """Return PE metadata, or None when `data` is not a PE image."""
    try:
        if data[:2] != b"MZ":
            return None
        pe = struct.unpack_from("<I", data, 0x3C)[0]
        if data[pe : pe + 4] != b"PE\0\0":
            return None
        machine, nsec, _, _, _, optsz, chars = struct.unpack_from("<HHIIIHH", data, pe + 4)
        opt = pe + 24
        magic = struct.unpack_from("<H", data, opt)[0]
        if magic not in (0x10B, 0x20B):
            return None
        ddoff = opt + (112 if magic == 0x20B else 96)
        sections = []
        table = opt + optsz
        for i in range(nsec):
            _, vsize, va, rawsize, rawptr = struct.unpack_from("<8sIIII", data, table + 40 * i)
            sections.append((va, max(vsize, rawsize), rawptr))

        def offset(rva: int) -> Optional[int]:
            for va, size, ptr in sections:
                if va <= rva < va + size:
                    return rva - va + ptr
            return None

        imports: List[str] = []
        for index, stride in ((1, 20), (13, 32)):  # import table, delay-import table
            rva, _ = struct.unpack_from("<II", data, ddoff + 8 * index)
            cursor = offset(rva) if rva else None
            while cursor is not None:
                if index == 1:
                    name = struct.unpack_from("<I", data, cursor + 12)[0]
                else:
                    name = struct.unpack_from("<I", data, cursor + 4)[0]
                if not name:
                    break
                name_offset = offset(name)
                if name_offset is None:
                    break
                imports.append(data[name_offset : data.index(b"\0", name_offset)].decode("latin1"))
                cursor += stride
        return PeInfo(machine, magic == 0x20B, bool(chars & 0x2000), imports)
    except (struct.error, ValueError, IndexError):
        return None


def load_system_dlls(source: Path = BUNDLE_RS) -> frozenset[str]:
    """Lower-case system DLL names accepted by the runtime verifier."""
    text = source.read_text(encoding="utf-8")
    body = text.split("fn is_windows_system_dll", 1)[1].split("\n}\n", 1)[0]
    names = frozenset(re.findall(r'"([A-Za-z0-9_.\-]+\.(?:dll|drv))"', body))
    if len(names) < 50:
        raise SystemExit(f"error: could not read the system DLL allowlist from {source}")
    return names


def is_system_dll(name: str, allowlist: frozenset[str]) -> bool:
    lowered = name.lower()
    return lowered.startswith(("api-ms-win-", "ext-ms-")) or lowered in allowlist
