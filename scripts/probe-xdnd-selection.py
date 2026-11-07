#!/usr/bin/env python3
"""Deterministic probe script for X11 XDND selection observation.

Uses Python ctypes and libX11 to:
1. Query pointer root coordinates and modifier/button masks via XQueryPointer.
2. Check XdndSelection ownership via XGetSelectionOwner.
3. Optionally request text/uri-list through an unmapped, non-target observer window
   with a 500ms timeout without mapping windows or grabbing inputs.
4. Output structured JSON and fail safe.
"""

from __future__ import annotations

import argparse
import ctypes
import json
import os
import sys
import time
from typing import Any, Dict, List, Optional


# --- X11 Constants and Types ---

X_NONE = 0
CURRENT_TIME = 0
SELECTION_NOTIFY = 31
ANY_PROPERTY_TYPE = 0

# Mask bits
SHIFT_MASK = 1 << 0
LOCK_MASK = 1 << 1
CONTROL_MASK = 1 << 2
MOD1_MASK = 1 << 3
MOD2_MASK = 1 << 4
MOD3_MASK = 1 << 5
MOD4_MASK = 1 << 6
MOD5_MASK = 1 << 7
BUTTON1_MASK = 1 << 8
BUTTON2_MASK = 1 << 9
BUTTON3_MASK = 1 << 10
BUTTON4_MASK = 1 << 11
BUTTON5_MASK = 1 << 12

# Types
class Display(ctypes.Structure):
    pass

class XSelectionEvent(ctypes.Structure):
    _fields_ = [
        ("type", ctypes.c_int),
        ("serial", ctypes.c_ulong),
        ("send_event", ctypes.c_int),
        ("display", ctypes.c_void_p),
        ("requestor", ctypes.c_ulong),
        ("selection", ctypes.c_ulong),
        ("target", ctypes.c_ulong),
        ("property", ctypes.c_ulong),
        ("time", ctypes.c_ulong),
    ]

class XAnyEvent(ctypes.Structure):
    _fields_ = [
        ("type", ctypes.c_int),
        ("serial", ctypes.c_ulong),
        ("send_event", ctypes.c_int),
        ("display", ctypes.c_void_p),
        ("window", ctypes.c_ulong),
    ]

class XEvent(ctypes.Union):
    _fields_ = [
        ("type", ctypes.c_int),
        ("xany", XAnyEvent),
        ("xselection", XSelectionEvent),
        ("pad", ctypes.c_long * 24),
    ]


def load_libx11() -> Optional[ctypes.CDLL]:
    """Attempt loading libX11.so.6 or libX11.so safely."""
    for lib_name in ("libX11.so.6", "libX11.so"):
        try:
            return ctypes.cdll.LoadLibrary(lib_name)
        except OSError:
            continue
    return None


