// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! STL-M1: under a session bus and Xvfb, the production `ah-background`
//! registers a StatusNotifierItem with a StatusNotifierWatcher and its menu
//! (the dbusmenu the item exports) lists the entries of the Tier 1 menu
//! (specs/Agent-Harbor-GUI.md "Tooltip + context menu").
//!
//! Follows the BPP-M2b pattern of `linux_dbus_runtime.rs` (real Xvfb, real
//! `dbus-daemon`, the production binary, owned processes killed afterwards).
//!
//! Mocks, and why: the StatusNotifierWatcher is a test service on the private
//! bus. A desktop's watcher (the shell or an extension) is exactly what a bare
//! CI host lacks, and the item only registers when a watcher exists; the test
//! implements the watcher's two methods and records the registration, and then
//! talks to the item and its menu over the bus as a real host would. The tray,
//! the menu and the bus are not mocked.
//!
//! STL-M13 adds the host's side: the test sends `Activate` and
//! `ContextMenu` as a desktop's tray host does, and watches the popup window
//! appear on the private Xvfb and the item ask for its menu to be shown. The
//! test host is a real D-Bus peer on a real (private) bus, not a mock of the
//! item: everything it observes is what the production binary put on the
//! bus and on the display.
//!
//! STL-M13 round B (the decision of 2026-11-27 in Fleet-Popup.md § Opening
//! and closing) adds the desktops without a StatusNotifierWatcher. Further
//! stand-ins, and why:
//! - The XEmbed tray manager is this test: it owns `_NET_SYSTEM_TRAY_S0` on
//!   the session's Xvfb and announces it as the System Tray Protocol says, as
//!   i3bar, tint2 or stalonetray do. A real XEmbed-only bar needs a window
//!   manager and a desktop session the host does not have. Like a real tray,
//!   the test embeds each icon that asks to dock (`SYSTEM_TRAY_REQUEST_DOCK`):
//!   it reparents the window, sends `XEMBED_EMBEDDED_NOTIFY` and maps it, and
//!   then checks that the icon is shown inside it as an XEmbed client.
//! - The activatable watcher is a D-Bus activation file on the private bus
//!   whose program exits at once: the bus then lists the name as
//!   activatable, which is all the app's choice reads.
//! - The fallback's menu is read where libappindicator exports it, over
//!   dbusmenu on the private bus, and its first item is clicked there, as an
//!   indicator host would; the menu, libappindicator and the popup are real.
//!
//! Needs `Xvfb`, `dbus-daemon` and libappindicator on the loader path (the
//! dev shell puts it there); it cannot run on macOS. Each test starts
//! its own Xvfb (`-displayfd`, like `scripts/xvfb-run-test.sh` but owned by
//! the test, so a display the session already has is never used).

#![cfg(target_os = "linux")]

