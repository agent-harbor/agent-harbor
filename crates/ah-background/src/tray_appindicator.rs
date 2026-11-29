// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Linux tray when no StatusNotifierWatcher is present: tray-icon's
//! libappindicator item, on a GTK loop of its own thread (the Linux tray
//! before STL-M13).
//!
//! specs/Fleet-Balance/Fleet-Popup.md § Opening and closing (decided
//! 2026-11-27): a desktop with no StatusNotifierWatcher when the tray starts
//! (an XEmbed-only tray: i3bar, awesome, tint2, stalonetray, the dwm systray)
//! gets this item, so libappindicator's own XEmbed fallback (a
//! `GtkStatusIcon`, docked with the System Tray Protocol,
//! <https://specifications.freedesktop.org/systemtray-spec/latest/>) keeps
//! the icon there. libappindicator opens the menu on any click and reports
//! no position, so the item is menu only; the menu is the one every platform
//! builds ([`crate::tray::tray_menu_entries`]), whose first item,
//! "Fleet overview…", opens the popup.
//!
//! The icon follows the same [`TrayModel`] as everywhere else. tray-icon's
//! GTK backend has no tooltip (its `set_tooltip` does nothing), so the
//! tooltip text is not shown on this path.

use std::sync::mpsc;

use anyhow::Context;

use crate::{
    tray::{
        TrayAction, TrayComponents, TrayModel, TrayUpdate, build_tray_components,
        refresh_tray_menu, show_render, unix_now_ms,
    },
    tray_activity::TraySettings,
};

struct GtkTray {
    components: TrayComponents,
    model: TrayModel,
    /// Bumped on every redraw so a superseded frame timeout does nothing.
    frame_generation: u64,
}

thread_local! {
    static GTK_TRAY: std::cell::RefCell<Option<GtkTray>> = const { std::cell::RefCell::new(None) };
}

/// Draw the current frame and schedule the next one on the GTK loop, which
/// stays asleep while the icon is static.
fn redraw_gtk_tray() {
    GTK_TRAY.with(|slot| {
        let mut slot = slot.borrow_mut();
        let Some(tray) = slot.as_mut() else {
            return;
        };
        let render = tray.model.render(unix_now_ms());
        show_render(&tray.components.tray_icon, &render);
        refresh_tray_menu(&mut tray.components, tray.model.menu_sections());
        tray.frame_generation = tray.frame_generation.wrapping_add(1);
        if let Some(delay) = render.next_frame_in {
            let generation = tray.frame_generation;
            let _ = gtk::glib::timeout_add_local_once(delay, move || {
                let current =
                    GTK_TRAY.with(|slot| slot.borrow().as_ref().map(|tray| tray.frame_generation));
                if current == Some(generation) {
                    redraw_gtk_tray();
                }
            });
        }
    });
}

/// Starts the libappindicator item on its own GTK thread; returns once it is
/// created (or the reason it could not be).
pub(crate) fn install(
    action_tx: mpsc::Sender<TrayAction>,
    updates_rx: Option<mpsc::Receiver<TrayUpdate>>,
    dark: bool,
    settings: TraySettings,
) -> anyhow::Result<std::thread::JoinHandle<()>> {
    let (ready_tx, ready_rx) = mpsc::channel();
    let thread = std::thread::Builder::new()
        .name("ah-background-tray-gtk".to_owned())
        .spawn(move || {
            if let Err(err) = gtk::init() {
                let _ = ready_tx.send(
                    Err(anyhow::anyhow!("{err}")).context("failed to initialize GTK tray loop"),
                );
                return;
            }

            let mut model = TrayModel::new(dark, settings);
            let components = match build_tray_components(action_tx, &model.render(unix_now_ms())) {
                Ok(components) => components,
                Err(err) => {
                    let _ = ready_tx.send(Err(err));
                    return;
                }
            };
            GTK_TRAY.with(|slot| {
                *slot.borrow_mut() = Some(GtkTray {
                    components,
                    model,
                    frame_generation: 0,
                });
            });

            if let Some(updates_rx) = updates_rx {
                // Updates wake the GTK loop only when they arrive; frames are
                // scheduled by `redraw_gtk_tray` while the icon moves.
                let context = gtk::glib::MainContext::default();
                let forwarder = std::thread::Builder::new()
                    .name("ah-background-tray-updates".to_owned())
                    .spawn(move || {
                        while let Ok(update) = updates_rx.recv() {
                            context.invoke(move || {
                                GTK_TRAY.with(|slot| {
                                    if let Some(tray) = slot.borrow_mut().as_mut() {
                                        tray.model.apply(update, unix_now_ms());
                                    }
                                });
                                redraw_gtk_tray();
                            });
                        }
                    });
                if let Err(err) = forwarder {
                    let _ =
                        ready_tx.send(Err(err).context("failed to spawn tray update forwarder"));
                    return;
                }
            }

            let _ = ready_tx.send(Ok(()));
            gtk::main();
            GTK_TRAY.with(|slot| slot.borrow_mut().take());
        })
        .context("failed to spawn the Linux GTK tray thread")?;
    ready_rx
        .recv()
        .context("the Linux GTK tray thread exited before reporting readiness")??;
    Ok(thread)
}
