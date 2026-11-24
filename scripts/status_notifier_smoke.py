"""A private-session StatusNotifier host for native tray smoke checks and benchmarks."""

import os

import dbus
import dbus.service

WATCHER = "org.kde.StatusNotifierWatcher"
PROPERTIES = "org.freedesktop.DBus.Properties"


class StatusNotifierWatcher(dbus.service.Object):
    def __init__(self, bus):
        display = os.environ.get("DISPLAY", "")
        if not display.startswith(":") or int(display[1:].split(".")[0]) == 0:
            raise RuntimeError("The tray fixture requires a private nonzero display")
        self.name = dbus.service.BusName(WATCHER, bus)
        self.items = []
        self.hosts = set()
        super().__init__(self.name, "/StatusNotifierWatcher")

    @dbus.service.method(WATCHER, in_signature="s", out_signature="", sender_keyword="sender")
    def RegisterStatusNotifierItem(self, service, sender=None):
        self.items.append((
            str(sender) if service.startswith("/") else str(service),
            str(service) if service.startswith("/") else "/StatusNotifierItem",
        ))

    @dbus.service.method(WATCHER, in_signature="s", out_signature="")
    def RegisterStatusNotifierHost(self, service):
        self.hosts.add(str(service))

    @dbus.service.method(PROPERTIES, in_signature="ss", out_signature="v")
    def Get(self, interface, prop):
        return self.GetAll(interface)[prop]

    @dbus.service.method(PROPERTIES, in_signature="s", out_signature="a{sv}")
    def GetAll(self, interface):
        return {
            "IsStatusNotifierHostRegistered": dbus.Boolean(True),
            "ProtocolVersion": dbus.Int32(0),
            "RegisteredStatusNotifierItems": dbus.Array(
                [service + path for service, path in self.items], signature="s",
            ),
        }