use std::{
    collections::HashMap,
    io::{BufRead, BufReader},
    path::Path,
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use zbus::{
    connection::Builder,
    interface,
    message::Header,
    zvariant::{OwnedValue, Value},
};

/// The dbusmenu `GetLayout` reply: the revision and the root item
/// (id, properties, children). Named so the type stays readable.
type DbusMenuLayout = (u32, (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>));

/// The registrations the watcher received: `(sender, argument)`.
#[derive(Clone, Default)]
struct Registrations(Arc<Mutex<Vec<(String, String)>>>);

struct Watcher {
    registrations: Registrations,
}

#[interface(name = "org.kde.StatusNotifierWatcher")]
impl Watcher {
    async fn register_status_notifier_item(
        &self,
        service: String,
        #[zbus(header)] header: Header<'_>,
    ) {
        let sender = header.sender().map(ToString::to_string).unwrap_or_default();
        self.registrations.0.lock().expect("registrations").push((sender, service));
    }

    async fn register_status_notifier_host(&self, _service: String) {}

    #[zbus(property)]
    async fn is_status_notifier_host_registered(&self) -> bool {
        true
    }

    #[zbus(property)]
    async fn protocol_version(&self) -> i32 {
        0
    }

    #[zbus(property)]
    async fn registered_status_notifier_items(&self) -> Vec<String> {
        self.registrations
            .0
            .lock()
            .expect("registrations")
            .iter()
            .map(|(_, service)| service.clone())
            .collect()
    }
}

/// Kills the processes the test started, whatever happens.
struct Owned(Vec<Child>);

impl Drop for Owned {
    fn drop(&mut self) {
        for child in self.0.iter_mut().rev() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn wait_for<T>(label: &str, timeout: Duration, mut check: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(value) = check() {
            return value;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {label}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The text of a string value, through any variant wrapping.
fn unwrap_value<'a, 'b>(value: &'b Value<'a>) -> &'b Value<'a> {
    match value {
        Value::Value(inner) => unwrap_value(inner),
        other => other,
    }
}

fn string_of(value: &Value<'_>) -> Option<String> {
    match unwrap_value(value) {
        Value::Str(text) => Some(text.to_string()),
        _ => None,
    }
}

/// Collect `(label, type)` of every item of a dbusmenu layout, depth first.
/// A layout node is `(id: i32, properties: a{sv}, children: av)`.
fn collect_menu(node: &Value<'_>, out: &mut Vec<(String, String)>) {
    let Value::Structure(structure) = unwrap_value(node) else {
        return;
    };
    let fields = structure.fields();
    if fields.len() != 3 {
        return;
    }
    if let Value::Dict(properties) = unwrap_value(&fields[1]) {
        let get = |key: &str| {
            properties
                .iter()
                .find(|(k, _)| string_of(k).as_deref() == Some(key))
                .and_then(|(_, v)| string_of(v))
        };
        let kind = get("type").unwrap_or_else(|| "standard".to_owned());
        let label = get("label").unwrap_or_default();
        if !label.is_empty() || kind == "separator" {
            out.push((label.replace('_', ""), kind));
        }
    }
    if let Value::Array(children) = unwrap_value(&fields[2]) {
        for child in children.iter() {
            collect_menu(child, out);
        }
    }
}

fn start_xvfb(scratch: &Path) -> (Child, String) {
    let mut xvfb = Command::new("Xvfb")
        .args([
            "-displayfd",
            "1",
            "-screen",
            "0",
            "1024x768x24",
            "-nolisten",
            "tcp",
            "-noreset",
            "-ac",
        ])
        .stdout(Stdio::piped())
        .stderr(std::fs::File::create(scratch.join("xvfb.log")).expect("xvfb log"))
        .spawn()
        .expect("start Xvfb (the Linux host needs it)");
    // `-displayfd 1` writes the chosen display number to stdout.
    let mut line = String::new();
    BufReader::new(xvfb.stdout.take().expect("xvfb stdout"))
        .read_line(&mut line)
        .expect("read the display number");
    let number = line.trim().to_owned();
    assert!(
        number.chars().all(|c| c.is_ascii_digit()) && !number.is_empty(),
        "display {number:?}"
    );
    (xvfb, format!(":{number}"))
}

/// What answers for `org.kde.StatusNotifierWatcher` on the private bus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WatcherOnBus {
    /// The test watcher owns the name.
    Running,
    /// Nothing owns the name, but the bus has an activation file for it
    /// (whose program fails to start, so the name stays unowned).
    Activatable,
    /// Nothing owns or can start it: an XEmbed-only desktop.
    Absent,
}

/// A private Xvfb and session bus, the test's connection to that bus (the
/// watcher, when there is one) and, once launched, the production binary.
struct Session {
    _scratch: tempfile::TempDir,
    dir: std::path::PathBuf,
    owned: Owned,
    connection: zbus::Connection,
    registrations: Registrations,
    bus_address: String,
    display: String,
}

impl Session {
    fn log(&self) -> String {
        std::fs::read_to_string(self.dir.join("background.log")).unwrap_or_default()
    }

    /// Fails the test with the app's log when the app has exited.
    fn assert_app_running(&mut self, before: &str) {
        if let Ok(Some(status)) = self.owned.0.last_mut().expect("app").try_wait() {
            panic!(
                "ah-background exited ({status}) before {before}:\n{}",
                self.log()
            );
        }
    }

    /// Starts the production binary, with every piece of state in the
    /// scratch dir and no microphone.
    fn launch_app(&mut self) {
        let dir = self.dir.as_path();
        let log = std::fs::File::create(dir.join("background.log")).expect("app log");
        let app = Command::new(env!("CARGO_BIN_EXE_ah-background"))
            .env_remove("TMUX")
            .env_remove("WAYLAND_DISPLAY")
            .env("DISPLAY", &self.display)
            .env("DBUS_SESSION_BUS_ADDRESS", &self.bus_address)
            .env(
                "DBUS_SYSTEM_BUS_ADDRESS",
                format!("unix:path={}/no-system-bus", dir.display()),
            )
            .env("HOME", dir.join("home"))
            .env("XDG_CONFIG_HOME", dir.join("config"))
            .env("XDG_DATA_HOME", dir.join("data"))
            .env("XDG_STATE_HOME", dir.join("state"))
            .env("XDG_CACHE_HOME", dir.join("cache"))
            .env("XDG_RUNTIME_DIR", dir)
            .env("AH_BACKGROUND_ALWAYS_ON_AUDIO", "0")
            .env("AH_DAEMON_PID_FILE", dir.join("server.pid"))
            .env("AH_DAEMON_CONTROL_SOCK", dir.join("control.sock"))
            .env(
                "AH_BACKGROUND_INSTANCE_LOCK",
                dir.join("ah-background.lock"),
            )
            .env("SLINT_BACKEND", "winit-skia-software")
            .env("LIBGL_ALWAYS_SOFTWARE", "1")
            .env("PULSE_SERVER", format!("unix:{}/no-audio", dir.display()))
            .env("RUST_BACKTRACE", "1")
            .stdout(log.try_clone().expect("log handle"))
            .stderr(log)
            .spawn()
            .expect("start ah-background");
        self.owned.0.push(app);
    }

    /// The line the app logs when it has chosen its tray (`SystemTray::install`).
    async fn tray_backend_line(&mut self) -> String {
        let deadline = Instant::now() + Duration::from_secs(45);
        loop {
            if let Some(line) =
                self.log().lines().find(|line| line.starts_with(TRAY_BACKEND_PREFIX))
            {
                return line.to_owned();
            }
            self.assert_app_running("choosing its tray");
            assert!(
                Instant::now() < deadline,
                "the app never said which tray it chose (no {TRAY_BACKEND_PREFIX:?} line)\napp log:\n{}",
                self.log()
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

/// The start of the diagnostic `SystemTray::install` writes on Linux.
const TRAY_BACKEND_PREFIX: &str = "ah-background tray backend: ";

async fn start_session(watcher: WatcherOnBus) -> Session {
    let scratch = tempfile::Builder::new()
        .prefix("stl-m1-sni-")
        .tempdir_in("/tmp")
        .expect("scratch dir");
    let dir = scratch.path().to_path_buf();
    let mut owned = Owned(Vec::new());

    let (xvfb, display) = start_xvfb(&dir);
    owned.0.push(xvfb);

    // An activatable watcher: an activation file whose program exits at
    // once, so the bus lists the name as activatable and never gets an
    // owner for it.
    let services = dir.join("services");
    std::fs::create_dir_all(&services).expect("service dir");
    if watcher == WatcherOnBus::Activatable {
        let program = dir.join("no-watcher.sh");
        std::fs::write(&program, "#!/bin/sh\nexit 1\n").expect("activation program");
        let mut permissions = std::fs::metadata(&program).expect("program").permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o755);
        std::fs::set_permissions(&program, permissions).expect("program mode");
        std::fs::write(
            services.join("org.kde.StatusNotifierWatcher.service"),
            format!(
                "[D-BUS Service]\nName=org.kde.StatusNotifierWatcher\nExec={}\n",
                program.display()
            ),
        )
        .expect("activation file");
    }

    let bus_socket = dir.join("bus");
    let bus_config = dir.join("bus.conf");
    std::fs::write(
        &bus_config,
        format!(
            "<busconfig><type>session</type><listen>unix:path={}</listen><auth>EXTERNAL</auth>\
             <servicedir>{}</servicedir>\
             <policy context=\"default\"><allow send_destination=\"*\" eavesdrop=\"true\"/>\
             <allow eavesdrop=\"true\"/><allow own=\"*\"/></policy></busconfig>",
            bus_socket.display(),
            services.display()
        ),
    )
    .expect("bus config");
    owned.0.push(
        Command::new("dbus-daemon")
            .args(["--nofork", "--config-file"])
            .arg(&bus_config)
            .stderr(std::fs::File::create(dir.join("dbus.log")).expect("dbus log"))
            .spawn()
            .expect("start dbus-daemon"),
    );
    wait_for("the private session bus", Duration::from_secs(20), || {
        bus_socket.exists().then_some(())
    });
    let bus_address = format!("unix:path={}", bus_socket.display());

    // The test watcher, on the private bus, when the session has one.
    let registrations = Registrations::default();
    let builder = Builder::address(bus_address.as_str()).expect("bus address");
    let builder = if watcher == WatcherOnBus::Running {
        builder
            .name("org.kde.StatusNotifierWatcher")
            .expect("watcher name")
            .serve_at(
                "/StatusNotifierWatcher",
                Watcher {
                    registrations: registrations.clone(),
                },
            )
            .expect("serve the watcher")
    } else {
        builder
    };
    let connection = builder.build().await.expect("connect to the private bus");

    Session {
        dir,
        _scratch: scratch,
        owned,
        connection,
        registrations,
        bus_address,
        display,
    }
}

/// The production binary with its tray registered on a private bus: the
/// session and the item's address.
struct TrayUnderTest {
    session: Session,
    service: String,
    item_path: String,
}

impl std::ops::Deref for TrayUnderTest {
    type Target = Session;

    fn deref(&self) -> &Session {
        &self.session
    }
}

impl TrayUnderTest {
    async fn item(&self) -> zbus::Proxy<'static> {
        zbus::Proxy::new(
            &self.connection,
            self.service.clone(),
            self.item_path.clone(),
            "org.kde.StatusNotifierItem",
        )
        .await
        .expect("item proxy")
    }

    /// The item's dbusmenu object path (its `Menu` property).
    async fn menu_path(&self) -> String {
        let menu_path: zbus::zvariant::OwnedObjectPath = self
            .item()
            .await
            .get_property("Menu")
            .await
            .expect("the item names a menu object");
        menu_path.to_string()
    }

    /// `(id, label, type)` of every top-level menu item, in order.
    async fn menu(&self) -> Vec<(i32, String, String)> {
        dbusmenu_entries(&self.connection, &self.service, &self.menu_path().await)
            .await
            .expect("GetLayout on the item's menu")
    }
}

/// `(id, label, type)` of every top-level item of the dbusmenu at
/// `service`/`path`, in order.
async fn dbusmenu_entries(
    connection: &zbus::Connection,
    service: &str,
    path: &str,
) -> zbus::Result<Vec<(i32, String, String)>> {
    let reply = connection
        .call_method(
            Some(service),
            path,
            Some("com.canonical.dbusmenu"),
            "GetLayout",
            &(0i32, -1i32, Vec::<&str>::new()),
        )
        .await?;
    let (_revision, (_root_id, _root_properties, children)): DbusMenuLayout =
        reply.body().deserialize()?;
    let mut entries = Vec::new();
    for child in &children {
        let mut one = Vec::new();
        collect_menu(child, &mut one);
        let id = match unwrap_value(child) {
            Value::Structure(structure) => match unwrap_value(&structure.fields()[0]) {
                Value::I32(id) => *id,
                _ => -1,
            },
            _ => -1,
        };
        if let Some((label, kind)) = one.into_iter().next() {
            entries.push((id, label, kind));
        }
    }
    Ok(entries)
}

async fn start_tray() -> TrayUnderTest {
    let mut session = start_session(WatcherOnBus::Running).await;
    session.launch_app();

    // 1. The item registers with the watcher.
    let deadline = Instant::now() + Duration::from_secs(45);
    let (sender, argument) = loop {
        session.assert_app_running("registering a tray item");
        let first = session.registrations.0.lock().expect("registrations").first().cloned();
        if let Some(first) = first {
            break first;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for the item registering with the watcher\napp log:\n{}",
            session.log()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };

    // The item is named by its object path (the sender is then the service)
    // or by `service/path`.
    let (service, item_path) = if argument.starts_with('/') {
        (sender, argument)
    } else if let Some((service, path)) = argument.split_once('/') {
        (service.to_owned(), format!("/{path}"))
    } else {
        (argument, "/StatusNotifierItem".to_owned())
    };

    TrayUnderTest {
        session,
        service,
        item_path,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_linux_status_notifier_item_appears_with_menu() {
    let tray = start_tray().await;
    // The item answers as a StatusNotifierItem, names its menu, and the
    // menu lists the Tier 1 entries.
    let entries = tray.menu().await;
    let labels: Vec<&str> = entries
        .iter()
        .filter(|(_, _, kind)| kind != "separator")
        .map(|(_, label, _)| label.as_str())
        .collect();
    let log = tray.log();
    assert!(
        labels.len() >= 6
            && labels[..3] == ["Fleet overview…", "New Task…", "New Chat…"]
            && labels[labels.len() - 3..]
                == ["Account limits", "Open Agent Harbor", "Quit Agent Harbor"],
        "the menu lists the Tier 1 entries in order (the listening switch and the daemon-fed sections sit between them)\nlabels: {labels:?}\nentries: {entries:?}\napp log:\n{log}"
    );
}

/// Whether a top-level window titled `title` is mapped and viewable on
/// `display` (the private Xvfb; there is no window manager, so the app's
/// windows are children of the root).
fn window_viewable(display: &str, title: &str) -> bool {
    use x11rb::{
        connection::Connection,
        protocol::xproto::{AtomEnum, ConnectionExt, MapState},
    };
    let Ok((conn, screen)) = x11rb::connect(Some(display)) else {
        return false;
    };
    let root = conn.setup().roots[screen].root;
    let Some(tree) = conn.query_tree(root).ok().and_then(|c| c.reply().ok()) else {
        return false;
    };
    let net_wm_name = conn
        .intern_atom(false, b"_NET_WM_NAME")
        .ok()
        .and_then(|c| c.reply().ok())
        .map(|reply| reply.atom);
    tree.children.iter().any(|&window| {
        let viewable = conn
            .get_window_attributes(window)
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some_and(|attributes| attributes.map_state == MapState::VIEWABLE);
        let name = |atom: u32| {
            conn.get_property(false, window, atom, AtomEnum::ANY, 0, 1024)
                .ok()
                .and_then(|c| c.reply().ok())
                .map(|reply| String::from_utf8_lossy(&reply.value).into_owned())
                .unwrap_or_default()
        };
        viewable
            && (name(AtomEnum::WM_NAME.into()) == title
                || net_wm_name.is_some_and(|atom| name(atom) == title))
    })
}

async fn wait_until(label: &str, session: &Session, mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !check() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {label}\napp log:\n{}",
            session.log()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// STL-M13 (Fleet-Popup.md § Opening and closing, Linux row): a
/// StatusNotifierItem host's `Activate` opens the Fleet popup and a second
/// one closes it; `ContextMenu` asks the host to show the item's menu
/// (dbusmenu `ItemActivationRequested`), whose first item, "Fleet
/// overview…", opens the popup.
///
/// The host here is this test: a real D-Bus peer on the private bus that
/// calls the item's methods and reads its menu as a desktop's tray host
/// does. Nothing in the app is faked.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_linux_sni_activate_opens_popup_and_contextmenu_opens_menu() {
    use futures::StreamExt;

    const POPUP_TITLE: &str = "Fleet overview";
    let tray = start_tray().await;
    let item = tray.item().await;
    assert!(
        !window_viewable(&tray.display, POPUP_TITLE),
        "no popup before the click"
    );

    // Activate (a primary click at the pointer, on a top panel): the popup.
    item.call_method("Activate", &(900i32, 5i32))
        .await
        .expect("Activate on the item");
    wait_until("the popup after Activate", &tray, || {
        window_viewable(&tray.display, POPUP_TITLE)
    })
    .await;

    // A second Activate closes it.
    item.call_method("Activate", &(900i32, 5i32))
        .await
        .expect("the second Activate");
    wait_until("the popup to close on the second Activate", &tray, || {
        !window_viewable(&tray.display, POPUP_TITLE)
    })
    .await;

    // ContextMenu: the item asks the host to open its menu.
    let menu_path = tray.menu_path().await;
    let rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface("com.canonical.dbusmenu")
        .expect("interface")
        .member("ItemActivationRequested")
        .expect("member")
        .path(menu_path.as_str())
        .expect("path")
        .build();
    let mut requests = zbus::MessageStream::for_match_rule(rule, &tray.connection, None)
        .await
        .expect("subscribe to ItemActivationRequested");
    item.call_method("ContextMenu", &(900i32, 5i32))
        .await
        .expect("ContextMenu on the item");
    let request = tokio::time::timeout(Duration::from_secs(30), requests.next())
        .await
        .unwrap_or_else(|_| {
            panic!(
                "the item never asked the host to show its menu\napp log:\n{}",
                tray.log()
            )
        })
        .expect("the signal stream")
        .expect("a signal");
    let (root, _timestamp): (i32, u32) = request.body().deserialize().expect("(id, timestamp)");
    assert_eq!(root, 0, "the whole menu (its root) is to be shown");

    // The menu the host shows starts with "Fleet overview…", and choosing it
    // opens the popup.
    let entries = tray.menu().await;
    let (id, label, _) = entries.first().expect("a menu").clone();
    assert_eq!(label, "Fleet overview…", "{entries:?}");
    tray.connection
        .call_method(
            Some(tray.service.as_str()),
            menu_path.as_str(),
            Some("com.canonical.dbusmenu"),
            "Event",
            &(id, "clicked", Value::from(0i32), 0u32),
        )
        .await
        .expect("Event clicked on Fleet overview…");
    wait_until("the popup after Fleet overview…", &tray, || {
        window_viewable(&tray.display, POPUP_TITLE)
    })
    .await;
}

/// STL-M13 round B (Fleet-Popup.md § Opening and closing, decided
/// 2026-11-27): with a StatusNotifierWatcher on the session bus, the tray is
/// this process's own StatusNotifierItem. The app says so, and the item the
/// watcher received is the own one: named `org.kde.StatusNotifierItem-<pid>-1`
/// at `/StatusNotifierItem`, with the popup as its primary action
/// (`ItemIsMenu` false), not libappindicator's menu-only item under
/// `/org/ayatana/NotificationItem`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_linux_tray_uses_own_sni_when_a_watcher_is_present() {
    let mut tray = start_tray().await;
    let line = tray.session.tray_backend_line().await;
    assert_eq!(
        line,
        format!("{TRAY_BACKEND_PREFIX}own StatusNotifierItem (a StatusNotifierWatcher is running)"),
        "app log:\n{}",
        tray.log()
    );
    let pid = tray.session.owned.0.last().expect("app").id();
    let registered = tray.registrations.0.lock().expect("registrations").clone();
    assert_eq!(registered.len(), 1, "one item registered: {registered:?}");
    assert_eq!(
        (tray.service.as_str(), tray.item_path.as_str()),
        (
            format!("org.kde.StatusNotifierItem-{pid}-1").as_str(),
            "/StatusNotifierItem"
        ),
        "the registered item is the process's own (registration {registered:?})"
    );
    let item_is_menu: bool =
        tray.item().await.get_property("ItemIsMenu").await.expect("ItemIsMenu");
    assert!(!item_is_menu, "the own item's primary action is the popup");
}

/// A watcher that the bus can start but that is not running yet counts as
/// present: registering the item starts it (the selection's rule in
/// `tray_sni::linux_tray_backend`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_linux_tray_counts_an_activatable_watcher_as_present() {
    let mut session = start_session(WatcherOnBus::Activatable).await;
    session.launch_app();
    let line = session.tray_backend_line().await;
    assert_eq!(
        line,
        format!(
            "{TRAY_BACKEND_PREFIX}own StatusNotifierItem (a StatusNotifierWatcher is D-Bus activatable (registering starts it))"
        ),
        "app log:\n{}",
        session.log()
    );
}

/// The XEmbed side of an XEmbed-only tray (i3bar, tint2, stalonetray, …):
/// a mapped window that owns `_NET_SYSTEM_TRAY_S<n>`, has announced itself
/// with the `MANAGER` client message, and embeds each icon that asks to dock,
/// as the System Tray Protocol
/// (<https://specifications.freedesktop.org/systemtray-spec/latest/>) and
/// XEmbed (<https://specifications.freedesktop.org/xembed-spec/latest/>)
/// say: the icon window is reparented into the tray, told
/// `XEMBED_EMBEDDED_NOTIFY`, and mapped.
struct XembedTrayManager {
    conn: x11rb::rust_connection::RustConnection,
    window: u32,
    opcode: u32,
    xembed: u32,
    xembed_info: u32,
    /// What the manager saw, in order, for a failure message.
    events: Vec<String>,
}

impl XembedTrayManager {
    fn start(display: &str) -> Self {
        use x11rb::{
            COPY_DEPTH_FROM_PARENT, COPY_FROM_PARENT, CURRENT_TIME,
            connection::Connection,
            protocol::xproto::{
                ClientMessageEvent, ConnectionExt, CreateWindowAux, EventMask, WindowClass,
            },
            wrapper::ConnectionExt as _,
        };
        let (conn, screen) = x11rb::connect(Some(display)).expect("connect to the Xvfb");
        let root = conn.setup().roots[screen].root;
        let atom = |name: &str| {
            conn.intern_atom(false, name.as_bytes())
                .expect("intern_atom")
                .reply()
                .expect("an atom")
                .atom
        };
        let selection = atom(&format!("_NET_SYSTEM_TRAY_S{screen}"));
        let manager = atom("MANAGER");
        let opcode = atom("_NET_SYSTEM_TRAY_OPCODE");
        let xembed = atom("_XEMBED");
        let xembed_info = atom("_XEMBED_INFO");
        // A visible strip, as a panel's tray area is; children that are
        // destroyed are reported to it (SubstructureNotify).
        let window = conn.generate_id().expect("a window id");
        conn.create_window(
            COPY_DEPTH_FROM_PARENT,
            window,
            root,
            0,
            0,
            64,
            24,
            0,
            WindowClass::INPUT_OUTPUT,
            COPY_FROM_PARENT,
            &CreateWindowAux::new().event_mask(EventMask::SUBSTRUCTURE_NOTIFY),
        )
        .expect("create the manager window");
        conn.map_window(window).expect("map the manager window");
        conn.set_selection_owner(window, selection, CURRENT_TIME)
            .expect("take the tray selection");
        let owner = conn
            .get_selection_owner(selection)
            .expect("get_selection_owner")
            .reply()
            .expect("the selection owner")
            .owner;
        assert_eq!(owner, window, "the test owns the tray selection");
        let announce =
            ClientMessageEvent::new(32, root, manager, [CURRENT_TIME, selection, window, 0, 0]);
        conn.send_event(false, root, EventMask::STRUCTURE_NOTIFY, announce)
            .expect("announce the manager");
        conn.sync().expect("sync with the X server");
        Self {
            conn,
            window,
            opcode,
            xembed,
            xembed_info,
            events: Vec::new(),
        }
    }

    /// Handles what has arrived: embeds each window that asks to dock
    /// (`SYSTEM_TRAY_REQUEST_DOCK`, opcode 0) and notes destroyed children.
    /// Returns the windows embedded by this call.
    fn pump(&mut self) -> Vec<u32> {
        use x11rb::{
            CURRENT_TIME,
            connection::Connection,
            protocol::{
                Event,
                xproto::{ClientMessageEvent, ConnectionExt, EventMask},
            },
        };
        /// `XEMBED_EMBEDDED_NOTIFY` (XEmbed, "Message types").
        const XEMBED_EMBEDDED_NOTIFY: u32 = 0;
        let mut embedded = Vec::new();
        while let Some(event) = self.conn.poll_for_event().expect("X events") {
            match event {
                Event::ClientMessage(message)
                    if message.type_ == self.opcode && message.window == self.window =>
                {
                    let data = message.data.as_data32();
                    if data[1] != 0 {
                        continue;
                    }
                    let icon = data[2];
                    self.events.push(format!("dock request {icon:#x}"));
                    let embed = self
                        .conn
                        .reparent_window(icon, self.window, 0, 0)
                        .and_then(|_| {
                            let notify = ClientMessageEvent::new(
                                32,
                                icon,
                                self.xembed,
                                [CURRENT_TIME, XEMBED_EMBEDDED_NOTIFY, 0, self.window, 0],
                            );
                            self.conn.send_event(false, icon, EventMask::NO_EVENT, notify)
                        })
                        .and_then(|_| self.conn.map_window(icon));
                    match embed {
                        Ok(_) => embedded.push(icon),
                        Err(err) => self.events.push(format!("embedding {icon:#x}: {err}")),
                    }
                }
                Event::DestroyNotify(destroyed) => {
                    self.events.push(format!("destroyed {:#x}", destroyed.window));
                }
                Event::Error(err) => self.events.push(format!("X error {err:?}")),
                _ => {}
            }
        }
        let _ = self.conn.flush();
        embedded
    }

    /// Whether `icon` is shown in the tray: a viewable child of the manager
    /// window that carries `_XEMBED_INFO`, as an XEmbed client must.
    fn shows(&self, icon: u32) -> bool {
        use x11rb::protocol::xproto::{AtomEnum, ConnectionExt, MapState};
        let viewable = self
            .conn
            .get_window_attributes(icon)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .is_some_and(|attributes| attributes.map_state == MapState::VIEWABLE);
        let inside = self
            .conn
            .query_tree(icon)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .is_some_and(|tree| tree.parent == self.window);
        let info = self
            .conn
            .get_property(false, icon, self.xembed_info, AtomEnum::ANY, 0, 2)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .is_some_and(|reply| reply.value_len >= 2);
        viewable && inside && info
    }

    /// The names of `window`'s properties, for a failure message.
    fn property_names(&self, window: u32) -> Vec<String> {
        use x11rb::protocol::xproto::ConnectionExt;
        let Some(atoms) =
            self.conn.list_properties(window).ok().and_then(|cookie| cookie.reply().ok())
        else {
            return vec!["(the window is gone)".to_owned()];
        };
        atoms
            .atoms
            .iter()
            .map(|&atom| {
                self.conn
                    .get_atom_name(atom)
                    .ok()
                    .and_then(|cookie| cookie.reply().ok())
                    .map(|reply| String::from_utf8_lossy(&reply.name).into_owned())
                    .unwrap_or_else(|| atom.to_string())
            })
            .collect()
    }
}

/// STL-M13 round B (Fleet-Popup.md § Opening and closing, decided
/// 2026-11-27): with no StatusNotifierWatcher on the session bus, the tray
/// falls back to tray-icon's libappindicator item, and its icon really
/// appears on an XEmbed-only tray: libappindicator's XEmbed fallback asks
/// the tray manager (this test, on the session's own Xvfb) to dock an XEmbed
/// window, which the manager embeds and which is then shown inside it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_linux_tray_falls_back_to_libappindicator_without_a_watcher() {
    let mut session = start_session(WatcherOnBus::Absent).await;
    let mut manager = XembedTrayManager::start(&session.display);
    session.launch_app();

    // Within nextest's 60 s per test.
    let deadline = Instant::now() + Duration::from_secs(45);
    let mut docked = Vec::new();
    let shown = loop {
        docked.extend(manager.pump());
        if let Some(&icon) = docked.iter().rev().find(|&&icon| manager.shows(icon)) {
            break icon;
        }
        session.assert_app_running("docking a tray icon");
        assert!(
            Instant::now() < deadline,
            "no tray icon shown in the XEmbed tray; the manager saw {:?}; last docked window's properties: {:?}\napp log:\n{}",
            manager.events,
            docked.last().map(|&icon| manager.property_names(icon)),
            session.log()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let line = session.tray_backend_line().await;
    assert_eq!(
        line,
        format!(
            "{TRAY_BACKEND_PREFIX}libappindicator fallback (no StatusNotifierWatcher on the session bus)"
        ),
        "app log:\n{}",
        session.log()
    );
    assert!(
        manager.shows(shown),
        "the icon {shown:#x} stays in the tray; the manager saw {:?}",
        manager.events
    );
}

/// libappindicator exports its menu over dbusmenu at
/// `/org/ayatana/NotificationItem/<id>/Menu` whether or not a watcher is
/// there: the `(service, path)` of such a menu on the session's bus, found
/// by introspection (the id is tray-icon's and is not fixed).
async fn libappindicator_menu(
    connection: &zbus::Connection,
    seen: &mut Vec<String>,
) -> Option<(String, String)> {
    const ROOT: &str = "/org/ayatana/NotificationItem";
    // A peer that never answers must not hold the search up.
    const CALL: Duration = Duration::from_secs(3);
    let dbus = zbus::fdo::DBusProxy::new(connection).await.ok()?;
    let own = connection.unique_name().map(ToString::to_string);
    for name in dbus.list_names().await.ok()? {
        let name = name.to_string();
        if !name.starts_with(':') || Some(&name) == own.as_ref() {
            continue;
        }
        let introspected = tokio::time::timeout(
            CALL,
            connection.call_method(
                Some(name.as_str()),
                ROOT,
                Some("org.freedesktop.DBus.Introspectable"),
                "Introspect",
                &(),
            ),
        )
        .await;
        let reply = match introspected {
            Ok(Ok(reply)) => reply,
            Ok(Err(err)) => {
                seen.push(format!("{name}: Introspect {ROOT}: {err}"));
                continue;
            }
            Err(_) => {
                seen.push(format!("{name}: Introspect {ROOT}: no answer in {CALL:?}"));
                continue;
            }
        };
        let Ok(xml) = reply.body().deserialize::<String>() else {
            continue;
        };
        for child in xml.split("<node name=\"").skip(1) {
            let Some(id) = child.split('"').next() else {
                continue;
            };
            let path = format!("{ROOT}/{id}/Menu");
            match tokio::time::timeout(CALL, dbusmenu_entries(connection, &name, &path)).await {
                Ok(Ok(entries)) if !entries.is_empty() => return Some((name, path)),
                Ok(Ok(_)) => seen.push(format!("{name}: {path}: an empty menu")),
                Ok(Err(err)) => seen.push(format!("{name}: {path}: {err}")),
                Err(_) => seen.push(format!("{name}: {path}: no answer in {CALL:?}")),
            }
        }
    }
    None
}

/// STL-M13 round B: the menu the libappindicator fallback installs (built
/// by the app, read off the bus where libappindicator exports it) starts
/// with "Fleet overview…", and choosing it opens the Fleet popup.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_tray_fallback_menu_first_item_is_fleet_overview() {
    const POPUP_TITLE: &str = "Fleet overview";
    let mut session = start_session(WatcherOnBus::Absent).await;
    session.launch_app();

    // Within nextest's 60 s per test, with room for the popup below.
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut seen = Vec::new();
    let (service, path) = loop {
        seen.clear();
        if let Some(found) = libappindicator_menu(&session.connection, &mut seen).await {
            break found;
        }
        session.assert_app_running("exporting a libappindicator menu");
        assert!(
            Instant::now() < deadline,
            "no libappindicator menu on the session bus; last search: {seen:#?}\napp log:\n{}",
            session.log()
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    let entries = dbusmenu_entries(&session.connection, &service, &path)
        .await
        .expect("GetLayout on the libappindicator menu");
    let (id, label, kind) = entries.first().expect("a menu").clone();
    assert_eq!(
        (label.as_str(), kind.as_str()),
        ("Fleet overview…", "standard"),
        "the first item is Fleet overview…: {entries:?}"
    );
    let labels: Vec<&str> = entries
        .iter()
        .filter(|(_, _, kind)| kind != "separator")
        .map(|(_, label, _)| label.as_str())
        .collect();
    assert_eq!(
        labels.last().copied(),
        Some("Quit Agent Harbor"),
        "the same menu as the other platforms: {labels:?}"
    );

    assert!(
        !window_viewable(&session.display, POPUP_TITLE),
        "no popup before the menu item"
    );
    tokio::time::timeout(
        Duration::from_secs(5),
        session.connection.call_method(
            Some(service.as_str()),
            path.as_str(),
            Some("com.canonical.dbusmenu"),
            "Event",
            &(id, "clicked", Value::from(0i32), 0u32),
        ),
    )
    .await
    .unwrap_or_else(|_| {
        panic!(
            "libappindicator's menu did not answer Event\napp log:\n{}",
            session.log()
        )
    })
    .expect("Event clicked on Fleet overview…");
    wait_until("the popup after Fleet overview…", &session, || {
        window_viewable(&session.display, POPUP_TITLE)
    })
    .await;
}
