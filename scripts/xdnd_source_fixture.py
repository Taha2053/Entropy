"""Real X11 XDND source for private-display wheel acceptance probes.

One `XdndSource` is one owned X client. It presses button 1 through the caller's
xdotool, claims `XdndSelection`, drags until Entropy maps its XdndAware v5
destination, then speaks the genuine protocol: XdndEnter, XdndPosition, served
SelectionRequest/SelectionNotify for the offered MIME types, XdndDrop/XdndLeave,
and records every XdndStatus and XdndFinished the destination answers with.
Closing it destroys its window (which clears the selection) and releases the
button. Nothing is injected into Entropy; it never inspects pixels.

Timestamps are real X server time (a zero-length property append read back from
PropertyNotify), never wall-clock or uptime values, so a later real file-manager
drag is never rejected as stale by the destination's monotonic selection check.
"""
from __future__ import annotations

from collections import namedtuple
import ctypes
import os
import time

PROPERTY_NOTIFY = 28
SELECTION_REQUEST = 30
SELECTION_NOTIFY = 31
CLIENT_MESSAGE = 33
PROPERTY_CHANGE_MASK = 1 << 22
PROP_MODE_REPLACE = 0
PROP_MODE_APPEND = 2
XA_ATOM = 4
XA_CARDINAL = 6
IS_VIEWABLE = 2
XDND_VERSION = 5

URI_LIST = "text/uri-list"
PLAIN_TEXT = "text/plain"

Status = namedtuple("Status", "accepted action at")
Finished = namedtuple("Finished", "success action")
# A deliberately raw XdndActionList: property type name, format (8/16/32) and values
# (bytes for 8-bit; atom names/ints otherwise), for malformed-offer checks.
RawProperty = namedtuple("RawProperty", "type format values")


class _AnyEvent(ctypes.Structure):
    _fields_ = [
        ("type", ctypes.c_int), ("serial", ctypes.c_ulong), ("send_event", ctypes.c_int),
        ("display", ctypes.c_void_p), ("window", ctypes.c_ulong),
    ]


class _PropertyEvent(ctypes.Structure):
    _fields_ = [
        ("type", ctypes.c_int), ("serial", ctypes.c_ulong), ("send_event", ctypes.c_int),
        ("display", ctypes.c_void_p), ("window", ctypes.c_ulong), ("atom", ctypes.c_ulong),
        ("time", ctypes.c_ulong), ("state", ctypes.c_int),
    ]


class _SelectionRequestEvent(ctypes.Structure):
    _fields_ = [
        ("type", ctypes.c_int), ("serial", ctypes.c_ulong), ("send_event", ctypes.c_int),
        ("display", ctypes.c_void_p), ("owner", ctypes.c_ulong), ("requestor", ctypes.c_ulong),
        ("selection", ctypes.c_ulong), ("target", ctypes.c_ulong), ("property", ctypes.c_ulong),
        ("time", ctypes.c_ulong),
    ]


class _SelectionEvent(ctypes.Structure):
    _fields_ = [
        ("type", ctypes.c_int), ("serial", ctypes.c_ulong), ("send_event", ctypes.c_int),
        ("display", ctypes.c_void_p), ("requestor", ctypes.c_ulong), ("selection", ctypes.c_ulong),
        ("target", ctypes.c_ulong), ("property", ctypes.c_ulong), ("time", ctypes.c_ulong),
    ]


class _ClientData(ctypes.Union):
    _fields_ = [("b", ctypes.c_char * 20), ("s", ctypes.c_short * 10), ("l", ctypes.c_long * 5)]


class _ClientMessageEvent(ctypes.Structure):
    _fields_ = [
        ("type", ctypes.c_int), ("serial", ctypes.c_ulong), ("send_event", ctypes.c_int),
        ("display", ctypes.c_void_p), ("window", ctypes.c_ulong), ("message_type", ctypes.c_ulong),
        ("format", ctypes.c_int), ("data", _ClientData),
    ]


class _Event(ctypes.Union):
    _fields_ = [
        ("type", ctypes.c_int), ("xany", _AnyEvent), ("xproperty", _PropertyEvent),
        ("xselectionrequest", _SelectionRequestEvent), ("xselection", _SelectionEvent),
        ("xclient", _ClientMessageEvent), ("pad", ctypes.c_long * 24),
    ]


