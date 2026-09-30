// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fail-closed policy for **out-of-process activation brokers** on Windows.
//!
//! # Why this exists
//!
//! The interpose shim confines a process only if it can be injected into it
//! (`crate::pe_arch`, and `Local-Sandboxing-on-Windows.md` § 2.1). A whole
//! class of Windows APIs sidesteps that: instead of the sandboxed process
//! creating a child directly (which the hooked `CreateProcess*` gates), it
//! asks a **broker service** to create the process on its behalf. The new
//! process is then a child of the broker — `svchost.exe` (rpcss / DcomLaunch),
//! `WmiPrvSE.exe`, `services.exe`, the Task Scheduler host — none of which the
//! shim is loaded into, so the resulting process runs with neither the API
//! hooks nor the § 5.8 device map and can write straight to the host.
//!
//! Measured on this host (2026-09-30, `bench/route-probe.ps1`), for the operator's
//! own token, every one of these brokers **activates**:
//!
//! | route                                             | result                                    |
//! | ------------------------------------------------- | ----------------------------------------- |
//! | `CoCreateInstance` `WbemLocator` / `SWbemLocator` | activated (WMI → `Win32_Process.Create`)  |
//! | `CoCreateInstance` `Schedule.Service`             | activated (Task Scheduler → new process)  |
//! | `CoCreateInstance` `Shell{Windows,BrowserWindow}` | activated (explorer-brokered `ShellExecute`) |
//! | `CoCreateInstance` `Shell.Application`            | activated                                 |
//! | `CoCreateInstance` `MMC20.Application`            | activated (`Document.ActiveView.ExecuteShellCommand`) |
//! | WMI `Win32_Process.Create`                        | reachable (provider returned a code)      |
//! | SCM `OpenSCManager(CREATE_SERVICE)`               | requires elevation (denied to a standard token) |
//!
//! The broker's own **client-side** entry point runs *inside* the sandboxed
//! (and therefore shimmed) process — `ole32!CoCreateInstance*`,
//! `ole32!CoGetClassObject`, `ole32!CoGetObject`, `advapi32!CreateServiceW`,
//! `advapi32!StartServiceW`. That is the chokepoint this policy enforces at:
//! we refuse the request before it leaves the process to the broker, so no
//! unconfined process is ever created.
//!
//! # Primary chokepoint: the broker client API, not the executable name
//!
//! `wmic.exe`, `schtasks.exe` and `sc.exe` are themselves ordinary 64-bit
//! tools: when spawned from the sandbox they are injected and gated like any
//! child, and the activation they perform internally (WMI COM, Task Scheduler
//! COM, SCM APIs respectively) is refused *inside them* by this same policy.
//! Enforcing at the broker client API is therefore the primary control: it is
//! complete for everything that goes through the hooked client entry points —
//! direct `CoCreateInstance`, PowerShell `[wmiclass]`/`New-Object -ComObject`,
//! WSH `GetObject("winmgmts:")`, and any bespoke code — and toolchain-safe,
//! because MSYS2, git, gcc, cargo and node never activate these brokers.
//! (PowerShell's CIM cmdlets reach WMI through the MI client instead and are a
//! documented residual; see `Local-Sandboxing-on-Windows.md` § 2.1.)
//!
//! On top of that, [`is_broker_launcher_exe`] backs a **defense-in-depth**
//! refusal to *launch* the pure broker CLIs at all (matched by base name), for
//! the case where one is reached without its client hook firing. The price is
//! stated plainly: their read-only uses (`sc query`, `schtasks /query`) are
//! refused inside the sandbox too. That is accepted because none of them is
//! part of a build toolchain; if one ever is, the ban should become
//! argument-aware — never be relaxed through an in-sandbox switch.
//!
//! # Dependency-free
//!
//! Like [`crate::pe_arch`], this module has no dependencies: it is linked into
//! the cdylib shim and consulted from hook bodies. It deals only in the raw
//! 16-byte CLSID layout and `u32` `CLSCTX` flags the Win32 ABI passes.

