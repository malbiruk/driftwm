#!/usr/bin/env python3
"""A tray icon with a menu of three entries, each click on one of them going
to the log named on the command line. Run inside the rig guest by rig-app:
the tray library real programs use comes from the apps disk."""

import sys

import gi

gi.require_version("Gtk", "3.0")
gi.require_version("AyatanaAppIndicator3", "0.1")
from gi.repository import AyatanaAppIndicator3 as Indicator, Gtk  # noqa: E402

log = open(sys.argv[1], "w", buffering=1)
menu = Gtk.Menu()
for name in ("One", "Two", "Three"):
    entry = Gtk.MenuItem(label=name)
    entry.connect("activate", lambda _, name=name: log.write(name + "\n"))
    menu.append(entry)
menu.show_all()
item = Indicator.Indicator.new("rig-tray", "folder", Indicator.IndicatorCategory.APPLICATION_STATUS)
item.set_status(Indicator.IndicatorStatus.ACTIVE)
item.set_menu(menu)
log.write("ready\n")
Gtk.main()
