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
//! Needs `Xvfb` and `dbus-daemon`; it cannot run on macOS. Each test starts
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

/// The production binary with its tray registered on a private bus: the
/// owned processes, the watcher's connection and the item's address.
struct TrayUnderTest {
    _scratch: tempfile::TempDir,
    dir: std::path::PathBuf,
    _owned: Owned,
    connection: zbus::Connection,
    service: String,
    item_path: String,
    display: String,
}

impl TrayUnderTest {
    fn log(&self) -> String {
        std::fs::read_to_string(self.dir.join("background.log")).unwrap_or_default()
    }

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
        let reply = self
            .connection
            .call_method(
                Some(self.service.as_str()),
                self.menu_path().await.as_str(),
                Some("com.canonical.dbusmenu"),
                "GetLayout",
                &(0i32, -1i32, Vec::<&str>::new()),
            )
            .await
            .expect("GetLayout on the item's menu");
        let (_revision, (_root_id, _root_properties, children)): DbusMenuLayout =
            reply.body().deserialize().expect("a dbusmenu layout reply");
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
        entries
    }
}

async fn start_tray() -> TrayUnderTest {
    let scratch = tempfile::Builder::new()
        .prefix("stl-m1-sni-")
        .tempdir_in("/tmp")
        .expect("scratch dir");
    let dir = scratch.path().to_path_buf();
    let dir = dir.as_path();
    let mut owned = Owned(Vec::new());

    let (xvfb, display) = start_xvfb(dir);
    owned.0.push(xvfb);

    let bus_socket = dir.join("bus");
    let bus_config = dir.join("bus.conf");
    std::fs::write(
        &bus_config,
        format!(
            "<busconfig><type>session</type><listen>unix:path={}</listen><auth>EXTERNAL</auth>\
             <policy context=\"default\"><allow send_destination=\"*\" eavesdrop=\"true\"/>\
             <allow eavesdrop=\"true\"/><allow own=\"*\"/></policy></busconfig>",
            bus_socket.display()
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

    // The test watcher, on the private bus.
    let registrations = Registrations::default();
    let connection = Builder::address(bus_address.as_str())
        .expect("bus address")
        .name("org.kde.StatusNotifierWatcher")
        .expect("watcher name")
        .serve_at(
            "/StatusNotifierWatcher",
            Watcher {
                registrations: registrations.clone(),
            },
        )
        .expect("serve the watcher")
        .build()
        .await
        .expect("connect the watcher to the private bus");

    // The production binary, with every piece of state in the scratch dir and
    // no microphone.
    let log = std::fs::File::create(dir.join("background.log")).expect("app log");
    let app = Command::new(env!("CARGO_BIN_EXE_ah-background"))
        .env_remove("TMUX")
        .env_remove("WAYLAND_DISPLAY")
        .env("DISPLAY", &display)
        .env("DBUS_SESSION_BUS_ADDRESS", &bus_address)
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
    owned.0.push(app);

    // 1. The item registers with the watcher.
    let (sender, argument) = wait_for(
        "the item registering with the watcher",
        Duration::from_secs(60),
        || {
            if let Ok(Some(status)) = owned.0.last_mut().expect("app").try_wait() {
                let log = std::fs::read_to_string(dir.join("background.log")).unwrap_or_default();
                panic!("ah-background exited ({status}) before registering a tray item:\n{log}");
            }
            registrations.0.lock().expect("registrations").first().cloned()
        },
    );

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
        dir: dir.to_path_buf(),
        _scratch: scratch,
        _owned: owned,
        connection,
        service,
        item_path,
        display,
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

async fn wait_until(label: &str, tray: &TrayUnderTest, mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !check() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {label}\napp log:\n{}",
            tray.log()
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