/// A recognized out-of-process activation broker that can create or reach an
/// **unconfined** process on the sandboxed caller's behalf.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Broker {
    /// WMI locator (`IWbemLocator` / scripting `SWbemLocator`). Gateway to
    /// `Win32_Process.Create`, which spawns under `WmiPrvSE.exe`.
    WmiLocator,
    /// Task Scheduler service (`ITaskService` / `Schedule.Service`, and the
    /// legacy `ITaskScheduler`). Registers a task the service later runs.
    TaskScheduler,
    /// `ShellWindows` — an existing explorer instance whose
    /// `.Document.Application.ShellExecute` launches a process as explorer.
    ShellWindows,
    /// `ShellBrowserWindow` — same family, via a browser window object.
    ShellBrowserWindow,
    /// `Shell.Application` (`IShellDispatch`) — `.ShellExecute`.
    ShellApplication,
    /// `MMC20.Application` — `.Document.ActiveView.ExecuteShellCommand`.
    Mmc20Application,
    /// `WSMan.Automation` — the WinRM client automation object.
    WsmanAutomation,
}

impl Broker {
    /// A short, stable label for log lines and diagnostics.
    pub fn label(self) -> &'static str {
        match self {
            Broker::WmiLocator => "WMI locator",
            Broker::TaskScheduler => "Task Scheduler",
            Broker::ShellWindows => "ShellWindows",
            Broker::ShellBrowserWindow => "ShellBrowserWindow",
            Broker::ShellApplication => "Shell.Application",
            Broker::Mmc20Application => "MMC20.Application",
            Broker::WsmanAutomation => "WSMan.Automation",
        }
    }
}

/// `CLSCTX_LOCAL_SERVER` (wtypesbase.h): the class is served by an
/// out-of-process **local** server the COM SCM launches.
pub const CLSCTX_LOCAL_SERVER: u32 = 0x4;
/// `CLSCTX_REMOTE_SERVER` (wtypesbase.h): served by a server on another
/// machine (DCOM). Also out-of-process from the caller's confinement view.
pub const CLSCTX_REMOTE_SERVER: u32 = 0x10;

/// The context bits that denote out-of-process activation. If any is set, the
/// resulting server is a process the shim is not loaded into.
pub const OUT_OF_PROCESS_CLSCTX: u32 = CLSCTX_LOCAL_SERVER | CLSCTX_REMOTE_SERVER;

/// Compose the 16-byte in-memory layout of a Windows `GUID`/`CLSID`.
///
/// A `GUID` in memory is `{ u32 Data1 (LE), u16 Data2 (LE), u16 Data3 (LE),
/// u8 Data4[8] }` — which is exactly what a `REFCLSID` (`*const GUID`) points
/// at. Building the comparison key in that layout lets a hook compare the
/// bytes behind the pointer verbatim, with no endianness reasoning at the call
/// site.
const fn clsid(d1: u32, d2: u16, d3: u16, d4: [u8; 8]) -> [u8; 16] {
    let a = d1.to_le_bytes();
    let b = d2.to_le_bytes();
    let c = d3.to_le_bytes();
    [
        a[0], a[1], a[2], a[3], b[0], b[1], c[0], c[1], d4[0], d4[1], d4[2], d4[3], d4[4], d4[5],
        d4[6], d4[7],
    ]
}

