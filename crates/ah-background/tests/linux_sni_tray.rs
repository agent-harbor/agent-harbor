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
//! Needs `Xvfb`, `dbus-daemon` and the GTK/appindicator libraries the `tray`
//! feature links; it cannot run on macOS.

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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_linux_status_notifier_item_appears_with_menu() {
    let scratch = tempfile::Builder::new()
        .prefix("stl-m1-sni-")
        .tempdir_in("/tmp")
        .expect("scratch dir");
    let dir = scratch.path();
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

    // 2. The item answers as a StatusNotifierItem and names its menu.
    let item = zbus::Proxy::new(
        &connection,
        service.as_str(),
        item_path.as_str(),
        "org.kde.StatusNotifierItem",
    )
    .await
    .expect("item proxy");
    let menu_path: zbus::zvariant::OwnedObjectPath =
        item.get_property("Menu").await.expect("the item names a menu object");

    // 3. The menu lists the Tier 1 entries.
    let reply = connection
        .call_method(
            Some(service.as_str()),
            menu_path.as_str(),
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
        collect_menu(child, &mut entries);
    }
    let labels: Vec<&str> = entries
        .iter()
        .filter(|(_, kind)| kind != "separator")
        .map(|(label, _)| label.as_str())
        .collect();
    let log = std::fs::read_to_string(dir.join("background.log")).unwrap_or_default();
    assert!(
        labels.len() >= 5
            && labels[..2] == ["New Task…", "New Chat…"]
            && labels[labels.len() - 3..]
                == ["Account limits", "Open Agent Harbor", "Quit Agent Harbor"],
        "the menu lists the Tier 1 entries in order (the listening switch and the daemon-fed sections sit between them)\nlabels: {labels:?}\nentries: {entries:?}\napp log:\n{log}"
    );
}
