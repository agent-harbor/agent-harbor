#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# The SDS14 screen-capture benchmark's fixture desktop app (GTK 4, Linux).
#
# It replays a timeline written by `ah-screen-capture-bench` (see
# crates/ah-screen-capture-bench/src/fixture.rs): a header line, then one JSON
# event per line with its offset `t_ms` from the replay's start. The app is
# the *workload*, not the thing measured: every capture pipeline watches the
# same replay, so their costs are comparable.
#
# Pages (one Gtk.Stack, the window title follows the page):
#   editor  a TextView that typing appends to          (accessible text)
#   reader  a long read-only document that scrolls     (accessible text)
#   chat    a list of messages                          (accessible text)
#   media   an animated DrawingArea at 15 fps          (pixels only, like a video)
# plus modal dialogs over the window.
#
# Start: the app shows its window at once, then waits for the file
# `<control-dir>/start-at` (Unix epoch ms, written by the runner) and replays
# every event at `start + t_ms`. At the `end` event it writes
# `<control-dir>/replay.json` (events applied, lateness) atomically and keeps
# running until the session is stopped.
#
# No clock or cursor blink is shown, so an idle phase really is idle. All
# content comes from the timeline, which is generated from invented words.

import argparse
import json
import math
import os
import time

import gi

gi.require_version("Gtk", "4.0")
from gi.repository import Gio, GLib, Gtk  # noqa: E402

PAGE_TITLES = {
    "editor": "Editor",
    "reader": "Reader",
    "chat": "Chat",
    "media": "Media",
}
MEDIA_FPS = 15


def now_ms():
    return time.time() * 1000.0


