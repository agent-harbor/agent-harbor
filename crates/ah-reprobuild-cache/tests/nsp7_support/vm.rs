// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The local VM a test stands in for a plain base instance with: Canonical's
//! Ubuntu 24.04 cloud image (SHA-256 pinned) booted under QEMU/KVM with
//! user-mode networking, its cloud-init reading the user data the test
//! gives it, its SSH port forwarded to a loopback port. Shared by the NSP7
//! and NSP10 VM tests (`nsp7_support`, and `crates/ah-cli/tests/
//! nsp10_plain_ami_fallback.rs` by path), so it depends only on what both
//! crates have.

#![allow(dead_code)]

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

/// Progress of a long VM test, for the person watching it: stderr, which
/// nextest shows with `--no-capture` and keeps with a failure. Tests have no
/// logger to configure, so this is the one place they print.
#[allow(clippy::disallowed_methods)]
pub fn note(message: impl std::fmt::Display) {
    eprintln!("{message}");
}

/// The plain base: Canonical's Ubuntu 24.04 cloud image, the base the AWS
/// session image is built from (`tests/nsp10-session-guest/run.sh`).
pub const BASE_IMAGE_URL: &str = "https://cloud-images.ubuntu.com/releases/noble/release-20261017/ubuntu-24.04-server-cloudimg-amd64.img";
/// Its SHA-256.
pub const BASE_IMAGE_SHA256: &str =
    "04e8f2461a16a44e78a370284471f29616cdd9baf1893df25807b71f985b6c94";

/// Run `command` to completion, its input closed; its standard output, or a
/// panic naming `what` with both outputs when it fails.
pub fn run(command: &mut Command, what: &str) -> String {
    let output = command
        .stdin(Stdio::null())
        .reliable_output()
        .unwrap_or_else(|e| panic!("{what}: {e}"));
    assert!(
        output.status.success(),
        "{what} failed ({}):\n{}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// The QEMU process of a plain VM and its directory (overlay disk, seed,
/// serial log); killed when dropped.
pub struct VmProcess {
    pub dir: tempfile::TempDir,
    child: Child,
    /// The loopback port forwarded to the guest's port 22.
    pub port: u16,
}

/// The pinned plain base image, downloaded and checked on first use.
pub fn base_image() -> PathBuf {
    if let Ok(path) = std::env::var("AH_NSP7_BASE_IMAGE") {
        let path = PathBuf::from(path);
        check_base_image(&path);
        return path;
    }
    // Under the build's target directory: the test runner gives every run
    // a fresh HOME-like cache, which would download the image each time.
    let cache = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("nsp7");
    std::fs::create_dir_all(&cache).expect("cache");
    let image = cache.join("ubuntu-24.04-server-cloudimg-amd64.img");
    if !image.is_file() {
        let part = cache.join("download.part");
        run(
            Command::new("curl").args(["-fsSL", "-o"]).arg(&part).arg(BASE_IMAGE_URL),
            "download the base image",
        );
        std::fs::rename(&part, &image).expect("rename");
    }
    check_base_image(&image);
    image
}

fn check_base_image(path: &Path) {
    let digest = run(
        Command::new("sha256sum").arg(path),
        "sha256sum the base image",
    );
    assert_eq!(
        digest.split_whitespace().next().unwrap_or_default(),
        BASE_IMAGE_SHA256,
        "{} is not the pinned base image",
        path.display()
    );
}

/// A loopback port nothing listens on now.
pub fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .expect("port")
        .port()
}

impl VmProcess {
    /// Start a fresh VM named `name` from the pinned base image, whose
    /// cloud-init reads `user_data` (NoCloud), with the guest's SSH port
    /// forwarded to `127.0.0.1:port`. Does not wait for it.
    pub fn start(name: &str, user_data: &str, port: u16) -> Self {
        Self::start_on(&base_image(), name, user_data, port)
    }

    /// [`Self::start`] from the disk image `base` instead of the pinned base
    /// image (an overlay prepared from it, whose backing chain QEMU follows).
    pub fn start_on(base: &Path, name: &str, user_data: &str, port: u16) -> Self {
        assert!(
            std::fs::metadata("/dev/kvm").is_ok(),
            "/dev/kvm is not usable on this host"
        );
        let dir = tempfile::Builder::new()
            .prefix(&format!("nsp7-vm-{name}-"))
            .tempdir()
            .expect("vm dir");
        std::fs::write(dir.path().join("user-data"), user_data).expect("user-data");
        std::fs::write(
            dir.path().join("meta-data"),
            format!("instance-id: nsp7-{name}\nlocal-hostname: nsp7-{name}\n"),
        )
        .expect("meta-data");
        run(
            Command::new("cloud-localds")
                .arg(dir.path().join("seed.iso"))
                .arg(dir.path().join("user-data"))
                .arg(dir.path().join("meta-data")),
            "cloud-localds",
        );
        let disk = dir.path().join("disk.qcow2");
        run(
            Command::new("qemu-img")
                .args(["create", "-q", "-f", "qcow2", "-F", "qcow2", "-b"])
                .arg(base)
                .arg(&disk)
                .arg("20G"),
            "qemu-img create",
        );
        let child = Command::new("qemu-system-x86_64")
            .args([
                "-enable-kvm",
                "-cpu",
                "host",
                "-m",
                "4096",
                "-smp",
                "4",
                "-drive",
            ])
            .arg(format!("file={},if=virtio,format=qcow2", disk.display()))
            .arg("-drive")
            .arg(format!(
                "file={},media=cdrom",
                dir.path().join("seed.iso").display()
            ))
            .arg("-nic")
            .arg(format!("user,hostfwd=tcp:127.0.0.1:{port}-:22"))
            .args(["-display", "none", "-serial"])
            .arg(format!("file:{}", dir.path().join("serial.log").display()))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("qemu-system-x86_64");
        Self { dir, child, port }
    }

    /// The exit status, when QEMU has exited.
    pub fn exited(&mut self) -> Option<std::process::ExitStatus> {
        self.child.try_wait().ok().flatten()
    }

    /// The serial log, for a failure's diagnostic.
    pub fn serial_log(&self) -> PathBuf {
        self.dir.path().join("serial.log")
    }
}

impl Drop for VmProcess {
    fn drop(&mut self) {
        // Our own child: QEMU started above.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
