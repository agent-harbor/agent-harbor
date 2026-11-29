// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Linux tray: a StatusNotifierItem and its menu, exported by this
//! process over D-Bus (zbus on a tokio runtime of its own thread).
//!
//! Why not tray-icon's GTK backend (STL-M13's finding, recorded in
//! specs/Fleet-Balance/Fleet-Popup.md § Opening and closing): it wraps
//! libappindicator, which owns the item, answers the host's `Activate` by
//! popping up the menu itself and never tells the application, and reports
//! no icon position. The popup needs `Activate` (the primary click) and
//! `ContextMenu` (the secondary click), so the item is exported here:
//!
//! - `org.kde.StatusNotifierItem` at [`ITEM_PATH`], registered with the
//!   `org.kde.StatusNotifierWatcher` (and again whenever a watcher appears):
//!   <https://www.freedesktop.org/wiki/Specifications/StatusNotifierItem/>.
//!   `Activate(x, y)` toggles the Fleet popup at the pointer; `ContextMenu`
//!   asks the host to show the menu; the icon is an ARGB32 `IconPixmap` and
//!   the tooltip the tray model's text.
//! - `com.canonical.dbusmenu` at [`MENU_PATH`], the menu the host draws
//!   (the interface of libdbusmenu's `dbus-menu.xml`,
//!   <https://github.com/AyatanaIndicators/libdbusmenu/blob/master/libdbusmenu-glib/dbus-menu.xml>),
//!   built from [`tray_menu_entries`] as the other platforms' menus are.
//!
//! The icon, tooltip and menu follow the same [`TrayModel`] as on macOS and
//! Windows; the animation's frames are scheduled on the runtime's clock and
//! the loop sleeps while the icon is static.
//!
//! The item needs a StatusNotifierWatcher to be seen. When the tray starts
//! the session bus is asked once whether one is there ([`probe_watcher`]);
//! without one, [`linux_tray_backend`] picks tray-icon's libappindicator item
//! instead (`crate::tray_appindicator`), whose XEmbed fallback keeps the icon
//! on XEmbed-only trays (the decision of 2026-11-27 in Fleet-Popup.md).

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, mpsc},
    time::Duration,
};

use anyhow::{Context, anyhow};
use futures::StreamExt;
use zbus::{
    interface,
    object_server::SignalEmitter,
    zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, StructureBuilder, Value},
};

use crate::{
    fleet_popup::anchor::{ScreenPoint, TrayAnchor},
    tray::{
        TrayAction, TrayIconImage, TrayInput, TrayMenuEntry, TrayModel, TrayMouseButton,
        TrayMouseButtonState, TrayUpdate, action_for_tray_input, tray_menu_entries, unix_now_ms,
    },
    tray_activity::TraySettings,
};

pub(crate) const ITEM_PATH: &str = "/StatusNotifierItem";
pub(crate) const MENU_PATH: &str = "/MenuBar";
const WATCHER_NAME: &str = "org.kde.StatusNotifierWatcher";
const WATCHER_PATH: &str = "/StatusNotifierWatcher";

/// An icon as the item carries it: `(width, height, ARGB32 bytes in network
/// byte order)`.
type Pixmap = (i32, i32, Vec<u8>);

/// What the item shows, shared by the two interfaces and the redraw loop.
#[derive(Default)]
struct Shown {
    pixmap: Vec<Pixmap>,
    tooltip: String,
    menu: Vec<TrayMenuEntry>,
    /// The dbusmenu layout revision, bumped on every menu change.
    revision: u32,
    /// Where the host last reported the pointer (`Activate`,
    /// `ContextMenu`): "Fleet overview…" opens the popup there.
    pointer: Option<ScreenPoint>,
}

type SharedShown = Arc<Mutex<Shown>>;

fn lock(shown: &SharedShown) -> MutexGuard<'_, Shown> {
    // The data is plain values, consistent after any panic.
    shown.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The icon in the item's pixmap format (the specification's `IconPixmap`:
/// ARGB32, network byte order).
fn argb_pixmap(image: &TrayIconImage) -> Vec<Pixmap> {
    let mut argb = Vec::with_capacity(image.rgba.len());
    for pixel in image.rgba.chunks_exact(4) {
        argb.extend_from_slice(&[pixel[3], pixel[0], pixel[1], pixel[2]]);
    }
    let side = |n: u32| i32::try_from(n).unwrap_or(i32::MAX);
    vec![(side(image.width), side(image.height), argb)]
}

