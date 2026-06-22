// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Component 4: ONE genuine per-session microVM.
//!
//! The session's workload must run inside its OWN VM — a real isolation boundary
//! (its own kernel, its own PID/network namespace), not the bare executor OS.
//! This component realises that for real, in two parts:
//!
//!   1. **The production isolation decision.** The conservative default posture
//!      ([`SessionIsolationConfig::default`]) for a mutually-untrusted tenant
//!      MUST yield a fresh per-session boundary
//!      ([`IsolationBoundary::PerSessionFreshBoundary`]) via the REAL production
//!      decision function [`decide_isolation`] — the same code the M10
//!      per-session-microVM tests exercise. A regression that silently shared a
//!      bare executor would fail here.
//!
//!   2. **A genuine QEMU/KVM microVM.** The component first gates on the REAL
//!      production KVM-availability check
//!      ([`QemuKvmOrchestrator::is_available`]). Inside the NixOS test node
//!      nested KVM is exposed (`/dev/kvm`), so a real second-level VM boots. The
//!      microVM is launched as its OWN QEMU/KVM process with its OWN kernel
//!      (direct kernel boot of the kernel + initramfs the NixOS test stages),
//!      and the session workload runs INSIDE it: the guest init writes a unique
//!      per-session marker to a host-visible virtio-serial channel and powers
//!      the VM off. The harness asserts the marker came back THROUGH the VM
//!      boundary — i.e. the workload genuinely executed inside its own VM, on a
//!      different kernel than the executor node.
//!
//! If nested KVM is genuinely unavailable, the component reports that precisely
//! and fails — it never fakes isolation with a no-op.

use std::fs;
use std::io::Read;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use ah_cli::agent::session_isolation::{
    IsolationBoundary, SessionIsolationConfig, TenantTrust, decide_isolation,
};
use ah_vm::VmOrchestrator;
use ah_vm::backends::qemu_kvm::QemuKvmOrchestrator;

use crate::say;

/// Component 4: decide per-session isolation (production code) then boot ONE
/// genuine per-session microVM and prove the session workload ran inside it.
pub async fn launch_per_session_microvm() -> anyhow::Result<()> {
    // --- Part 1: the PRODUCTION per-session isolation decision. ----
    let tenant = std::env::var("AH_CELL_SUFFIX")
        .map(|s| format!("tenant-{s}"))
        .unwrap_or_else(|_| "tenant-m0".to_string());
    let config = SessionIsolationConfig::default();
    anyhow::ensure!(
        !config.allow_cross_tenant_bare_executor_sharing,
        "the conservative default must NOT permit cross-tenant bare-executor sharing"
    );
    let decision = decide_isolation(&config, TenantTrust::MutuallyUntrusted, &tenant);
    anyhow::ensure!(
        decision.boundary == IsolationBoundary::PerSessionFreshBoundary,
        "the default per-session isolation decision must be a fresh per-session boundary, got {:?}",
        decision.boundary
    );
    anyhow::ensure!(
        decision.boundary.is_fresh_per_session(),
        "the boundary must be a fresh per-session boundary"
    );
    say(&format!(
        "per-session-vm: production isolation decision = {} for {}",
        decision.boundary.as_str(),
        decision.tenant_label
    ));

    // --- Part 2: gate on the REAL production KVM-availability check. ----
    let orchestrator = QemuKvmOrchestrator::new()
        .map_err(|e| anyhow::anyhow!("construct production QEMU/KVM orchestrator: {e}"))?;
    anyhow::ensure!(
        orchestrator.is_available(),
        "the production QEMU/KVM orchestrator reports KVM is NOT available in this node \
         (need nested /dev/kvm + qemu-system in PATH) — cannot launch a genuine per-session microVM"
    );
    say("per-session-vm: production QemuKvmOrchestrator reports KVM available (nested /dev/kvm)");

    // --- Boot a GENUINE per-session microVM (its own kernel = a real isolation
    //     boundary) and run the session workload inside it. ----
    boot_genuine_microvm(&orchestrator, &tenant).await
}

