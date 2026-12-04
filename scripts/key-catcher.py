#!/usr/bin/env python3
"""Tiny GTK entry used by scripts/dev-nested-paste.sh to verify key injection.

Writes the entry buffer to the path in argv[1], then exits.
"""
import sys

import gi

gi.require_version("Gtk", "4.0")
from gi.repository import GLib, Gtk


class App(Gtk.Application):
    def __init__(self, out):
        super().__init__(application_id="test.KeyCatcher")
        self.out = out

    def do_activate(self):
        win = Gtk.ApplicationWindow(application=self)
        entry = Gtk.Entry()
        win.set_child(entry)
        win.present()
        GLib.timeout_add(4000, self.dump, entry)

    def dump(self, entry):
        with open(self.out, "w", encoding="utf-8") as handle:
            handle.write(entry.get_text())
        self.quit()
        return False


App(sys.argv[1]).run()