/// A host's `x, y`: `0, 0` is what hosts send when they have no position.
fn reported_pointer(x: i32, y: i32) -> Option<ScreenPoint> {
    (x != 0 || y != 0).then_some(ScreenPoint { x, y })
}

fn owned<'a>(value: impl Into<Value<'a>>) -> zbus::fdo::Result<OwnedValue> {
    value
        .into()
        .try_into()
        .map_err(|err: zbus::zvariant::Error| zbus::fdo::Error::Failed(err.to_string()))
}

/// A label with its underscores doubled: dbusmenu reads one as a mnemonic.
fn menu_label(label: &str) -> String {
    label.replace('_', "__")
}

/// The dbusmenu properties of one entry.
fn entry_properties(entry: &TrayMenuEntry) -> zbus::fdo::Result<HashMap<String, OwnedValue>> {
    let mut properties = HashMap::new();
    match entry {
        TrayMenuEntry::Separator => {
            properties.insert("type".to_owned(), owned("separator")?);
        }
        TrayMenuEntry::Item {
            label,
            enabled,
            checked,
            ..
        } => {
            properties.insert("label".to_owned(), owned(menu_label(label))?);
            properties.insert("enabled".to_owned(), owned(*enabled)?);
            if let Some(checked) = checked {
                properties.insert("toggle-type".to_owned(), owned("checkmark")?);
                properties.insert("toggle-state".to_owned(), owned(i32::from(*checked))?);
            }
        }
    }
    Ok(properties)
}

/// The dbusmenu id of the entry at `index`: the root is 0.
fn menu_id(index: usize) -> i32 {
    i32::try_from(index + 1).unwrap_or(i32::MAX)
}

fn entry_of(menu: &[TrayMenuEntry], id: i32) -> Option<&TrayMenuEntry> {
    usize::try_from(id).ok()?.checked_sub(1).and_then(|index| menu.get(index))
}

/// The menu's layout node: `(id, properties, children)`, the children each
/// a variant holding the same structure.
type LayoutNode = (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>);

fn layout(menu: &[TrayMenuEntry], parent: i32) -> zbus::fdo::Result<LayoutNode> {
    if parent != 0 {
        // A flat menu: an item has no children.
        let entry = entry_of(menu, parent)
            .ok_or_else(|| zbus::fdo::Error::InvalidArgs(format!("no menu item {parent}")))?;
        return Ok((parent, entry_properties(entry)?, Vec::new()));
    }
    let mut root = HashMap::new();
    root.insert("children-display".to_owned(), owned("submenu")?);
    let mut children = Vec::with_capacity(menu.len());
    for (index, entry) in menu.iter().enumerate() {
        let structure = StructureBuilder::new()
            .add_field(menu_id(index))
            .add_field(entry_properties(entry)?)
            .add_field(Vec::<OwnedValue>::new())
            .build()
            .map_err(|err| zbus::fdo::Error::Failed(err.to_string()))?;
        children.push(owned(structure)?);
    }
    Ok((0, root, children))
}

/// The action of a menu click: the entry's, with the popup anchored at the
/// last pointer the host reported.
fn menu_click_action(shown: &Shown, id: i32) -> Option<TrayAction> {
    let TrayMenuEntry::Item { id: entry, .. } = entry_of(&shown.menu, id)? else {
        return None;
    };
    action_for_tray_input(&TrayInput::MenuItem { id: entry.clone() }).map(|action| {
        action.with_anchor(TrayAnchor {
            icon: None,
            pointer: shown.pointer,
        })
    })
}

struct Item {
    shown: SharedShown,
    actions: mpsc::Sender<TrayAction>,
}

#[interface(name = "org.kde.StatusNotifierItem")]
impl Item {
    #[zbus(property)]
    fn category(&self) -> String {
        "ApplicationStatus".to_owned()
    }

    #[zbus(property)]
    fn id(&self) -> String {
        "agent-harbor".to_owned()
    }

    #[zbus(property)]
    fn title(&self) -> String {
        "Agent Harbor".to_owned()
    }

