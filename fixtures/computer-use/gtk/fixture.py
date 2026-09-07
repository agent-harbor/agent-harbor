#!/usr/bin/env python3
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# GTK4 test fixture for computer-use accessibility testing (Linux).
#
# Creates a window with:
#   - Login form (username, password, submit button)
#   - Disabled button
#   - Timer-driven dialog (appears after 1 second)
#   - Canvas (drawing area)
#   - Scrollable list
#   - Slider / drag widget
#   - Status label that changes on form submission
#   - Accessibility labels on all widgets

import os

import gi
gi.require_version("Gtk", "4.0")
from gi.repository import Gtk, GLib  # noqa: E402


class FixtureWindow(Gtk.ApplicationWindow):
    """Main fixture window with all required test widgets."""

    def __init__(self, **kwargs):
        super().__init__(title="Agent Harbor Test Fixture", **kwargs)
        self.set_default_size(800, 600)

        # Root vertical box
        vbox = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=12)
        vbox.set_margin_top(24)
        vbox.set_margin_bottom(24)
        vbox.set_margin_start(24)
        vbox.set_margin_end(24)
        self.set_child(vbox)

        # -- Login form --
        frame = Gtk.Frame(label="Login")
        vbox.append(frame)

        form_box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=8)
        form_box.set_margin_top(12)
        form_box.set_margin_bottom(12)
        form_box.set_margin_start(12)
        form_box.set_margin_end(12)
        frame.set_child(form_box)

        # Username
        username_label = Gtk.Label(label="Username")
        username_label.set_halign(Gtk.Align.START)
        form_box.append(username_label)

        self.username_entry = Gtk.Entry()
        self.username_entry.set_placeholder_text("Username")
        self.username_entry.get_accessible_role()
        form_box.append(self.username_entry)

        # Password
        password_label = Gtk.Label(label="Password")
        password_label.set_halign(Gtk.Align.START)
        form_box.append(password_label)

        self.password_entry = Gtk.PasswordEntry()
        self.password_entry.set_show_peek_icon(True)
        form_box.append(self.password_entry)

        # Buttons row
        btn_box = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=8)
        form_box.append(btn_box)

        login_btn = Gtk.Button(label="Login")
        login_btn.connect("clicked", self._on_login_clicked)
        btn_box.append(login_btn)

        disabled_btn = Gtk.Button(label="Disabled Action")
        disabled_btn.set_sensitive(False)
        btn_box.append(disabled_btn)

        # -- Status label --
        self.login_count = 0
        self.status_label = Gtk.Label(label="Status: Ready")
        self.status_label.set_halign(Gtk.Align.START)
        vbox.append(self.status_label)

        # -- Scrollable list --
        sw = Gtk.ScrolledWindow()
        sw.set_min_content_height(120)
        sw.set_vexpand(False)
        vbox.append(sw)

        listbox = Gtk.ListBox()
        listbox.set_selection_mode(Gtk.SelectionMode.SINGLE)
        sw.set_child(listbox)

        for i in range(1, 11):
            row = Gtk.ListBoxRow()
            row.set_child(Gtk.Label(label=f"Item {i}"))
            listbox.append(row)
        sw.get_vadjustment().connect("value-changed", self._on_list_scrolled)

        # -- Slider --
        slider_label = Gtk.Label(label="Drag Slider")
        slider_label.set_halign(Gtk.Align.START)
        vbox.append(slider_label)

        self.slider = Gtk.Scale.new_with_range(
            Gtk.Orientation.HORIZONTAL, 0, 100, 1
        )
        self.slider.set_value(50)
        self.slider.connect("value-changed", self._on_slider_changed)
        vbox.append(self.slider)

        # -- Canvas (DrawingArea) --
        canvas_label = Gtk.Label(label="Canvas")
        canvas_label.set_halign(Gtk.Align.START)
        vbox.append(canvas_label)

        self.canvas = Gtk.DrawingArea()
        self.canvas.set_content_width(200)
        self.canvas.set_content_height(100)
        self.canvas.set_draw_func(self._draw_canvas)
        vbox.append(self.canvas)

        # Pointer tests disable the dialog so it cannot intercept coordinates.
        timer_ms = int(os.environ.get("AH_COMPUTER_USE_FIXTURE_TIMER_MS", "1000"))
        if timer_ms > 0:
            GLib.timeout_add(timer_ms, self._show_timer_dialog)

    def _on_login_clicked(self, _btn):
        self.login_count += 1
        self.status_label.set_text(f"Status: Logged in {self.login_count}")

    def _on_list_scrolled(self, adjustment):
        self.status_label.set_text(f"Status: Scrolled {adjustment.get_value():.0f}")

    def _on_slider_changed(self, slider):
        self.status_label.set_text(f"Status: Slider {slider.get_value():.0f}")

    def _draw_canvas(self, area, cr, width, height):
        cr.set_source_rgb(0.29, 0.56, 0.85)
        cr.rectangle(50, 25, 100, 50)
        cr.fill()

    def _show_timer_dialog(self):
        dialog = Gtk.MessageDialog(
            transient_for=self,
            modal=True,
            message_type=Gtk.MessageType.INFO,
            buttons=Gtk.ButtonsType.OK,
            text="Timer dialog appeared",
        )
        dialog.set_title("Timer Dialog")
        dialog.connect("response", lambda d, _r: d.destroy())
        dialog.present()
        return GLib.SOURCE_REMOVE


def on_activate(app):
    win = FixtureWindow(application=app)
    win.present()


def main():
    app = Gtk.Application(application_id="com.agentharbor.fixture.gtk")
    app.connect("activate", on_activate)
    app.run(None)


if __name__ == "__main__":
    main()
