// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A private D-Bus session bus that hosts a minimal fake freedesktop Secret
//! Service, so the real `ah` binary can be tested reading a keyring entry.
//!
//! # Why a fake (AGENTS.md: "mocks must be justified")
//!
//! The real Secret Service (gnome-keyring, KWallet, KeePassXC) is global to the
//! developer's login session. A test that used it would read, and could expose,
//! the host's real logins, and it would depend on that session's lock state. A
//! temporary `HOME` cannot isolate it.
//!
//! This fake keeps every production layer real except the keyring daemon:
//!
//! - A real `dbus-daemon` runs with a private, socket-only configuration. It
//!   has no service directories, so D-Bus activation can never start the
//!   host's real keyring daemon on this bus.
//! - `ah` reaches that bus through `DBUS_SESSION_BUS_ADDRESS`, exactly as it
//!   would reach a desktop session's bus.
//! - `ah`'s real `secret-service` client speaks the real protocol: it opens a
//!   session, runs `SearchItems` and calls `Item.GetSecret`.
//!
//! The fake implements only the
//! [Secret Service API](https://specifications.freedesktop.org/secret-service/latest/)
//! calls a read-only lookup needs. It offers only the `plain` session
//! algorithm, which the specification allows. That makes the client's
//! encrypted-session attempt fail, so these tests also cover its fallback to
//! a plain session. It records every `SearchItems` attribute set, so a test
//! can check which entry `ah` asked for.

use std::collections::HashMap;
use std::io::{BufRead as _, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};

use zbus::dbus_interface;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Str, Value};

const ITEM_PATH: &str = "/org/freedesktop/secrets/collection/login/1";
const SESSION_PATH: &str = "/org/freedesktop/secrets/session/1";

/// The `org.freedesktop.Secret.Service` object.
struct FakeService {
    /// Attributes the single stored item carries.
    item_attributes: HashMap<String, String>,
    /// Every `SearchItems` attribute set, in call order.
    searches: Arc<Mutex<Vec<HashMap<String, String>>>>,
}

#[dbus_interface(name = "org.freedesktop.Secret.Service")]
impl FakeService {
    /// Only the `plain` algorithm is offered. Clients that ask for
    /// `dh-ietf1024-sha256-aes128-cbc-pkcs7` get `NotSupported`, as the
    /// specification prescribes.
    async fn open_session(
        &self,
        algorithm: &str,
        _input: Value<'_>,
    ) -> zbus::fdo::Result<(OwnedValue, OwnedObjectPath)> {
        if algorithm != "plain" {
            return Err(zbus::fdo::Error::NotSupported(format!(
                "algorithm {algorithm} is not supported"
            )));
        }
        Ok((
            OwnedValue::from(Str::from_static("")),
            OwnedObjectPath::try_from(SESSION_PATH).expect("static session path"),
        ))
    }

    /// Returns the item (unlocked) when every requested attribute matches it.
    async fn search_items(
        &self,
        attributes: HashMap<String, String>,
    ) -> (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) {
        let matches = attributes
            .iter()
            .all(|(key, value)| self.item_attributes.get(key) == Some(value));
        self.searches.lock().expect("searches lock").push(attributes);
        let unlocked = if matches {
            vec![OwnedObjectPath::try_from(ITEM_PATH).expect("static item path")]
        } else {
            Vec::new()
        };
        (unlocked, Vec::new())
    }
}

/// The `org.freedesktop.Secret.Item` object.
struct FakeItem {
    secret: Vec<u8>,
}

#[dbus_interface(name = "org.freedesktop.Secret.Item")]
impl FakeItem {
    /// The Secret struct `(oayays)`: session, parameters, value, content type.
    /// It is wrapped in a 1-tuple so it travels as one struct argument.
    async fn get_secret(
        &self,
        _session: ObjectPath<'_>,
    ) -> ((OwnedObjectPath, Vec<u8>, Vec<u8>, String),) {
        ((
            OwnedObjectPath::try_from(SESSION_PATH).expect("static session path"),
            Vec::new(),
            self.secret.clone(),
            "text/plain".to_string(),
        ),)
    }

    #[dbus_interface(property)]
    async fn locked(&self) -> bool {
        false
    }
}

/// A running private bus with the fake service on it. Dropping it stops both.
pub struct FakeSecretService {
    /// The value to pass to `ah` as `DBUS_SESSION_BUS_ADDRESS`.
    pub address: String,
    searches: Arc<Mutex<Vec<HashMap<String, String>>>>,
    daemon: Child,
    // Kept alive for the service connection's lifetime; dropped after it.
    _connection: zbus::Connection,
    _runtime: tokio::runtime::Runtime,
    _dir: tempfile::TempDir,
}

impl FakeSecretService {
    /// Start a private bus whose Secret Service holds one item with
    /// `attributes` and `secret`.
    ///
    /// Panics with a clear message when `dbus-daemon` is missing. The Linux
    /// dev shell provides it through `pkgs.dbus`.
    pub fn start(attributes: &[(&str, &str)], secret: &str) -> Self {
        let daemon_bin = which::which("dbus-daemon").expect(
            "dbus-daemon is required for the Secret Service import test \
             (the Linux dev shell provides it through pkgs.dbus)",
        );
        let dir = tempfile::tempdir().expect("tempdir for the private bus");
        let socket: PathBuf = dir.path().join("bus");
        let config = dir.path().join("session.conf");
        // No <servicedir>/<standard_session_servicedirs/>: nothing can be
        // activated on this bus, so the host's keyring daemon never starts.
        std::fs::write(
            &config,
            format!(
                r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>unix:path={}</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
"#,
                socket.display()
            ),
        )
        .expect("write private bus config");

        let mut daemon = Command::new(daemon_bin)
            .arg(format!("--config-file={}", config.display()))
            .args(["--nofork", "--nopidfile", "--print-address=1"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn private dbus-daemon");
        // dbus-daemon prints its address once it is listening.
        let mut address = String::new();
        BufReader::new(daemon.stdout.take().expect("dbus-daemon stdout"))
            .read_line(&mut address)
            .expect("read private bus address");
        let address = address.trim().to_string();
        assert!(!address.is_empty(), "dbus-daemon printed no address");

        let searches = Arc::new(Mutex::new(Vec::new()));
        let service = FakeService {
            item_attributes: attributes
                .iter()
                .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
                .collect(),
            searches: Arc::clone(&searches),
        };
        let item = FakeItem {
            secret: secret.as_bytes().to_vec(),
        };
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("fake Secret Service runtime");
        let connection = runtime
            .block_on(async {
                zbus::ConnectionBuilder::address(address.as_str())?
                    .serve_at("/org/freedesktop/secrets", service)?
                    .serve_at(ITEM_PATH, item)?
                    .name("org.freedesktop.secrets")?
                    .build()
                    .await
            })
            .expect("serve the fake Secret Service on the private bus");

        Self {
            address,
            searches,
            daemon,
            _connection: connection,
            _runtime: runtime,
            _dir: dir,
        }
    }

    /// Every `SearchItems` attribute set received so far.
    pub fn searches(&self) -> Vec<HashMap<String, String>> {
        self.searches.lock().expect("searches lock").clone()
    }
}

impl Drop for FakeSecretService {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
    }
}