    #[zbus(property)]
    fn status(&self) -> String {
        "Active".to_owned()
    }

    #[zbus(property)]
    fn window_id(&self) -> i32 {
        0
    }

    #[zbus(property)]
    fn icon_name(&self) -> String {
        String::new()
    }

    #[zbus(property)]
    fn icon_pixmap(&self) -> Vec<Pixmap> {
        lock(&self.shown).pixmap.clone()
    }

    #[zbus(property)]
    fn overlay_icon_name(&self) -> String {
        String::new()
    }

    #[zbus(property)]
    fn attention_icon_name(&self) -> String {
        String::new()
    }

    /// `(icon name, icon pixmaps, title, description)`.
    #[zbus(property)]
    fn tool_tip(&self) -> (String, Vec<Pixmap>, String, String) {
        (
            String::new(),
            Vec::new(),
            lock(&self.shown).tooltip.clone(),
            String::new(),
        )
    }

    /// The item has a primary action (the popup); the menu is secondary.
    #[zbus(property)]
    fn item_is_menu(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn menu(&self) -> OwnedObjectPath {
        ObjectPath::from_static_str_unchecked(MENU_PATH).into()
    }

    /// The primary click: toggles the Fleet popup at the pointer.
    fn activate(&self, x: i32, y: i32) {
        let pointer = reported_pointer(x, y);
        if pointer.is_some() {
            lock(&self.shown).pointer = pointer;
        }
        let click = TrayInput::IconClick {
            button: TrayMouseButton::Left,
            state: TrayMouseButtonState::Up,
        };
        if let Some(action) = action_for_tray_input(&click) {
            let _ = self.actions.send(action.with_anchor(TrayAnchor {
                icon: None,
                pointer,
            }));
        }
    }

    /// The middle click does nothing, as on the other platforms.
    fn secondary_activate(&self, _x: i32, _y: i32) {}

    /// The secondary click on hosts that ask the item for its menu: the
    /// item asks the host to show the dbusmenu it exports
    /// (`ItemActivationRequested` on the root), as the process draws no menu
    /// of its own.
    ///
    /// Known gap (STL-M13 verification, medium): hosts that read the
    /// exported `Menu` (Plasma, Waybar, the GNOME AppIndicator extension, the
    /// Xfce panel) show it themselves on a secondary click and never call
    /// `ContextMenu`. A host that does call it while using no dbusmenu
    /// client gets only this signal, which it may ignore (Plasma's
    /// DBusMenuImporter ignores id 0), so there the right click shows no
    /// menu and the menu's items (Quit among them) are out of reach. The
    /// process deliberately draws no menu window of its own; STL-M17 checks
    /// the real hosts.
    async fn context_menu(
        &self,
        x: i32,
        y: i32,
        #[zbus(connection)] connection: &zbus::Connection,
    ) -> zbus::fdo::Result<()> {
        if let Some(pointer) = reported_pointer(x, y) {
            lock(&self.shown).pointer = Some(pointer);
        }
        let emitter = SignalEmitter::new(connection, MENU_PATH)?;
        Menu::item_activation_requested(&emitter, 0, 0).await?;
        Ok(())
    }

    fn scroll(&self, _delta: i32, _orientation: String) {}

    #[zbus(signal)]
    async fn new_icon(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn new_tool_tip(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}

struct Menu {
    shown: SharedShown,
    actions: mpsc::Sender<TrayAction>,
}

#[interface(name = "com.canonical.dbusmenu")]
impl Menu {
    fn get_layout(
        &self,
        parent_id: i32,
        _recursion_depth: i32,
        _property_names: Vec<String>,
    ) -> zbus::fdo::Result<(u32, LayoutNode)> {
        let shown = lock(&self.shown);
        Ok((shown.revision, layout(&shown.menu, parent_id)?))
    }

    fn get_group_properties(
        &self,
        ids: Vec<i32>,
        _property_names: Vec<String>,
    ) -> zbus::fdo::Result<Vec<(i32, HashMap<String, OwnedValue>)>> {
        let shown = lock(&self.shown);
        let mut found = Vec::new();
        for id in ids {
            if let Some(entry) = entry_of(&shown.menu, id) {
                found.push((id, entry_properties(entry)?));
            }
        }
        Ok(found)
    }

    fn get_property(&self, id: i32, name: String) -> zbus::fdo::Result<OwnedValue> {
        let shown = lock(&self.shown);
        let entry = entry_of(&shown.menu, id)
            .ok_or_else(|| zbus::fdo::Error::InvalidArgs(format!("no menu item {id}")))?;
        entry_properties(entry)?
            .remove(&name)
            .ok_or_else(|| zbus::fdo::Error::InvalidArgs(format!("no property {name}")))
    }

    fn event(&self, id: i32, event_id: String, _data: OwnedValue, _timestamp: u32) {
        if event_id != "clicked" {
            return;
        }
        let action = menu_click_action(&lock(&self.shown), id);
        if let Some(action) = action {
            let _ = self.actions.send(action);
        }
    }

    /// Returns the ids that are not in the menu.
    fn event_group(&self, events: Vec<(i32, String, OwnedValue, u32)>) -> Vec<i32> {
        let mut unknown = Vec::new();
        for (id, event_id, data, timestamp) in events {
            if entry_of(&lock(&self.shown).menu, id).is_none() {
                unknown.push(id);
                continue;
            }
            self.event(id, event_id, data, timestamp);
        }
        unknown
    }

    /// The menu is always current: no update is needed before it shows.
    fn about_to_show(&self, _id: i32) -> bool {
        false
    }

    fn about_to_show_group(&self, _ids: Vec<i32>) -> (Vec<i32>, Vec<i32>) {
        (Vec::new(), Vec::new())
    }

    #[zbus(property)]
    fn version(&self) -> u32 {
        3
    }

    #[zbus(property)]
    fn text_direction(&self) -> String {
        "ltr".to_owned()
    }

    #[zbus(property)]
    fn status(&self) -> String {
        "normal".to_owned()
    }

    #[zbus(property)]
    fn icon_theme_path(&self) -> Vec<String> {
        Vec::new()
    }

    #[zbus(signal)]
    async fn layout_updated(
        emitter: &SignalEmitter<'_>,
        revision: u32,
        parent: i32,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn item_activation_requested(
        emitter: &SignalEmitter<'_>,
        id: i32,
        timestamp: u32,
    ) -> zbus::Result<()>;
}

/// Puts the model's current frame and menu in `shown` and tells the host
/// what changed. Returns when the next animation frame is due.
async fn redraw(
    connection: &zbus::Connection,
    model: &mut TrayModel,
    shown: &SharedShown,
) -> Option<Duration> {
    let render = model.render(unix_now_ms());
    let pixmap = argb_pixmap(&render.image);
    let menu = tray_menu_entries(&model.menu_sections());
    let (icon_changed, tooltip_changed, menu_revision) = {
        let mut shown = lock(shown);
        let icon_changed = shown.pixmap != pixmap;
        let tooltip_changed = shown.tooltip != render.tooltip;
        let menu_changed = shown.menu != menu;
        shown.pixmap = pixmap;
        shown.tooltip = render.tooltip;
        if menu_changed {
            shown.menu = menu;
            shown.revision = shown.revision.wrapping_add(1);
        }
        (
            icon_changed,
            tooltip_changed,
            menu_changed.then_some(shown.revision),
        )
    };
    let result: zbus::Result<()> = async {
        let item = SignalEmitter::new(connection, ITEM_PATH)?;
        if icon_changed {
            Item::new_icon(&item).await?;
        }
        if tooltip_changed {
            Item::new_tool_tip(&item).await?;
        }
        if let Some(revision) = menu_revision {
            Menu::layout_updated(&SignalEmitter::new(connection, MENU_PATH)?, revision, 0).await?;
        }
        Ok(())
    }
    .await;
    if let Err(err) = result {
        crate::write_diagnostic(format_args!("ah-background tray: {err}"));
    }
    render.next_frame_in
}

/// What the session bus says about a StatusNotifierWatcher when the tray
/// starts: the input of [`linux_tray_backend`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WatcherProbe {
    /// The bus has an owner for `org.kde.StatusNotifierWatcher`.
    Running,
    /// Nothing owns the name, but the bus can start a service for it (a
    /// D-Bus activation file names it).
    Activatable,
    /// Nothing owns the name and nothing can start it.
    Absent,
    /// There is no usable session bus (none to connect to, or it does not
    /// answer); the reason, for the diagnostic.
    NoSessionBus(String),
}

/// Which Linux tray the process shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LinuxTrayBackend {
    /// This process's own StatusNotifierItem ([`install`]).
    OwnItem,
    /// `tray-icon`'s libappindicator item on a GTK thread
    /// (`crate::tray_appindicator`): menu only, shown on XEmbed-only trays
    /// through libappindicator's XEmbed fallback.
    AppIndicator,
}

impl std::fmt::Display for LinuxTrayBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::OwnItem => "own StatusNotifierItem",
            Self::AppIndicator => "libappindicator fallback",
        })
    }
}