/// The broker CLSID table: each denied class in native in-memory layout.
///
/// CLSID references:
/// - `WbemLocator` `{4590F811-1D3A-11D0-891F-00AA004B2E24}` and scripting
///   `SWbemLocator` `{76A64158-CB41-11D1-8B02-00600806D9B6}`.
/// - Task Scheduler `Schedule.Service` `{0F87369F-A4E5-4CFC-BD3E-73E6154572DD}`
///   and legacy `CTaskScheduler` `{148BD52A-A2AB-11CE-B11F-00AA00530503}`.
/// - `ShellWindows` `{9BA05972-F6A8-11CF-A442-00A0C90A8F39}`.
/// - `ShellBrowserWindow` `{C08AFD90-F2A1-11D1-8455-00A0C91F3880}`.
/// - `Shell.Application` `{13709620-C279-11CE-A49E-444553540000}`.
/// - `MMC20.Application` `{49B2791A-B1AE-4C90-9B8E-E860BA07F889}`.
/// - `WSMan.Automation` `{BCED617B-EC03-420B-8508-977DC7A686BD}`.
const BROKER_CLSIDS: &[([u8; 16], Broker)] = &[
    (
        clsid(
            0x4590F811,
            0x1D3A,
            0x11D0,
            [0x89, 0x1F, 0x00, 0xAA, 0x00, 0x4B, 0x2E, 0x24],
        ),
        Broker::WmiLocator,
    ),
    (
        clsid(
            0x76A64158,
            0xCB41,
            0x11D1,
            [0x8B, 0x02, 0x00, 0x60, 0x08, 0x06, 0xD9, 0xB6],
        ),
        Broker::WmiLocator,
    ),
    (
        clsid(
            0x0F87369F,
            0xA4E5,
            0x4CFC,
            [0xBD, 0x3E, 0x73, 0xE6, 0x15, 0x45, 0x72, 0xDD],
        ),
        Broker::TaskScheduler,
    ),
    (
        clsid(
            0x148BD52A,
            0xA2AB,
            0x11CE,
            [0xB1, 0x1F, 0x00, 0xAA, 0x00, 0x53, 0x05, 0x03],
        ),
        Broker::TaskScheduler,
    ),
    (
        clsid(
            0x9BA05972,
            0xF6A8,
            0x11CF,
            [0xA4, 0x42, 0x00, 0xA0, 0xC9, 0x0A, 0x8F, 0x39],
        ),
        Broker::ShellWindows,
    ),
    (
        clsid(
            0xC08AFD90,
            0xF2A1,
            0x11D1,
            [0x84, 0x55, 0x00, 0xA0, 0xC9, 0x1F, 0x38, 0x80],
        ),
        Broker::ShellBrowserWindow,
    ),
    (
        clsid(
            0x13709620,
            0xC279,
            0x11CE,
            [0xA4, 0x9E, 0x44, 0x45, 0x53, 0x54, 0x00, 0x00],
        ),
        Broker::ShellApplication,
    ),
    (
        clsid(
            0x49B2791A,
            0xB1AE,
            0x4C90,
            [0x9B, 0x8E, 0xE8, 0x60, 0xBA, 0x07, 0xF8, 0x89],
        ),
        Broker::Mmc20Application,
    ),
    (
        clsid(
            0xBCED617B,
            0xEC03,
            0x420B,
            [0x85, 0x08, 0x97, 0x7D, 0xC7, 0xA6, 0x86, 0xBD],
        ),
        Broker::WsmanAutomation,
    ),
];

/// Return the [`Broker`] a CLSID denotes, if it is one this policy knows.
///
/// `clsid_bytes` is the 16-byte in-memory `GUID` layout (as pointed at by a
/// `REFCLSID`). Case/formatting do not apply — this is a raw byte compare.
pub fn broker_for_clsid(clsid_bytes: &[u8; 16]) -> Option<Broker> {
    BROKER_CLSIDS
        .iter()
        .find(|(bytes, _)| bytes == clsid_bytes)
        .map(|(_, broker)| *broker)
}

/// Decide whether a COM activation must be **refused**.
///
/// Refuse iff the requested class is a known process-launching / lateral-
/// movement broker ([`broker_for_clsid`]). The refusal is **independent of
/// `CLSCTX`**, deliberately, because the broker's *registration* context does
/// not reflect its risk:
///
/// - `WbemLocator` / `SWbemLocator` (WMI), `Schedule.Service` (Task Scheduler)
///   and `Shell.Application` register an **in-process** proxy
///   (`CLSCTX_INPROC_SERVER`) that *then* brokers an out-of-process call — the
///   `IWbemLocator::ConnectServer` / `ITaskService::Connect` RPC, or a
///   `ShellExecute` routed to explorer. Gating on the local-server bit would
///   miss exactly these, since the caller activates them in-proc.
/// - `ShellWindows`, `ShellBrowserWindow`, `MMC20.Application` are genuine
///   `LocalServer32` classes, so they are out-of-process either way.
///
/// None of these classes has a legitimate use inside a build sandbox (MSYS2,
/// git, gcc, cargo, node never create them), so denying every activation of
/// the set — in-proc proxy or local server alike — is both correct for the
/// escape and safe for real toolchains. `clsctx` is accepted for the caller's
/// convenience and logged, but does not change the verdict.
pub fn deny_com_activation(clsid_bytes: &[u8; 16], _clsctx: u32) -> Option<Broker> {
    broker_for_clsid(clsid_bytes)
}

