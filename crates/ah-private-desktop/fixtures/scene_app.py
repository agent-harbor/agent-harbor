#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SDS15 capture building blocks: one fixture window of a test scene (GTK 4,
# Linux), started by the SDS15 tests (crates/ah-screen-activity/tests/ and
# crates/ah-cli/tests/desktop_snapshot_cli.rs, through
# `ah_private_desktop::scene`) inside a
# private GuiAssert headless session.
#
# Each instance shows exactly one window of one kind:
#
#   notes    an accessible app: a label and a text view carrying --marker
#   login    a sign-in form: a label and a Gtk.PasswordEntry (AT-SPI role
#            "password text") on a --secure-colour background; typing goes
#            into it. With --reveal the entry draws its characters (the
#            "peek" every password entry offers), so its pixels carry the
#            password the way a revealed field on a real screen does, while
#            its accessible role stays "password text".
#   browser  a stand-in web browser: an address bar whose accessible name is
#            Chromium's ("Address and search bar") holding --url, and a page
#            label carrying --marker. A private window marks itself the way
#            Chromium does: " (Incognito)" after the page title in the window
#            title (--title is passed whole by the test).
#   canvas   an inaccessible app: the --marker text is painted with cairo on
#            a DrawingArea, so nothing in the accessibility tree carries it
#            and only OCR can read it.
#
# Every window's background is --colour, a flat colour the tests search the
# captured pixels for (the cairo renderer, GSK_RENDERER=cairo, keeps flat
# colours exact). SIGUSR1 freezes the main loop for --freeze-s seconds, so
# the app stops answering accessibility calls: a real AT-SPI timeout.
#
# All content is invented by the tests.

import argparse
import signal
import time

import gi

gi.require_version("Gtk", "4.0")
gi.require_version("Gdk", "4.0")
from gi.repository import Gdk, GLib, Gtk  # noqa: E402


def css_provider(colour, secure_colour):
    provider = Gtk.CssProvider()
    css = (
        "window, window.background { background-color: %s; }\n"
        ".scene-page { background-color: %s; color: #000000; }\n"
        ".scene-big { font-size: 28px; font-weight: bold; }\n"
        ".scene-secure, .scene-secure text { background-color: %s; color: #000000;"
        " font-size: 28px; font-weight: bold; }\n"
    ) % (colour, colour, secure_colour)
    provider.load_from_string(css)
    return provider


def build_notes(args):
    box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=12)
    box.add_css_class("scene-page")
    label = Gtk.Label(label=args.marker)
    label.add_css_class("scene-big")
    box.append(label)
    view = Gtk.TextView()
    view.add_css_class("scene-page")
    view.get_buffer().set_text("Notes body: " + args.marker)
    box.append(view)
    return box, None


def build_login(args):
    box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=12)
    box.add_css_class("scene-page")
    label = Gtk.Label(label=args.marker)
    label.add_css_class("scene-big")
    box.append(label)
    entry = Gtk.PasswordEntry()
    entry.add_css_class("scene-secure")
    entry.set_size_request(440, 64)
    if args.reveal:
        # The peek a password entry offers: its inner GtkText draws the
        # characters. The entry's accessible role is unchanged.
        child = entry.get_first_child()
        while child is not None:
            if isinstance(child, Gtk.Text):
                child.set_visibility(True)
            child = child.get_next_sibling()
    box.append(entry)
    return box, entry


def build_browser(args):
    box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=12)
    box.add_css_class("scene-page")
    address = Gtk.Entry()
    address.set_text(args.url or "")
    address.update_property([Gtk.AccessibleProperty.LABEL], ["Address and search bar"])
    box.append(address)
    page = Gtk.Label(label=args.marker)
    page.add_css_class("scene-big")
    box.append(page)
    return box, None


def build_canvas(args):
    area = Gtk.DrawingArea()
    area.set_content_width(args.width)
    area.set_content_height(args.height)
    rgba = Gdk.RGBA()
    rgba.parse(args.colour)

    def draw(_area, cr, width, height):
        cr.set_source_rgb(rgba.red, rgba.green, rgba.blue)
        cr.paint()
        cr.set_source_rgb(0, 0, 0)
        cr.select_font_face("Sans")
        cr.set_font_size(40)
        cr.move_to(30, height / 2)
        cr.show_text(args.marker)

    area.set_draw_func(draw)
    # Nothing about the painted text reaches the accessibility tree.
    area.set_accessible_role(Gtk.AccessibleRole.PRESENTATION)
    return area, None


BUILDERS = {
    "notes": build_notes,
    "login": build_login,
    "browser": build_browser,
    "canvas": build_canvas,
}


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--kind", choices=sorted(BUILDERS), required=True)
    parser.add_argument("--app-id", required=True)
    parser.add_argument("--title", required=True)
    parser.add_argument("--marker", required=True)
    parser.add_argument("--colour", required=True)
    parser.add_argument("--secure-colour", default="#ff00ff")
    parser.add_argument("--url")
    parser.add_argument("--reveal", action="store_true")
    parser.add_argument("--width", type=int, default=560)
    parser.add_argument("--height", type=int, default=300)
    parser.add_argument("--freeze-s", type=float, default=8.0)
    args = parser.parse_args()

    # The program name is what X11 reports as the window's WM_CLASS and
    # AT-SPI as the application's name: the identity a deny list matches
    # (real applications get it from their binary or desktop file).
    GLib.set_prgname(args.app_id)
    GLib.set_application_name(args.app_id)
    app = Gtk.Application(application_id=args.app_id)

    def freeze():
        # Block the main loop: accessibility calls go unanswered meanwhile.
        time.sleep(args.freeze_s)
        return GLib.SOURCE_CONTINUE

    def activate(application):
        settings = Gtk.Settings.get_default()
        if settings is not None:
            settings.set_property("gtk-cursor-blink", False)
            settings.set_property("gtk-enable-animations", False)
        display = Gdk.Display.get_default()
        Gtk.StyleContext.add_provider_for_display(
            display,
            css_provider(args.colour, args.secure_colour),
            Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION,
        )
        window = Gtk.ApplicationWindow(application=application, title=args.title)
        window.set_default_size(args.width, args.height)
        content, focus = BUILDERS[args.kind](args)
        window.set_child(content)
        window.present()
        if focus is not None:
            focus.grab_focus()
        GLib.unix_signal_add(GLib.PRIORITY_DEFAULT, signal.SIGUSR1, freeze)

    app.connect("activate", activate)
    app.run([])


if __name__ == "__main__":
    main()