/// The tray for what the session bus offers (specs/Fleet-Balance/Fleet-Popup.md
/// § Opening and closing, the decision of 2026-11-27): the process's own item
/// whenever a StatusNotifierWatcher can receive it, else the libappindicator
/// item, which keeps the icon on XEmbed-only trays (i3bar, awesome, tint2,
/// stalonetray, the dwm systray).
///
/// A watcher that is D-Bus activatable but not running counts as present:
/// registering the item (a method call to the watcher's name) makes the bus
/// start it, so the own item reaches a host. Choosing the fallback there
/// would give up the primary click for a host that would have appeared.
pub(crate) fn linux_tray_backend(probe: &WatcherProbe) -> LinuxTrayBackend {
    match probe {
        WatcherProbe::Running | WatcherProbe::Activatable => LinuxTrayBackend::OwnItem,
        WatcherProbe::Absent | WatcherProbe::NoSessionBus(_) => LinuxTrayBackend::AppIndicator,
    }
}

impl std::fmt::Display for WatcherProbe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Running => write!(f, "a StatusNotifierWatcher is running"),
            Self::Activatable => write!(
                f,
                "a StatusNotifierWatcher is D-Bus activatable (registering starts it)"
            ),
            Self::Absent => write!(f, "no StatusNotifierWatcher on the session bus"),
            Self::NoSessionBus(reason) => write!(f, "no usable session bus: {reason}"),
        }
    }
}

