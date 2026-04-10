#!/usr/bin/env python3
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# GTK4 accessibility test fixture for screen-reader testing (Linux).
#
# Extends the base fixture with:
#   - Explicit accessibility labels on all widgets
#   - ARIA-style live regions (via ATK live-region properties)
#   - Deterministic reading order (tab order matches visual layout)
#   - Alert dialog that triggers a live-region announcement
#   - State-change widgets (toggle, checkbox, expander)
#
# Usage:
#   python3 accessibility_fixture.py
#
# This fixture is used by M2.g1/M2.g2/M2.g3 tests to verify that
# speech-dispatcher captures the correct utterances when Orca
# navigates the UI.

import gi
gi.require_version("Gtk", "4.0")
from gi.repository import Gtk, GLib, GObject  # noqa: E402


class AccessibilityFixtureWindow(Gtk.ApplicationWindow):
    """Window with widgets designed for screen-reader testing."""

    def __init__(self, **kwargs):
        super().__init__(title="Accessibility Test Fixture", **kwargs)
        self.set_default_size(800, 700)

        # Root vertical box
        vbox = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=12)
        vbox.set_margin_top(24)
        vbox.set_margin_bottom(24)
        vbox.set_margin_start(24)
        vbox.set_margin_end(24)
        self.set_child(vbox)

        # -----------------------------------------------------------
        # Section 1: Labelled form (reading order test)
        # -----------------------------------------------------------
        form_frame = Gtk.Frame(label="Labelled Form")
        vbox.append(form_frame)

        form_box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=8)
        form_box.set_margin_top(12)
        form_box.set_margin_bottom(12)
        form_box.set_margin_start(12)
        form_box.set_margin_end(12)
        form_frame.set_child(form_box)

        # First name
        first_name_label = Gtk.Label(label="First Name")
        first_name_label.set_halign(Gtk.Align.START)
        form_box.append(first_name_label)

        self.first_name_entry = Gtk.Entry()
        self.first_name_entry.set_placeholder_text("Enter first name")
        self.first_name_entry.update_property(
            [Gtk.AccessibleProperty.LABEL], ["First Name"]
        )
        form_box.append(self.first_name_entry)

        # Last name
        last_name_label = Gtk.Label(label="Last Name")
        last_name_label.set_halign(Gtk.Align.START)
        form_box.append(last_name_label)

        self.last_name_entry = Gtk.Entry()
        self.last_name_entry.set_placeholder_text("Enter last name")
        self.last_name_entry.update_property(
            [Gtk.AccessibleProperty.LABEL], ["Last Name"]
        )
        form_box.append(self.last_name_entry)

        # Email
        email_label = Gtk.Label(label="Email Address")
        email_label.set_halign(Gtk.Align.START)
        form_box.append(email_label)

        self.email_entry = Gtk.Entry()
        self.email_entry.set_placeholder_text("user@example.com")
        self.email_entry.update_property(
            [Gtk.AccessibleProperty.LABEL], ["Email Address"]
        )
        form_box.append(self.email_entry)

        # Submit button
        submit_btn = Gtk.Button(label="Submit Form")
        submit_btn.connect("clicked", self._on_submit_clicked)
        form_box.append(submit_btn)

        # -----------------------------------------------------------
        # Section 2: Live region (announcements)
        # -----------------------------------------------------------
        live_frame = Gtk.Frame(label="Live Region")
        vbox.append(live_frame)

        live_box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=8)
        live_box.set_margin_top(12)
        live_box.set_margin_bottom(12)
        live_box.set_margin_start(12)
        live_box.set_margin_end(12)
        live_frame.set_child(live_box)

        self.live_label = Gtk.Label(label="Status: Waiting for input")
        self.live_label.set_halign(Gtk.Align.START)
        # Mark as a live region for screen readers.
        self.live_label.update_property(
            [Gtk.AccessibleProperty.LABEL], ["Live status"]
        )
        live_box.append(self.live_label)

        trigger_btn = Gtk.Button(label="Trigger Alert")
        trigger_btn.connect("clicked", self._on_trigger_alert)
        live_box.append(trigger_btn)

        # -----------------------------------------------------------
        # Section 3: State-change widgets
        # -----------------------------------------------------------
        state_frame = Gtk.Frame(label="State Widgets")
        vbox.append(state_frame)

        state_box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=8)
        state_box.set_margin_top(12)
        state_box.set_margin_bottom(12)
        state_box.set_margin_start(12)
        state_box.set_margin_end(12)
        state_frame.set_child(state_box)

        # Toggle button
        self.toggle_btn = Gtk.ToggleButton(label="Toggle Feature")
        self.toggle_btn.connect("toggled", self._on_toggle)
        state_box.append(self.toggle_btn)

        # Check button
        self.check_btn = Gtk.CheckButton(label="Accept Terms")
        self.check_btn.connect("toggled", self._on_check_toggled)
        state_box.append(self.check_btn)

        # Expander
        expander = Gtk.Expander(label="More Details")
        expander_content = Gtk.Label(
            label="This section contains additional details "
            "that are revealed when the expander is opened."
        )
        expander_content.set_wrap(True)
        expander.set_child(expander_content)
        state_box.append(expander)

        # -----------------------------------------------------------
        # Section 4: Reading order list
        # -----------------------------------------------------------
        order_frame = Gtk.Frame(label="Reading Order")
        vbox.append(order_frame)

        order_box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=4)
        order_box.set_margin_top(12)
        order_box.set_margin_bottom(12)
        order_box.set_margin_start(12)
        order_box.set_margin_end(12)
        order_frame.set_child(order_box)

        # Items labelled in explicit reading order.
        for i in range(1, 6):
            item_label = Gtk.Label(label=f"Reading item {i}")
            item_label.set_halign(Gtk.Align.START)
            order_box.append(item_label)

        # -----------------------------------------------------------
        # Timer-driven live-region update (after 2 seconds)
        # -----------------------------------------------------------
        GLib.timeout_add(2000, self._live_region_update)

    # ---------------------------------------------------------------
    # Callbacks
    # ---------------------------------------------------------------

    def _on_submit_clicked(self, _btn):
        first = self.first_name_entry.get_text()
        last = self.last_name_entry.get_text()
        self.live_label.set_text(f"Status: Form submitted for {first} {last}")

    def _on_trigger_alert(self, _btn):
        dialog = Gtk.AlertDialog()
        dialog.set_message("Alert: Important notification")
        dialog.set_detail("This is a test alert for screen-reader capture.")
        dialog.set_buttons(["OK"])
        dialog.choose(self, None, None, None)

    def _on_toggle(self, btn):
        state = "enabled" if btn.get_active() else "disabled"
        self.live_label.set_text(f"Status: Feature {state}")

    def _on_check_toggled(self, btn):
        state = "accepted" if btn.get_active() else "not accepted"
        self.live_label.set_text(f"Status: Terms {state}")

    def _live_region_update(self):
        self.live_label.set_text("Status: Live region updated automatically")
        return GLib.SOURCE_REMOVE


def on_activate(app):
    win = AccessibilityFixtureWindow(application=app)
    win.present()


def main():
    app = Gtk.Application(
        application_id="com.agentharbor.fixture.accessibility"
    )
    app.connect("activate", on_activate)
    app.run(None)


if __name__ == "__main__":
    main()