class BenchWindow(Gtk.ApplicationWindow):
    def __init__(self, width, height, **kwargs):
        super().__init__(title="Bench Desktop", **kwargs)
        self.set_default_size(width, height)
        settings = Gtk.Settings.get_default()
        if settings is not None:
            settings.set_property("gtk-cursor-blink", False)
            settings.set_property("gtk-enable-animations", False)

        root = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=6)
        root.set_margin_top(12)
        root.set_margin_bottom(12)
        root.set_margin_start(12)
        root.set_margin_end(12)
        self.set_child(root)

        self.heading = Gtk.Label(label="Bench Desktop", xalign=0)
        root.append(self.heading)

        self.stack = Gtk.Stack()
        self.stack.set_vexpand(True)
        root.append(self.stack)

        # editor
        editor_box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=6)
        self.doc_title = Gtk.Label(label="untitled.txt", xalign=0)
        editor_box.append(self.doc_title)
        self.editor = Gtk.TextView()
        self.editor.set_wrap_mode(Gtk.WrapMode.WORD)
        self.editor.set_cursor_visible(False)
        self.editor_scroll = Gtk.ScrolledWindow()
        self.editor_scroll.set_vexpand(True)
        self.editor_scroll.set_child(self.editor)
        editor_box.append(self.editor_scroll)
        self.stack.add_named(editor_box, "editor")

        # reader
        reader_box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=6)
        self.reader_title = Gtk.Label(label="(no document)", xalign=0)
        reader_box.append(self.reader_title)
        self.reader = Gtk.TextView()
        self.reader.set_editable(False)
        self.reader.set_cursor_visible(False)
        self.reader.set_wrap_mode(Gtk.WrapMode.WORD)
        self.reader_scroll = Gtk.ScrolledWindow()
        self.reader_scroll.set_vexpand(True)
        self.reader_scroll.set_child(self.reader)
        reader_box.append(self.reader_scroll)
        self.stack.add_named(reader_box, "reader")

        # chat
        self.chat = Gtk.ListBox()
        self.chat.set_selection_mode(Gtk.SelectionMode.NONE)
        self.chat_scroll = Gtk.ScrolledWindow()
        self.chat_scroll.set_vexpand(True)
        self.chat_scroll.set_child(self.chat)
        self.stack.add_named(self.chat_scroll, "chat")

        # media
        media_box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=6)
        self.media_label = Gtk.Label(label="Paused", xalign=0)
        media_box.append(self.media_label)
        self.canvas = Gtk.DrawingArea()
        self.canvas.set_vexpand(True)
        self.canvas.set_draw_func(self._draw_media)
        media_box.append(self.canvas)
        self.stack.add_named(media_box, "media")

        self.media_started = None
        self.media_source = None
        self.dialog = None
        self.show_page("editor")

    # -- actions ----------------------------------------------------------

    def show_page(self, page):
        self.stack.set_visible_child_name(page)
        title = PAGE_TITLES.get(page, page)
        self.set_title(f"{title} - Bench Desktop")
        self.heading.set_label(f"Bench Desktop: {title}")

    def new_document(self, title):
        self.doc_title.set_label(title)
        self.editor.get_buffer().set_text("")

    def type_text(self, text):
        buffer = self.editor.get_buffer()
        buffer.insert(buffer.get_end_iter(), text)
        adj = self.editor_scroll.get_vadjustment()
        adj.set_value(adj.get_upper())

    def document(self, title, paragraphs):
        self.reader_title.set_label(title)
        self.reader.get_buffer().set_text("\n\n".join(paragraphs))
        self.reader_scroll.get_vadjustment().set_value(0)

    def scroll(self, permille):
        adj = self.reader_scroll.get_vadjustment()
        span = max(0.0, adj.get_upper() - adj.get_page_size())
        adj.set_value(span * permille / 1000.0)

    def chat_message(self, author, text):
        label = Gtk.Label(label=f"{author}: {text}", xalign=0, wrap=True)
        self.chat.append(label)
        adj = self.chat_scroll.get_vadjustment()
        GLib.idle_add(lambda: adj.set_value(adj.get_upper()) or GLib.SOURCE_REMOVE)

    def media(self, playing):
        if playing and self.media_source is None:
            self.media_started = now_ms()
            self.media_label.set_label("Playing")
            self.media_source = GLib.timeout_add(1000 // MEDIA_FPS, self._tick_media)
        elif not playing and self.media_source is not None:
            GLib.source_remove(self.media_source)
            self.media_source = None
            self.media_label.set_label("Paused")
            self.canvas.queue_draw()

    def dialog_action(self, is_open, text):
        if is_open and self.dialog is None:
            dialog = Gtk.Window(title="Notice", transient_for=self, modal=True)
            dialog.set_default_size(420, 160)
            box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=12)
            box.set_margin_top(18)
            box.set_margin_bottom(18)
            box.set_margin_start(18)
            box.set_margin_end(18)
            box.append(Gtk.Label(label=text, wrap=True))
            box.append(Gtk.Button(label="OK"))
            dialog.set_child(box)
            dialog.present()
            self.dialog = dialog
        elif not is_open and self.dialog is not None:
            self.dialog.destroy()
            self.dialog = None

    # -- media ------------------------------------------------------------

    def _tick_media(self):
        self.canvas.queue_draw()
        return GLib.SOURCE_CONTINUE

    def _draw_media(self, _area, cr, width, height):
        # A moving scene as a function of playback time: bars sliding and a
        # circle orbiting, so every frame differs while playing.
        cr.set_source_rgb(0.08, 0.09, 0.12)
        cr.paint()
        if self.media_source is None or self.media_started is None:
            return
        t = (now_ms() - self.media_started) / 1000.0
        for i in range(8):
            phase = (t * 0.4 + i / 8.0) % 1.0
            cr.set_source_rgb((0.2 + 0.1 * i) % 0.8, 0.4, 0.8 - 0.08 * i)
            cr.rectangle(phase * width, i * height / 8.0, width / 6.0, height / 10.0)
            cr.fill()
        cr.set_source_rgb(0.95, 0.75, 0.2)
        cx = width / 2 + math.cos(t * 1.7) * width / 3
        cy = height / 2 + math.sin(t * 1.7) * height / 3
        cr.arc(cx, cy, min(width, height) / 12.0, 0, 2 * math.pi)
        cr.fill()


