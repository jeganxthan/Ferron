"""On-demand GTK emoji chooser for the Ferron session."""
import ctypes
import os
import subprocess

import gi

gi.require_version("Gtk", "4.0")
from gi.repository import GLib, Gtk


def activate(app):
    if app.get_active_window():
        app.get_active_window().present()
        return

    # Register Firefox's private font for this process on minimal desktops.
    for root in ("/usr/lib64", "/usr/lib"):
        path = root + "/firefox/fonts/TwemojiMozilla.ttf"
        if os.path.isfile(path):
            fc = ctypes.CDLL("libfontconfig.so.1")
            fc.FcConfigAppFontAddFile(None, os.fsencode(path))
            break

    window = Gtk.ApplicationWindow(application=app, title="Ferron Emoji")
    window.set_resizable(False)
    chooser = Gtk.EmojiChooser()
    button = Gtk.MenuButton(label="Copy emoji  ·  Paste with Ctrl+V", popover=chooser)
    window.set_child(button)

    def picked(_, emoji):
        # wl-copy retains ownership after the picker exits.
        subprocess.run(["wl-copy", "--type", "text/plain;charset=utf-8"],
                       input=emoji.encode(), check=True)

    chooser.connect("emoji-picked", picked)
    chooser.connect("closed", lambda *_: GLib.idle_add(window.close))
    window.present()
    GLib.idle_add(button.popup)


app = Gtk.Application(application_id="org.ferron.Emoji")
app.connect("activate", activate)
app.run([])