/// Decide whether a `CoGetObject` / `GetObject` **moniker string** must be
/// refused. WSH and PowerShell reach WMI and arbitrary classes this way,
/// bypassing an explicit `CoCreateInstance`.
///
/// Refused prefixes (case-insensitive):
/// - `winmgmts:` — the WMI moniker (→ `Win32_Process.Create`).
/// - `new:` — direct class activation by CLSID/ProgID, the moniker form of
///   `CoCreateInstance`; refused because it can name any broker and is never
///   used by build toolchains.
///
/// `WinNT:`/`LDAP:`/`GC:` (ADSI) and `clsid:` are *not* refused here — they
/// are in-process providers; only the two process-reaching monikers above are.
pub fn deny_com_moniker(name: &str) -> bool {
    let trimmed = name.trim_start();
    starts_with_ascii_ci(trimmed, "winmgmts:") || starts_with_ascii_ci(trimmed, "new:")
}

/// Pure broker CLIs whose only purpose relevant here is out-of-process
/// activation. Denying their **launch** is defense-in-depth for the case where
/// the tool is reached without its client-API hook firing (e.g. an injection
/// gap). Matched on the file's base name, case-insensitively, with or without
/// the `.exe` suffix.
///
/// Deliberately excludes general-purpose interpreters (`powershell.exe`,
/// `cmd.exe`, `cscript.exe`): those have countless legitimate uses and are
/// covered by the client-API chokepoint when they perform an activation.
const BROKER_LAUNCHER_EXES: &[&str] = &["wmic.exe", "schtasks.exe", "sc.exe", "at.exe"];

/// Return the canonical broker-CLI name if `image` (a full path, a bare file
/// name, or a command-line token) is one of the pure broker launchers.
pub fn is_broker_launcher_exe(image: &str) -> Option<&'static str> {
    let base = base_name(image);
    BROKER_LAUNCHER_EXES.iter().copied().find(|candidate| {
        base.eq_ignore_ascii_case(candidate)
            || base.eq_ignore_ascii_case(candidate.trim_end_matches(".exe"))
    })
}

/// The trailing path component of `path`, splitting on both `\\` and `/`.
fn base_name(path: &str) -> &str {
    let path = path.trim().trim_matches('"');
    match path.rsplit(['\\', '/']).next() {
        Some(name) if !name.is_empty() => name,
        _ => path,
    }
}

/// ASCII-case-insensitive `starts_with`, allocation-free.
fn starts_with_ascii_ci(haystack: &str, prefix: &str) -> bool {
    let hb = haystack.as_bytes();
    let pb = prefix.as_bytes();
    hb.len() >= pb.len() && hb.iter().zip(pb.iter()).all(|(h, p)| h.eq_ignore_ascii_case(p))
}

#[cfg(test)]
mod tests {
    use super::*;

    // In-memory GUID layout for {4590F811-1D3A-11D0-891F-00AA004B2E24}.
    const WBEM_LOCATOR: [u8; 16] = clsid(
        0x4590F811,
        0x1D3A,
        0x11D0,
        [0x89, 0x1F, 0x00, 0xAA, 0x00, 0x4B, 0x2E, 0x24],
    );
    const SCHEDULE_SERVICE: [u8; 16] = clsid(
        0x0F87369F,
        0xA4E5,
        0x4CFC,
        [0xBD, 0x3E, 0x73, 0xE6, 0x15, 0x45, 0x72, 0xDD],
    );
    // A CLSID that is NOT a broker (arbitrary in-proc class).
    const NOT_A_BROKER: [u8; 16] = clsid(
        0x11111111,
        0x2222,
        0x3333,
        [0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xAA, 0xBB],
    );

    const CLSCTX_INPROC_SERVER: u32 = 0x1;
    const CLSCTX_ALL: u32 = CLSCTX_INPROC_SERVER | 0x2 | CLSCTX_LOCAL_SERVER | CLSCTX_REMOTE_SERVER;

    #[test]
    fn guid_layout_matches_com_memory_order() {
        // Data1 is little-endian, Data4 is a byte array in order.
        assert_eq!(&WBEM_LOCATOR[0..4], &[0x11, 0xF8, 0x90, 0x45]);
        assert_eq!(&WBEM_LOCATOR[4..6], &[0x3A, 0x1D]);
        assert_eq!(&WBEM_LOCATOR[6..8], &[0xD0, 0x11]);
        assert_eq!(
            &WBEM_LOCATOR[8..16],
            &[0x89, 0x1F, 0x00, 0xAA, 0x00, 0x4B, 0x2E, 0x24]
        );
    }