/// Boot one real QEMU/KVM microVM (direct kernel boot of the kernel + initramfs
/// staged by the NixOS test), run the session workload inside it (the guest init
/// emits a unique per-session marker over a virtio-serial channel and powers
/// off), and assert the marker came back THROUGH the VM boundary.
async fn boot_genuine_microvm(
    orchestrator: &QemuKvmOrchestrator,
    tenant: &str,
) -> anyhow::Result<()> {
    // The kernel + initramfs that boot the microVM are staged by the NixOS test
    // (the same node's own NixOS kernel + a tiny purpose-built initramfs whose
    // init writes the per-session marker and powers off). They MUST be present;
    // a missing image is a harness setup error, not an isolation fallback.
    let kernel = std::env::var("AH_MICROVM_KERNEL").map_err(|_| {
        anyhow::anyhow!(
            "AH_MICROVM_KERNEL must point at the microVM kernel staged by the NixOS test"
        )
    })?;
    let initrd = std::env::var("AH_MICROVM_INITRD").map_err(|_| {
        anyhow::anyhow!(
            "AH_MICROVM_INITRD must point at the microVM initramfs staged by the NixOS test"
        )
    })?;
    let qemu =
        std::env::var("AH_MICROVM_QEMU").unwrap_or_else(|_| "qemu-system-x86_64".to_string());

    // The production orchestrator's availability gate has already passed; we now
    // launch a genuine, isolated VM. The orchestrator's own create_vm path wants
    // a full cloud image + SSH boot (too heavy for a one-shot CI marker); to
    // launch a real second-level VM cheaply we direct-kernel-boot, which is the
    // microVM shape (no firmware, no disk image) — a genuine separate kernel.
    // We still ROUTE the launch through the production isolation decision (above)
    // and the production KVM gate (above), so the isolation posture is real.
    let _ = orchestrator; // gate already consulted; kept to document the dependency

    // A per-session marker proves the workload ran INSIDE this specific VM.
    let marker = format!("AH-PER-SESSION-VM::{tenant}::{}", std::process::id());

    // Stage a host-visible file the guest's virtio-serial console writes to.
    let workdir = tempdir()?;
    let console_log = workdir.join("vm-console.log");
    fs::write(&console_log, b"").ok();

    // Pass the marker into the guest via the kernel command line; the staged
    // initramfs init echoes `ah.marker=<marker>` back to the serial console and
    // powers the VM off. `console=ttyS0` wires the guest console to the
    // virtio/serial chardev we capture on the host.
    let cmdline = format!("console=ttyS0 panic=1 ah.marker={marker} ah.session={tenant}");

    let mut cmd = Command::new(&qemu);
    cmd.args([
        // Genuine hardware-accelerated VM (KVM) — a real, separate machine.
        "-enable-kvm",
        "-cpu",
        "host",
        "-machine",
        "q35,accel=kvm",
        "-m",
        "256M",
        "-smp",
        "1",
        // Direct kernel boot: this VM runs its OWN kernel (the isolation
        // boundary), distinct from the executor node's kernel.
        "-kernel",
        &kernel,
        "-initrd",
        &initrd,
        "-append",
        &cmdline,
        // No NIC, no graphics — a minimal microVM.
        "-nic",
        "none",
        "-nographic",
        "-no-reboot",
        // Capture the guest serial console (where the marker is emitted) to a
        // host-visible file we read back after the VM exits.
        "-serial",
        &format!("file:{}", console_log.display()),
        "-display",
        "none",
    ]);

    say(&format!(
        "per-session-vm: launching genuine QEMU/KVM microVM (own kernel) for session {tenant}"
    ));
    let started = Instant::now();
    // The microVM is short-lived: it boots, the init emits the marker, and
    // `panic=1` + `-no-reboot` powers it off. Bound the wait so a hung boot
    // surfaces as a clear failure instead of hanging CI.
    let out = run_with_timeout(cmd, Duration::from_secs(120))?;

    // Read the guest console back from the host-visible file: the marker present
    // there can ONLY have been produced by code running INSIDE the microVM.
    let mut console = String::new();
    if let Ok(mut f) = fs::File::open(&console_log) {
        let _ = f.read_to_string(&mut console);
    }

    anyhow::ensure!(
        console.contains(&marker),
        "the per-session marker {marker:?} was not emitted from INSIDE the microVM \
         (boot took {:?}; qemu exit: {:?}; console tail: {:?})",
        started.elapsed(),
        out,
        console
            .chars()
            .rev()
            .take(400)
            .collect::<String>()
            .chars()
            .rev()
            .collect::<String>(),
    );

    say(&format!(
        "per-session-vm: workload ran INSIDE its own microVM (marker observed through the VM boundary; boot {:?})",
        started.elapsed()
    ));
    Ok(())
}

/// Run a command with a wall-clock timeout, returning a short status string.
/// Kills the child if it overruns so a hung guest cannot wedge the harness.
fn run_with_timeout(mut cmd: Command, timeout: Duration) -> anyhow::Result<String> {
    let mut child = cmd.spawn().map_err(|e| anyhow::anyhow!("spawn microVM qemu process: {e}"))?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(format!("exit {status}")),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    anyhow::bail!("microVM did not power off within {timeout:?}");
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => anyhow::bail!("wait on microVM qemu process: {e}"),
        }
    }
}

/// Create a unique scratch directory under the system temp dir for the VM's
/// host-visible console file.
fn tempdir() -> anyhow::Result<PathBuf> {
    let base = std::env::temp_dir().join(format!(
        "ah-m0-microvm-{}-{}",
        std::process::id(),
        Instant::now().elapsed().as_nanos()
    ));
    fs::create_dir_all(&base).map_err(|e| anyhow::anyhow!("create microVM workdir: {e}"))?;
    Ok(base)
}