class _WindowAttributes(ctypes.Structure):
    _fields_ = [
        ("x", ctypes.c_int), ("y", ctypes.c_int), ("width", ctypes.c_int), ("height", ctypes.c_int),
        ("border_width", ctypes.c_int), ("depth", ctypes.c_int), ("visual", ctypes.c_void_p),
        ("root", ctypes.c_ulong), ("window_class", ctypes.c_int), ("bit_gravity", ctypes.c_int),
        ("win_gravity", ctypes.c_int), ("backing_store", ctypes.c_int),
        ("backing_planes", ctypes.c_ulong), ("backing_pixel", ctypes.c_ulong),
        ("save_under", ctypes.c_int), ("colormap", ctypes.c_ulong), ("map_installed", ctypes.c_int),
        ("map_state", ctypes.c_int), ("all_event_masks", ctypes.c_long),
        ("your_event_mask", ctypes.c_long), ("do_not_propagate_mask", ctypes.c_long),
        ("override_redirect", ctypes.c_int), ("screen", ctypes.c_void_p),
    ]


_ERROR_HANDLER = ctypes.CFUNCTYPE(ctypes.c_int, ctypes.c_void_p, ctypes.c_void_p)
_X_ERRORS = [0]


def _count_x_error(_display, _event) -> int:
    # Xlib's default handler exits the whole process; count instead so a vanished
    # window is reported by the probe rather than aborting it.
    _X_ERRORS[0] += 1
    return 0


_ERROR_CALLBACK = _ERROR_HANDLER(_count_x_error)
_XLIB = None


def load_xlib():
    """libX11 with every used prototype declared (64-bit safe)."""
    global _XLIB
    if _XLIB is not None:
        return _XLIB
    c = ctypes
    x = c.CDLL("libX11.so.6")
    p = c.c_void_p
    ul = c.c_ulong
    signatures = {
        "XOpenDisplay": ([c.c_char_p], p),
        "XCloseDisplay": ([p], c.c_int),
        "XDefaultRootWindow": ([p], ul),
        "XInternAtom": ([p, c.c_char_p, c.c_int], ul),
        "XGetAtomName": ([p, ul], p),
        "XFree": ([p], c.c_int),
        "XCreateSimpleWindow": ([p, ul, c.c_int, c.c_int, c.c_uint, c.c_uint, c.c_uint, ul, ul], ul),
        "XDestroyWindow": ([p, ul], c.c_int),
        "XSelectInput": ([p, ul, c.c_long], c.c_int),
        "XSetSelectionOwner": ([p, ul, ul, ul], c.c_int),
        "XGetSelectionOwner": ([p, ul], ul),
        "XChangeProperty": ([p, ul, ul, ul, c.c_int, c.c_int, p, c.c_int], c.c_int),
        "XGetWindowProperty": (
            [p, ul, ul, c.c_long, c.c_long, c.c_int, ul, c.POINTER(ul), c.POINTER(c.c_int),
             c.POINTER(ul), c.POINTER(ul), c.POINTER(c.POINTER(c.c_ubyte))], c.c_int,
        ),
        "XSendEvent": ([p, ul, c.c_int, c.c_long, c.POINTER(_Event)], c.c_int),
        "XFlush": ([p], c.c_int),
        "XSync": ([p, c.c_int], c.c_int),
        "XGrabServer": ([p], c.c_int),
        "XUngrabServer": ([p], c.c_int),
        "XPending": ([p], c.c_int),
        "XNextEvent": ([p, c.POINTER(_Event)], c.c_int),
        "XQueryTree": (
            [p, ul, c.POINTER(ul), c.POINTER(ul), c.POINTER(c.POINTER(ul)), c.POINTER(c.c_uint)], c.c_int,
        ),
        "XGetWindowAttributes": ([p, ul, c.POINTER(_WindowAttributes)], c.c_int),
        "XSetErrorHandler": ([_ERROR_HANDLER], p),
        "XStringToKeysym": ([c.c_char_p], ul),
        "XKeysymToKeycode": ([p, ul], c.c_ubyte),
    }
    for name, (argtypes, restype) in signatures.items():
        function = getattr(x, name)
        function.argtypes = argtypes
        function.restype = restype
    x.XSetErrorHandler(_ERROR_CALLBACK)
    _XLIB = x
    return x


def x_error_count() -> int:
    return _X_ERRORS[0]


def private_display_name(display: str | None = None) -> str:
    name = display if display is not None else os.environ.get("DISPLAY", "")
    number = name[1:].split(".")[0] if name.startswith(":") else ""
    if not number.isdecimal() or int(number) == 0:
        raise RuntimeError("X11 fixtures require a private nonzero local display")
    return name