    #[test]
    fn known_brokers_are_recognized() {
        assert_eq!(broker_for_clsid(&WBEM_LOCATOR), Some(Broker::WmiLocator));
        assert_eq!(
            broker_for_clsid(&SCHEDULE_SERVICE),
            Some(Broker::TaskScheduler)
        );
        assert_eq!(broker_for_clsid(&NOT_A_BROKER), None);
    }

    #[test]
    fn broker_activation_is_denied_for_every_context() {
        // Local-server context.
        assert_eq!(
            deny_com_activation(&SCHEDULE_SERVICE, CLSCTX_LOCAL_SERVER),
            Some(Broker::TaskScheduler)
        );
        // Remote-server (DCOM) context.
        assert_eq!(
            deny_com_activation(&SCHEDULE_SERVICE, CLSCTX_REMOTE_SERVER),
            Some(Broker::TaskScheduler)
        );
        // In-process context — the case that actually matters for the WMI /
        // Task Scheduler / Shell.Application proxies, which are created in-proc
        // and only *then* broker an out-of-process call. Must still deny.
        assert_eq!(
            deny_com_activation(&WBEM_LOCATOR, CLSCTX_INPROC_SERVER),
            Some(Broker::WmiLocator)
        );
        // Permissive CLSCTX_ALL.
        assert_eq!(
            deny_com_activation(&WBEM_LOCATOR, CLSCTX_ALL),
            Some(Broker::WmiLocator)
        );
    }

    #[test]
    fn non_broker_activation_is_allowed_in_any_context() {
        assert_eq!(
            deny_com_activation(&NOT_A_BROKER, CLSCTX_INPROC_SERVER),
            None
        );
        assert_eq!(
            deny_com_activation(&NOT_A_BROKER, CLSCTX_LOCAL_SERVER),
            None
        );
        assert_eq!(deny_com_activation(&NOT_A_BROKER, CLSCTX_ALL), None);
    }

    #[test]
    fn wmi_and_new_monikers_are_denied() {
        assert!(deny_com_moniker("winmgmts:\\\\.\\root\\cimv2"));
        assert!(deny_com_moniker("WinMgmtS:root/cimv2"));
        assert!(deny_com_moniker(
            "  new:{0F87369F-A4E5-4CFC-BD3E-73E6154572DD}"
        ));
        assert!(deny_com_moniker("New:Schedule.Service"));
    }

    #[test]
    fn benign_monikers_are_allowed() {
        assert!(!deny_com_moniker("WinNT://domain/user"));
        assert!(!deny_com_moniker("LDAP://CN=x"));
        assert!(!deny_com_moniker(
            "clsid:00000000-0000-0000-0000-000000000000"
        ));
        assert!(!deny_com_moniker("C:\\path\\to\\file.docx"));
    }

    #[test]
    fn broker_launcher_exes_match_by_basename_any_spelling() {
        assert_eq!(is_broker_launcher_exe("wmic.exe"), Some("wmic.exe"));
        assert_eq!(
            is_broker_launcher_exe(r"C:\Windows\System32\wbem\WMIC.EXE"),
            Some("wmic.exe")
        );
        assert_eq!(is_broker_launcher_exe("schtasks"), Some("schtasks.exe"));
        assert_eq!(
            is_broker_launcher_exe("/c/Windows/System32/sc.exe"),
            Some("sc.exe")
        );
        assert_eq!(is_broker_launcher_exe("\"C:\\W\\at.exe\""), Some("at.exe"));
    }

    #[test]
    fn ordinary_toolchain_exes_are_not_broker_launchers() {
        for exe in [
            "gcc.exe",
            "git.exe",
            "cargo.exe",
            "node.exe",
            "bash.exe",
            "cc1.exe",
            "link.exe",
            // Not in the list on purpose: general interpreters are covered by
            // the client-API chokepoint, not by a launch ban.
            "powershell.exe",
            "cmd.exe",
            "cscript.exe",
        ] {
            assert_eq!(is_broker_launcher_exe(exe), None, "{exe} misclassified");
        }
    }
}