/// How long the probe waits for the session bus. It runs once, while the
/// tray starts; a bus that does not answer in this time is treated as no bus,
/// so a wedged bus cannot keep the tray from appearing at all.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

async fn probe_session_bus() -> WatcherProbe {
    let probe = async {
        let connection = zbus::Connection::session().await?;
        let dbus = zbus::fdo::DBusProxy::new(&connection).await?;
        let watcher = zbus::names::BusName::try_from(WATCHER_NAME)?;
        if dbus.name_has_owner(watcher).await? {
            return Ok::<_, zbus::Error>(WatcherProbe::Running);
        }
        let activatable = dbus.list_activatable_names().await?;
        Ok(
            if activatable.iter().any(|name| name.as_str() == WATCHER_NAME) {
                WatcherProbe::Activatable
            } else {
                WatcherProbe::Absent
            },
        )
    };
    match tokio::time::timeout(PROBE_TIMEOUT, probe).await {
        Ok(Ok(probe)) => probe,
        Ok(Err(err)) => WatcherProbe::NoSessionBus(err.to_string()),
        Err(_) => {
            WatcherProbe::NoSessionBus(format!("no answer within {} s", PROBE_TIMEOUT.as_secs()))
        }
    }
}

/// Asks the session bus whether a StatusNotifierWatcher is there, on a
/// thread of its own (the caller may be on a thread that already runs an
/// async runtime, or on the UI thread).
pub(crate) fn probe_watcher() -> WatcherProbe {
    let probe =
        std::thread::Builder::new()
            .name("ah-background-tray-probe".to_owned())
            .spawn(
                || match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                    Ok(runtime) => runtime.block_on(probe_session_bus()),
                    Err(err) => {
                        WatcherProbe::NoSessionBus(format!("no runtime for the probe: {err}"))
                    }
                },
            );
    match probe.map(std::thread::JoinHandle::join) {
        Ok(Ok(probe)) => probe,
        Ok(Err(_)) => WatcherProbe::NoSessionBus("the probe thread panicked".to_owned()),
        Err(err) => WatcherProbe::NoSessionBus(format!("cannot start the probe thread: {err}")),
    }
}

