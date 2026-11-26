#!/usr/bin/env python3
"""Receive real native notification calls on the smoke test's private session bus."""
import os

import dbus
import dbus.service
from dbus.mainloop.glib import DBusGMainLoop
from gi.repository import GLib

INTERFACE = "org.freedesktop.Notifications"


class NotificationProbe(dbus.service.Object):
    def __init__(self):
        display = os.environ.get("DISPLAY", "")
        number = display[1:].split(".")[0] if display.startswith(":") else ""
        if not number.isdecimal() or int(number) == 0:
            raise RuntimeError("notification probe requires a private nonzero display")
        DBusGMainLoop(set_as_default=True)
        self.bus = dbus.SessionBus(private=True)
        self.bus.set_exit_on_disconnect(False)
        self.owner = dbus.service.BusName(INTERFACE, bus=self.bus, do_not_queue=True)
        super().__init__(self.bus, "/org/freedesktop/Notifications")
        self.messages = []

    @dbus.service.method(INTERFACE, in_signature="", out_signature="as")
    def GetCapabilities(self):
        return ["body"]

    @dbus.service.method(INTERFACE, in_signature="", out_signature="ssss")
    def GetServerInformation(self):
        return "Entropy notification fixture", "Entropy", "1", "1.2"

    @dbus.service.method(INTERFACE, in_signature="susssasa{sv}i", out_signature="u")
    def Notify(self, app, replaces, icon, summary, body, actions, hints, timeout):
        if len(self.messages) >= 32:
            raise RuntimeError("unexpected notification flood")
        self.messages.append({"app": str(app), "summary": str(summary), "body": str(body)})
        return dbus.UInt32(len(self.messages))

    @dbus.service.method(INTERFACE, in_signature="u", out_signature="")
    def CloseNotification(self, identifier):
        pass

    @staticmethod
    def pump():
        context = GLib.MainContext.default()
        while context.pending():
            context.iteration(False)

    def close(self):
        self.remove_from_connection()
        del self.owner
        self.bus.close()