class XdndSource:
    """A real XDND v5 source that is also the recorder of the destination's answers."""

    def __init__(self, xdo, display: str | None = None):
        self.xdo = xdo
        self.x = load_xlib()
        self.display_name = private_display_name(display)
        self.dpy = self.x.XOpenDisplay(self.display_name.encode("ascii"))
        if not self.dpy:
            raise RuntimeError("cannot connect to the private display")
        self.root = self.x.XDefaultRootWindow(self.dpy)
        names = (
            "XdndSelection", "XdndEnter", "XdndPosition", "XdndStatus", "XdndLeave", "XdndDrop",
            "XdndFinished", "XdndActionCopy", "XdndActionMove", "XdndActionLink", "XdndActionList",
            "ENTROPY_XDND_TARGET", "ENTROPY_FIXTURE_TIME",
        )
        self.atoms = {name: self.intern(name) for name in names}
        self.window = self.x.XCreateSimpleWindow(self.dpy, self.root, 0, 0, 1, 1, 0, 0, 0)
        self.x.XSelectInput(self.dpy, self.window, PROPERTY_CHANGE_MASK)
        self.x.XSync(self.dpy, 0)
        self.button_down = False
        self.reset()

    # -- lifecycle -------------------------------------------------------------------
    def reset(self) -> None:
        self.payloads: dict[int, bytes] = {}
        self.mimes: list[str] = []
        self.statuses: list[Status] = []
        self.finished: Finished | None = None
        self.requests: list[str] = []
        self.anchor: tuple[int, int] | None = None
        self._time: int | None = None
        self._property_time: int | None = None

    def __enter__(self) -> "XdndSource":
        return self

    def __exit__(self, *_exc) -> None:
        self.close()

    def close(self) -> None:
        if self.dpy:
            if self.button_down:
                self.release_button()
            self.x.XDestroyWindow(self.dpy, self.window)
            self.x.XSync(self.dpy, 0)
            self.x.XCloseDisplay(self.dpy)
            self.dpy = None

    # -- atoms and names -------------------------------------------------------------
    def intern(self, name: str) -> int:
        return self.x.XInternAtom(self.dpy, name.encode("ascii"), 0)

    def atom_name(self, atom: int) -> str:
        pointer = self.x.XGetAtomName(self.dpy, atom)
        if not pointer:
            return f"atom:{atom}"
        try:
            return ctypes.string_at(pointer).decode("utf-8", "replace")
        finally:
            self.x.XFree(pointer)

    def action_name(self, atom: int) -> str:
        if atom == 0:
            return "none"
        for name in ("copy", "move", "link"):
            if atom == self.atoms["XdndAction" + name.capitalize()]:
                return name
        return self.atom_name(atom)

    def _action_atom(self, action: str) -> int:
        return self.atoms["XdndAction" + action.capitalize()]

    # -- real X server time ----------------------------------------------------------
    def server_time(self) -> int:
        self._property_time = None
        self.x.XChangeProperty(
            self.dpy, self.window, self.atoms["ENTROPY_FIXTURE_TIME"], XA_CARDINAL, 32,
            PROP_MODE_APPEND, None, 0,
        )
        self.x.XFlush(self.dpy)
        deadline = time.monotonic() + 3
        while self._property_time is None and time.monotonic() < deadline:
            self.pump(0.01)
        if self._property_time is None:
            raise RuntimeError("X server did not report a timestamp")
        return self._property_time

    # -- event pump ------------------------------------------------------------------
    def pump(self, seconds: float = 0.0) -> None:
        """Dispatch pending events; with `seconds`, keep serving for that long."""
        deadline = time.monotonic() + seconds
        while True:
            while self.x.XPending(self.dpy):
                event = _Event()
                self.x.XNextEvent(self.dpy, ctypes.byref(event))
                self._handle(event)
            if time.monotonic() >= deadline:
                return
            time.sleep(0.005)

    def polled(self, predicate):
        """Wrap a predicate for `wait_for` so every poll first serves X events."""
        def check():
            self.pump()
            return predicate()
        return check

    def _handle(self, event: _Event) -> None:
        kind = event.type
        if kind == SELECTION_REQUEST:
            self._serve(event.xselectionrequest)
        elif kind == PROPERTY_NOTIFY:
            notice = event.xproperty
            if notice.window == self.window and notice.atom == self.atoms["ENTROPY_FIXTURE_TIME"]:
                self._property_time = notice.time
        elif kind == CLIENT_MESSAGE and event.xclient.window == self.window:
            message = event.xclient
            data = [message.data.l[index] & 0xFFFFFFFF for index in range(5)]
            if message.message_type == self.atoms["XdndStatus"]:
                self.statuses.append(Status(bool(data[1] & 1), self.action_name(data[4]), time.monotonic()))
            elif message.message_type == self.atoms["XdndFinished"]:
                self.finished = Finished(bool(data[1] & 1), self.action_name(data[2]))

    def _serve(self, request: _SelectionRequestEvent) -> None:
        self.requests.append(self.atom_name(request.target))
        data = self.payloads.get(request.target)
        served = (
            data is not None
            and request.selection == self.atoms["XdndSelection"]
            and request.property != 0
        )
        if served:
            self.x.XChangeProperty(
                self.dpy, request.requestor, request.property, request.target, 8,
                PROP_MODE_REPLACE, data, len(data),
            )
        reply = _Event()
        notify = reply.xselection
        notify.type = SELECTION_NOTIFY
        notify.requestor = request.requestor
        notify.selection = request.selection
        notify.target = request.target
        notify.property = request.property if served else 0
        notify.time = request.time
        self.x.XSendEvent(self.dpy, request.requestor, 0, 0, ctypes.byref(reply))
        self.x.XFlush(self.dpy)

    # -- target discovery ------------------------------------------------------------
    def is_viewable(self, window: int) -> bool:
        attributes = _WindowAttributes()
        if not self.x.XGetWindowAttributes(self.dpy, window, ctypes.byref(attributes)):
            return False
        return attributes.map_state == IS_VIEWABLE

    def _is_entropy_target(self, window: int) -> bool:
        actual_type = ctypes.c_ulong()
        actual_format = ctypes.c_int()
        count = ctypes.c_ulong()
        after = ctypes.c_ulong()
        data = ctypes.POINTER(ctypes.c_ubyte)()
        status = self.x.XGetWindowProperty(
            self.dpy, window, self.atoms["ENTROPY_XDND_TARGET"], 0, 1, 0, XA_CARDINAL,
            ctypes.byref(actual_type), ctypes.byref(actual_format), ctypes.byref(count),
            ctypes.byref(after), ctypes.byref(data),
        )
        if status != 0 or not data:
            return False
        try:
            return (
                actual_type.value == XA_CARDINAL and actual_format.value == 32
                and count.value == 1 and ctypes.cast(data, ctypes.POINTER(ctypes.c_ulong))[0] == 1
            )
        finally:
            self.x.XFree(ctypes.cast(data, ctypes.c_void_p))

    def find_target(self) -> int | None:
        """The viewable Entropy drag destination (marked ENTROPY_XDND_TARGET), if mapped."""
        root_return = ctypes.c_ulong()
        parent_return = ctypes.c_ulong()
        children = ctypes.POINTER(ctypes.c_ulong)()
        count = ctypes.c_uint()
        if not self.x.XQueryTree(
            self.dpy, self.root, ctypes.byref(root_return), ctypes.byref(parent_return),
            ctypes.byref(children), ctypes.byref(count),
        ):
            return None
        try:
            windows = [children[index] for index in range(count.value)] if children else []
        finally:
            if children:
                self.x.XFree(ctypes.cast(children, ctypes.c_void_p))
        for window in reversed(windows):
            if window != self.window and self._is_entropy_target(window) and self.is_viewable(window):
                return window
        return None

    # -- drag lifecycle --------------------------------------------------------------
    def _set_action_list(self, actions) -> None:
        """Publish XdndActionList: names (valid ATOM/32 list), None (absent), or a RawProperty."""
        if actions is None:
            return
        if isinstance(actions, RawProperty):
            kind, bits, values = self.intern(actions.type), actions.format, actions.values
            if bits == 8:
                data, count = bytes(values), len(values)
            else:
                element = ctypes.c_short if bits == 16 else ctypes.c_long
                numbers = [self._atom_value(value) for value in values]
                data, count = ((element * len(numbers))(*numbers) if numbers else None), len(numbers)
        else:
            kind, bits, count = XA_ATOM, 32, len(actions)
            data = (ctypes.c_long * count)(*(self._action_atom(action) for action in actions)) if count else None
        self.x.XChangeProperty(
            self.dpy, self.window, self.atoms["XdndActionList"], kind, bits, PROP_MODE_REPLACE,
            ctypes.cast(data, ctypes.c_void_p) if data is not None and bits != 8 else data, count,
        )

    def _atom_value(self, value) -> int:
        if isinstance(value, int):
            return value
        if value in ("copy", "move", "link"):
            return self._action_atom(value)
        return self.intern(value)

    def arm(self, origin: tuple[int, int], payloads: dict[str, bytes], actions=("copy", "move", "link")) -> None:
        """Press button 1 at `origin`, then claim XdndSelection while it is held."""
        self.reset()
        self.mimes = list(payloads)
        self.payloads = {self.intern(mime): bytes(data) for mime, data in payloads.items()}
        self._set_action_list(actions)
        self.x.XSync(self.dpy, 0)
        self.xdo("mousemove", origin[0], origin[1])
        self.xdo("mousedown", 1)
        self.button_down = True
        # The destination requires button 1 to be down when ownership changes.
        self.x.XSetSelectionOwner(self.dpy, self.atoms["XdndSelection"], self.window, 0)
        self.x.XSync(self.dpy, 0)
        if self.x.XGetSelectionOwner(self.dpy, self.atoms["XdndSelection"]) != self.window:
            raise RuntimeError("failed to take XdndSelection ownership")

    def start(self, origin: tuple[int, int], payloads: dict[str, bytes], actions=("copy", "move", "link"), seconds: float = 8) -> int:
        """Arm, drag past the motion threshold, and wait for Entropy's mapped destination."""
        self.arm(origin, payloads, actions)
        stages = ((48, 48), (96, 80), (120, 104))
        deadline = time.monotonic() + seconds
        stage = 0
        while time.monotonic() < deadline:
            delta = stages[min(stage, len(stages) - 1)]
            stage += 1
            point = (origin[0] + delta[0], origin[1] + delta[1])
            self.xdo("mousemove", *point)
            settle = min(deadline, time.monotonic() + 0.45)
            while time.monotonic() < settle:
                self.pump()
                target = self.find_target()
                if target:
                    self.anchor = point
                    return target
                time.sleep(0.02)
        raise RuntimeError("timed out waiting for Entropy's XdndAware destination to map")

    def _send(self, target: int, message: str, data: list[int]) -> None:
        event = _Event()
        client = event.xclient
        client.type = CLIENT_MESSAGE
        client.window = target
        client.message_type = self.atoms[message]
        client.format = 32
        for index, value in enumerate(data):
            client.data.l[index] = value
        if not self.x.XSendEvent(self.dpy, target, 0, 0, ctypes.byref(event)):
            raise RuntimeError(f"failed to send {message}")
        self.x.XFlush(self.dpy)

    def enter(self, target: int, mimes: list[str] | None = None) -> None:
        offered = [self.intern(mime) for mime in (mimes if mimes is not None else self.mimes)][:3]
        offered += [0] * (3 - len(offered))
        self._send(target, "XdndEnter", [self.window, XDND_VERSION << 24, *offered])

    def position(self, target: int, x: int, y: int, action: str = "copy") -> None:
        if self._time is None:
            self._time = self.server_time()
        self._send(
            target, "XdndPosition",
            [self.window, 0, ((x & 0xFFFF) << 16) | (y & 0xFFFF), self._time, self._action_atom(action)],
        )

    def drop(self, target: int) -> None:
        if self._time is None:
            self._time = self.server_time()
        self._send(target, "XdndDrop", [self.window, 0, self._time, 0, 0])

    def leave(self, target: int) -> None:
        self._send(target, "XdndLeave", [self.window, 0, 0, 0, 0])

    def release_button(self) -> None:
        self.xdo("mouseup", 1)
        self.button_down = False

    # -- recorded answers ------------------------------------------------------------
    def accepted_since(self, mark: int) -> bool:
        return any(status.accepted for status in self.statuses[mark:])

    def accepted_quiescent(self, mark: int = 0, quiet: float = 0.15) -> bool:
        """The latest status accepts and no newer status arrived for `quiet` seconds."""
        recent = self.statuses[mark:]
        return bool(recent) and recent[-1].accepted and time.monotonic() - recent[-1].at >= quiet

    def hover_until(self, target: int, point: tuple[int, int], predicate, description: str, wait_for, action: str = "copy", seconds: float = 8, mark: int | None = None):
        """Send XdndPosition (as a real source does) until `predicate` holds.

        Positions stop once an accepting status was seen so the readiness
        handshake can settle before a drop.
        """
        baseline = len(self.statuses) if mark is None else mark
        last = [0.0]

        def check():
            self.pump()
            now = time.monotonic()
            if not self.accepted_since(baseline) and now - last[0] >= 0.4:
                self.position(target, point[0], point[1], action)
                last[0] = now
            return predicate()

        return wait_for(check, description, seconds)

    def copy_only_negotiation(self) -> list[str]:
        """Every destination answer so far that is not Copy-or-none (empty means Copy-only)."""
        problems = []
        for status in self.statuses:
            if status.action not in ("none", "copy") or (status.accepted and status.action != "copy"):
                problems.append(f"status accepted={status.accepted} action={status.action}")
        if self.finished is not None:
            if self.finished.action not in ("none", "copy") or (self.finished.success and self.finished.action != "copy"):
                problems.append(f"finished success={self.finished.success} action={self.finished.action}")
        return problems