async fn register_with_watcher(connection: &zbus::Connection, service: &str) -> zbus::Result<()> {
    connection
        .call_method(
            Some(WATCHER_NAME),
            WATCHER_PATH,
            Some(WATCHER_NAME),
            "RegisterStatusNotifierItem",
            &(service,),
        )
        .await?;
    Ok(())
}

/// Registers the item now, and again each time a watcher (re)appears (a
/// desktop shell restarting, or a tray extension enabled after login).
async fn keep_registered(connection: zbus::Connection, service: String) {
    let watched = async {
        let dbus = zbus::fdo::DBusProxy::new(&connection).await?;
        dbus.receive_name_owner_changed_with_args(&[(0, WATCHER_NAME)]).await
    }
    .await;
    if let Err(err) = register_with_watcher(&connection, &service).await {
        crate::write_diagnostic(format_args!(
            "ah-background tray: no StatusNotifierWatcher yet ({err}); the icon appears when a tray host starts"
        ));
    }
    let mut changes = match watched {
        Ok(changes) => changes,
        Err(err) => {
            crate::write_diagnostic(format_args!(
                "ah-background tray: cannot follow the StatusNotifierWatcher: {err}"
            ));
            return;
        }
    };
    while let Some(change) = changes.next().await {
        let appeared = change.args().is_ok_and(|args| args.new_owner().is_some());
        if appeared {
            if let Err(err) = register_with_watcher(&connection, &service).await {
                crate::write_diagnostic(format_args!(
                    "ah-background tray: registering with the new StatusNotifierWatcher: {err}"
                ));
            }
        }
    }
}