def probe_xdnd(display_name: Optional[str] = None, request_uri: bool = True, timeout_ms: int = 500) -> Dict[str, Any]:
    """Execute the probe and return structured result dictionary."""
    result: Dict[str, Any] = {
        "ok": False,
        "error": None,
        "fail_safe_reason": None,
        "selection_owner": {
            "atom": "XdndSelection",
            "owned": False,
            "owner_xid": None,
        },
        "pointer": {
            "root_x": None,
            "root_y": None,
            "win_x": None,
            "win_y": None,
            "mask": None,
            "button1_pressed": False,
            "button2_pressed": False,
            "button3_pressed": False,
            "modifiers": {
                "shift": False,
                "ctrl": False,
                "alt": False,
            },
        },
        "uri_request": {
            "attempted": False,
            "timed_out": False,
            "rtt_ms": None,
            "property_none_rejected": False,
            "uri_list_retrieved": False,
            "uri_bytes": 0,
            "uris": [],
        },
    }

    libx11 = load_libx11()
    if libx11 is None:
        result["error"] = "libX11_not_found"
        result["fail_safe_reason"] = "libX11.so could not be loaded via ctypes"
        return result

    # Function signatures
    libx11.XOpenDisplay.argtypes = [ctypes.c_char_p]
    libx11.XOpenDisplay.restype = ctypes.POINTER(Display)

    libx11.XCloseDisplay.argtypes = [ctypes.POINTER(Display)]
    libx11.XCloseDisplay.restype = ctypes.c_int

    libx11.XDefaultScreen.argtypes = [ctypes.POINTER(Display)]
    libx11.XDefaultScreen.restype = ctypes.c_int

    libx11.XRootWindow.argtypes = [ctypes.POINTER(Display), ctypes.c_int]
    libx11.XRootWindow.restype = ctypes.c_ulong

    libx11.XInternAtom.argtypes = [ctypes.POINTER(Display), ctypes.c_char_p, ctypes.c_int]
    libx11.XInternAtom.restype = ctypes.c_ulong

    libx11.XGetSelectionOwner.argtypes = [ctypes.POINTER(Display), ctypes.c_ulong]
    libx11.XGetSelectionOwner.restype = ctypes.c_ulong

    libx11.XQueryPointer.argtypes = [
        ctypes.POINTER(Display),
        ctypes.c_ulong,
        ctypes.POINTER(ctypes.c_ulong),
        ctypes.POINTER(ctypes.c_ulong),
        ctypes.POINTER(ctypes.c_int),
        ctypes.POINTER(ctypes.c_int),
        ctypes.POINTER(ctypes.c_int),
        ctypes.POINTER(ctypes.c_int),
        ctypes.POINTER(ctypes.c_uint),
    ]
    libx11.XQueryPointer.restype = ctypes.c_int

    libx11.XCreateSimpleWindow.argtypes = [
        ctypes.POINTER(Display),
        ctypes.c_ulong,
        ctypes.c_int,
        ctypes.c_int,
        ctypes.c_uint,
        ctypes.c_uint,
        ctypes.c_uint,
        ctypes.c_ulong,
        ctypes.c_ulong,
    ]
    libx11.XCreateSimpleWindow.restype = ctypes.c_ulong

    libx11.XDestroyWindow.argtypes = [ctypes.POINTER(Display), ctypes.c_ulong]
    libx11.XDestroyWindow.restype = ctypes.c_int

    libx11.XConvertSelection.argtypes = [
        ctypes.POINTER(Display),
        ctypes.c_ulong,
        ctypes.c_ulong,
        ctypes.c_ulong,
        ctypes.c_ulong,
        ctypes.c_ulong,
    ]
    libx11.XConvertSelection.restype = ctypes.c_int

    libx11.XSync.argtypes = [ctypes.POINTER(Display), ctypes.c_int]
    libx11.XSync.restype = ctypes.c_int

    libx11.XPending.argtypes = [ctypes.POINTER(Display)]
    libx11.XPending.restype = ctypes.c_int

    libx11.XNextEvent.argtypes = [ctypes.POINTER(Display), ctypes.POINTER(XEvent)]
    libx11.XNextEvent.restype = ctypes.c_int

    libx11.XGetWindowProperty.argtypes = [
        ctypes.POINTER(Display),
        ctypes.c_ulong,
        ctypes.c_ulong,
        ctypes.c_long,
        ctypes.c_long,
        ctypes.c_int,
        ctypes.c_ulong,
        ctypes.POINTER(ctypes.c_ulong),
        ctypes.POINTER(ctypes.c_int),
        ctypes.POINTER(ctypes.c_ulong),
        ctypes.POINTER(ctypes.c_ulong),
        ctypes.POINTER(ctypes.POINTER(ctypes.c_ubyte)),
    ]
    libx11.XGetWindowProperty.restype = ctypes.c_int

    libx11.XFree.argtypes = [ctypes.c_void_p]
    libx11.XFree.restype = ctypes.c_int

    # Connect to X display
    c_disp_name = display_name.encode("utf-8") if display_name else None
    display_ptr = libx11.XOpenDisplay(c_disp_name)
    if not display_ptr:
        env_display = os.environ.get("DISPLAY")
        result["error"] = "cannot_open_x_display"
        result["fail_safe_reason"] = f"Failed to open X display (DISPLAY={env_display!r})"
        return result

    observer_win = X_NONE
    try:
        screen_num = libx11.XDefaultScreen(display_ptr)
        root_win = libx11.XRootWindow(display_ptr, screen_num)

        # 1. Query atoms
        xdnd_selection_atom = libx11.XInternAtom(display_ptr, b"XdndSelection", 0)
        text_uri_list_atom = libx11.XInternAtom(display_ptr, b"text/uri-list", 0)
        prop_target_atom = libx11.XInternAtom(display_ptr, b"ENTROPY_PROBE_TARGET", 0)

        # 2. Query XdndSelection ownership
        owner = libx11.XGetSelectionOwner(display_ptr, xdnd_selection_atom)
        if owner != X_NONE:
            result["selection_owner"]["owned"] = True
            result["selection_owner"]["owner_xid"] = hex(owner)

        # 3. Query pointer coordinates and modifier/button masks via XQueryPointer
        root_ret = ctypes.c_ulong()
        child_ret = ctypes.c_ulong()
        root_x = ctypes.c_int()
        root_y = ctypes.c_int()
        win_x = ctypes.c_int()
        win_y = ctypes.c_int()
        mask = ctypes.c_uint()

        ptr_ok = libx11.XQueryPointer(
            display_ptr,
            root_win,
            ctypes.byref(root_ret),
            ctypes.byref(child_ret),
            ctypes.byref(root_x),
            ctypes.byref(root_y),
            ctypes.byref(win_x),
            ctypes.byref(win_y),
            ctypes.byref(mask),
        )

        if ptr_ok:
            m = mask.value
            result["pointer"]["root_x"] = root_x.value
            result["pointer"]["root_y"] = root_y.value
            result["pointer"]["win_x"] = win_x.value
            result["pointer"]["win_y"] = win_y.value
            result["pointer"]["mask"] = hex(m)
            result["pointer"]["button1_pressed"] = bool(m & BUTTON1_MASK)
            result["pointer"]["button2_pressed"] = bool(m & BUTTON2_MASK)
            result["pointer"]["button3_pressed"] = bool(m & BUTTON3_MASK)
            result["pointer"]["modifiers"]["shift"] = bool(m & SHIFT_MASK)
            result["pointer"]["modifiers"]["ctrl"] = bool(m & CONTROL_MASK)
            result["pointer"]["modifiers"]["alt"] = bool(m & MOD1_MASK)

        # 4. Optional Selection Request through unmapped observer window
        # Create unmapped observer window (never map it, never grab pointer/input)
        if request_uri and result["selection_owner"]["owned"]:
            result["uri_request"]["attempted"] = True
            observer_win = libx11.XCreateSimpleWindow(
                display_ptr,
                root_win,
                0, 0, 1, 1, 0, 0, 0
            )

            if observer_win == X_NONE:
                result["uri_request"]["timed_out"] = False
                result["fail_safe_reason"] = "Failed to create unmapped observer window"
            else:
                t0 = time.perf_counter()
                libx11.XConvertSelection(
                    display_ptr,
                    xdnd_selection_atom,
                    text_uri_list_atom,
                    prop_target_atom,
                    observer_win,
                    CURRENT_TIME,
                )
                libx11.XSync(display_ptr, 0)

                timeout_sec = max(0.01, timeout_ms / 1000.0)
                deadline = time.perf_counter() + timeout_sec
                event = XEvent()
                got_reply = False
                while time.perf_counter() < deadline:
                    while libx11.XPending(display_ptr) > 0:
                        libx11.XNextEvent(display_ptr, ctypes.byref(event))
                        if (
                            event.type == SELECTION_NOTIFY
                            and event.xselection.selection == xdnd_selection_atom
                            and event.xselection.requestor == observer_win
                            and event.xselection.target == text_uri_list_atom
                        ):
                            got_reply = True
                            rtt = (time.perf_counter() - t0) * 1000.0
                            result["uri_request"]["rtt_ms"] = round(rtt, 3)

                            # Property == None indicates selection refusal / rejection
                            if event.xselection.property == X_NONE:
                                result["uri_request"]["property_none_rejected"] = True
                                result["fail_safe_reason"] = (
                                    "Selection conversion rejected with property=None (Qt/Dolphin enforces target or source_time validation)"
                                )
                            elif event.xselection.property != prop_target_atom:
                                result["fail_safe_reason"] = (
                                    f"SelectionNotify property mismatch (expected {prop_target_atom}, got {event.xselection.property})"
                                )
                            else:
                                actual_type = ctypes.c_ulong()
                                actual_format = ctypes.c_int()
                                nitems = ctypes.c_ulong()
                                bytes_after = ctypes.c_ulong()
                                prop_data = ctypes.POINTER(ctypes.c_ubyte)()

                                prop_status = libx11.XGetWindowProperty(
                                    display_ptr,
                                    observer_win,
                                    prop_target_atom,
                                    0,
                                    262144,  # 1 MiB in 32-bit units (262144 * 4 = 1048576 bytes)
                                    0,
                                    text_uri_list_atom,
                                    ctypes.byref(actual_type),
                                    ctypes.byref(actual_format),
                                    ctypes.byref(nitems),
                                    ctypes.byref(bytes_after),
                                    ctypes.byref(prop_data),
                                )

                                if prop_status == 0 and prop_data:
                                    try:
                                        if actual_type.value != text_uri_list_atom:
                                            result["fail_safe_reason"] = (
                                                f"Unexpected property type {actual_type.value} (expected {text_uri_list_atom})"
                                            )
                                        elif actual_format.value != 8:
                                            result["fail_safe_reason"] = (
                                                f"Unexpected property format {actual_format.value} (expected 8)"
                                            )
                                        elif bytes_after.value != 0:
                                            result["fail_safe_reason"] = (
                                                f"Property data truncated, bytes_after={bytes_after.value}"
                                            )
                                        else:
                                            total_bytes = nitems.value * (actual_format.value // 8)
                                            raw_bytes = bytes(ctypes.string_at(prop_data, total_bytes))
                                            try:
                                                text = raw_bytes.decode("utf-8")
                                                lines = [line.strip() for line in text.splitlines() if line.strip()]
                                                result["uri_request"]["uri_list_retrieved"] = True
                                                result["uri_request"]["uri_bytes"] = total_bytes
                                                result["uri_request"]["uris"] = lines
                                            except UnicodeDecodeError as ude:
                                                result["fail_safe_reason"] = f"Malformed UTF-8 in URI list data: {ude}"
                                    finally:
                                        libx11.XFree(prop_data)
                                elif prop_status != 0:
                                    result["fail_safe_reason"] = f"XGetWindowProperty failed with status {prop_status}"
                            break
                    if got_reply:
                        break
                    time.sleep(0.005)

                if not got_reply:
                    result["uri_request"]["timed_out"] = True
                    result["fail_safe_reason"] = f"Timed out waiting for SelectionNotify ({timeout_ms}ms)"
        elif not result["selection_owner"]["owned"]:
            result["fail_safe_reason"] = "No active XdndSelection owner found (idle / no active drag)"

        result["ok"] = True

    finally:
        if observer_win != X_NONE:
            libx11.XDestroyWindow(display_ptr, observer_win)
            libx11.XSync(display_ptr, 0)
        libx11.XCloseDisplay(display_ptr)

    return result


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Probe X11 XDND selection, pointer masks, and text/uri-list conversion safely."
    )
    parser.add_argument("--display", type=str, default=None, help="X11 display name (e.g. :0, :199)")
    parser.add_argument("--no-request-uri", action="store_true", help="Skip requesting text/uri-list conversion")
    parser.add_argument("--timeout-ms", type=int, default=500, help="Timeout in ms for SelectionNotify (default: 500)")
    args = parser.parse_args()

    data = probe_xdnd(
        display_name=args.display,
        request_uri=not args.no_request_uri,
        timeout_ms=args.timeout_ms,
    )

    print(json.dumps(data, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