class Replay:
    def __init__(self, window, events, control_dir):
        self.window = window
        self.events = events
        self.control_dir = control_dir
        self.start = None
        self.index = 0
        self.applied = 0
        self.lateness = []

    def wait_for_start(self):
        path = os.path.join(self.control_dir, "start-at")
        try:
            with open(path, encoding="utf-8") as f:
                self.start = float(f.read().strip())
        except (FileNotFoundError, ValueError):
            return GLib.SOURCE_CONTINUE
        self._schedule_next()
        return GLib.SOURCE_REMOVE

    def _schedule_next(self):
        if self.index >= len(self.events):
            return
        due = self.start + self.events[self.index]["t_ms"]
        GLib.timeout_add(max(0, int(due - now_ms())), self._fire)

    def _fire(self):
        # Apply every event that is due (several can share an offset).
        while self.index < len(self.events):
            event = self.events[self.index]
            due = self.start + event["t_ms"]
            if now_ms() < due:
                break
            self.lateness.append(max(0.0, now_ms() - due))
            self.index += 1
            self._apply(event)
            self.applied += 1
        self._schedule_next()
        return GLib.SOURCE_REMOVE

    def _apply(self, event):
        op = event["op"]
        w = self.window
        if op == "page":
            w.show_page(event["page"])
        elif op == "new-document":
            w.new_document(event["title"])
        elif op == "type":
            w.type_text(event["text"])
        elif op == "document":
            w.document(event["title"], event["paragraphs"])
        elif op == "scroll":
            w.scroll(event["permille"])
        elif op == "chat":
            w.chat_message(event["author"], event["text"])
        elif op == "media":
            w.media(event["playing"])
        elif op == "dialog":
            w.dialog_action(event["open"], event["text"])
        elif op == "end":
            w.media(False)
            w.dialog_action(False, "")
            self._write_summary()
        else:
            raise ValueError(f"unknown timeline op {op!r}")

    def _write_summary(self):
        summary = {
            "events": len(self.events),
            # The end event itself is counted once this returns.
            "applied": self.applied + 1,
            "max_lateness_ms": max(self.lateness, default=0.0),
            "mean_lateness_ms": (sum(self.lateness) / len(self.lateness)) if self.lateness else 0.0,
        }
        tmp = os.path.join(self.control_dir, "replay.json.tmp")
        with open(tmp, "w", encoding="utf-8") as f:
            json.dump(summary, f)
        os.replace(tmp, os.path.join(self.control_dir, "replay.json"))


def load_timeline(path):
    with open(path, encoding="utf-8") as f:
        header = json.loads(f.readline())
        if header.get("format") != "ah-screen-capture-bench/timeline/1":
            raise ValueError(f"unexpected timeline format {header.get('format')!r}")
        events = [json.loads(line) for line in f if line.strip()]
    if len(events) != header["events"]:
        raise ValueError("timeline is truncated")
    return header, events


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--timeline", required=True)
    parser.add_argument("--control-dir", required=True)
    args = parser.parse_args()
    header, events = load_timeline(args.timeline)
    display = header["display"]

    app = Gtk.Application(
        application_id="com.agentharbor.bench.screencapture",
        flags=Gio.ApplicationFlags.NON_UNIQUE,
    )

    def on_activate(application):
        window = BenchWindow(display["width"], display["height"], application=application)
        window.present()
        window.maximize()
        replay = Replay(window, events, args.control_dir)
        GLib.timeout_add(50, replay.wait_for_start)
        application.replay = replay

    app.connect("activate", on_activate)
    app.run(None)


if __name__ == "__main__":
    main()