async fn serve(
    actions: mpsc::Sender<TrayAction>,
    mut updates: Option<tokio::sync::mpsc::UnboundedReceiver<TrayUpdate>>,
    mut model: TrayModel,
    ready: mpsc::Sender<anyhow::Result<()>>,
) {
    let shown = SharedShown::default();
    let service = format!("org.kde.StatusNotifierItem-{}-1", std::process::id());
    let connection = async {
        zbus::connection::Builder::session()?
            .name(service.as_str())?
            .serve_at(
                ITEM_PATH,
                Item {
                    shown: Arc::clone(&shown),
                    actions: actions.clone(),
                },
            )?
            .serve_at(
                MENU_PATH,
                Menu {
                    shown: Arc::clone(&shown),
                    actions,
                },
            )?
            .build()
            .await
    }
    .await;
    let connection = match connection {
        Ok(connection) => connection,
        Err(err) => {
            let _ = ready.send(Err(
                anyhow!(err).context("exporting the tray item on the session bus")
            ));
            return;
        }
    };
    let mut next_frame = redraw(&connection, &mut model, &shown).await;
    tokio::spawn(keep_registered(connection.clone(), service));
    let _ = ready.send(Ok(()));

    loop {
        let frame = async {
            match next_frame {
                Some(delay) => tokio::time::sleep(delay).await,
                None => std::future::pending().await,
            }
        };
        let update = async {
            match updates.as_mut() {
                Some(updates) => updates.recv().await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            update = update => match update {
                Some(update) => model.apply(update, unix_now_ms()),
                // The sender is gone: the icon keeps its last state.
                None => updates = None,
            },
            () = frame => {}
        }
        next_frame = redraw(&connection, &mut model, &shown).await;
    }
}

/// Starts the tray on its own thread; returns once the item is on the bus.
pub(crate) fn install(
    actions: mpsc::Sender<TrayAction>,
    updates_rx: Option<mpsc::Receiver<TrayUpdate>>,
    dark: bool,
    settings: TraySettings,
) -> anyhow::Result<std::thread::JoinHandle<()>> {
    let updates = match updates_rx {
        Some(updates_rx) => {
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            std::thread::Builder::new()
                .name("ah-background-tray-updates".to_owned())
                .spawn(move || {
                    while let Ok(update) = updates_rx.recv() {
                        if tx.send(update).is_err() {
                            break;
                        }
                    }
                })
                .context("failed to spawn tray update forwarder")?;
            Some(rx)
        }
        None => None,
    };
    let (ready_tx, ready_rx) = mpsc::channel();
    let thread = std::thread::Builder::new()
        .name("ah-background-tray-sni".to_owned())
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                Ok(runtime) => runtime,
                Err(err) => {
                    let _ = ready_tx.send(Err(anyhow!(err).context("creating the tray runtime")));
                    return;
                }
            };
            runtime.block_on(serve(
                actions,
                updates,
                TrayModel::new(dark, settings),
                ready_tx,
            ));
        })
        .context("failed to spawn the Linux tray thread")?;
    ready_rx
        .recv()
        .context("the Linux tray thread exited before reporting readiness")??;
    Ok(thread)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tray::{TRAY_MENU_FLEET_OVERVIEW_ID, TRAY_MENU_QUIT_ID, TrayMenuSections};

    #[test]
    fn test_linux_tray_backend_selection() {
        // A running watcher, or one the bus starts on registration: the own item.
        assert_eq!(
            linux_tray_backend(&WatcherProbe::Running),
            LinuxTrayBackend::OwnItem
        );
        assert_eq!(
            linux_tray_backend(&WatcherProbe::Activatable),
            LinuxTrayBackend::OwnItem
        );
        // None, or no bus at all: the libappindicator item.
        assert_eq!(
            linux_tray_backend(&WatcherProbe::Absent),
            LinuxTrayBackend::AppIndicator
        );
        assert_eq!(
            linux_tray_backend(&WatcherProbe::NoSessionBus("refused".to_owned())),
            LinuxTrayBackend::AppIndicator
        );
    }

    #[test]
    fn pixmap_is_argb_in_network_order() {
        let image = TrayIconImage {
            rgba: vec![0x10, 0x20, 0x30, 0x40, 0xa0, 0xb0, 0xc0, 0xd0],
            width: 2,
            height: 1,
        };
        assert_eq!(
            argb_pixmap(&image),
            vec![(2, 1, vec![0x40, 0x10, 0x20, 0x30, 0xd0, 0xa0, 0xb0, 0xc0])]
        );
    }

    #[test]
    fn a_host_without_a_position_sends_the_origin() {
        assert_eq!(reported_pointer(0, 0), None);
        assert_eq!(reported_pointer(0, 7), Some(ScreenPoint { x: 0, y: 7 }));
    }

    #[test]
    fn layout_lists_the_menu_and_clicks_map_to_its_actions() {
        let menu = tray_menu_entries(&TrayMenuSections::default());
        let (root, properties, children) = layout(&menu, 0).expect("layout");
        assert_eq!(root, 0);
        assert!(properties.contains_key("children-display"));
        assert_eq!(children.len(), menu.len());
        let first = entry_properties(&menu[0]).expect("properties");
        assert_eq!(
            first.get("label").and_then(|v| String::try_from(v.clone()).ok()).as_deref(),
            Some("Fleet overview…")
        );
        let separator = menu.iter().position(|e| *e == TrayMenuEntry::Separator).expect("one");
        let properties = entry_properties(&menu[separator]).expect("properties");
        assert_eq!(
            properties.get("type").and_then(|v| String::try_from(v.clone()).ok()).as_deref(),
            Some("separator")
        );
        assert_eq!(menu_label("a_b"), "a__b");

        let shown = Shown {
            menu: menu.clone(),
            pointer: Some(ScreenPoint { x: 5, y: 6 }),
            ..Shown::default()
        };
        assert!(matches!(
            &menu[0],
            TrayMenuEntry::Item { id, .. } if id == TRAY_MENU_FLEET_OVERVIEW_ID
        ));
        assert_eq!(
            menu_click_action(&shown, menu_id(0)),
            Some(TrayAction::OpenPopup(TrayAnchor {
                icon: None,
                pointer: Some(ScreenPoint { x: 5, y: 6 }),
            }))
        );
        let quit = menu
            .iter()
            .position(|e| matches!(e, TrayMenuEntry::Item { id, .. } if id == TRAY_MENU_QUIT_ID))
            .expect("quit");
        assert_eq!(
            menu_click_action(&shown, menu_id(quit)),
            Some(TrayAction::Quit)
        );
        assert_eq!(
            menu_click_action(&shown, 0),
            None,
            "the root is not an item"
        );
        assert_eq!(menu_click_action(&shown, menu_id(menu.len())), None);
        assert_eq!(menu_click_action(&shown, menu_id(separator)), None);
    }
}
