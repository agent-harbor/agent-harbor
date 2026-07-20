// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Guest-readiness doctor: parse macOS security-posture command outputs and
//! decide whether a (SIP-off) macOS guest can host a self-signed
//! EndpointSecurity (`AUTH_EXEC`) client.
//!
//! This is milestone **M1** of the SIP-Off VM Automation initiative
//! (`specs/Public/macOS-SIP-Off-VM-Automation.milestones.org`). It is a **pure
//! parsing + decision library**: every function here takes a `&str` (the raw
//! stdout/stderr of a security-posture command) and returns a typed value. It
//! never shells out, so it builds and unit-tests on any platform, including the
//! SIP-on developer host.
//!
//! # Background
//!
//! From the strategy research: a self-signed ES `AUTH_EXEC` client runs on a
//! **SIP-disabled** host with **no Apple grant**, provided the client's
//! entitlement is embedded in an ad-hoc signature, it runs as root, and it has
//! Full Disk Access. Two packagings exist:
//!
//! - **`Daemon`** — a bare root CLI daemon. Needs only `csrutil disable`.
//! - **`SystemExtension`** — a `.systemextension`. *Additionally* needs AMFI
//!   disabled via a boot-arg (`amfi_get_out_of_my_way=0x1` et al.) **and**
//!   `systemextensionsctl developer on`.
//!
//! # Out of scope for this static posture check
//!
//! Two prerequisites are **runtime / TCC gates**, not statically observable
//! security posture, and are therefore intentionally **not** modeled by
//! [`es_client_ready`]:
//!
//! - Running as **root** (`ERR_NOT_PRIVILEGED` from `es_new_client` at runtime).
//! - **Full Disk Access** granted to the binary (a TCC grant;
//!   `ERR_NOT_PERMITTED` at runtime).
//!
//! These are checked at daemon start (see M3), not by a state doctor.
//!
//! # Commands parsed
//!
//! | State      | Command                            | Parser |
//! |------------|------------------------------------|--------|
//! | SIP        | `csrutil status`                   | [`parse_sip_status`] |
//! | AMFI flags | `nvram boot-args`                  | [`parse_boot_args`]  |
//! | Dev mode   | `systemextensionsctl developer`    | [`parse_developer_mode`] |

use std::fmt;

// ---------------------------------------------------------------------------
// SIP (System Integrity Protection)
// ---------------------------------------------------------------------------

/// A single System Integrity Protection sub-protection, as reported in the
/// per-protection "Configuration:" block of a custom `csrutil status`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SipProtection {
    /// The protection name exactly as printed (e.g. `"Kext Signing"`).
    pub name: String,
    /// Whether this individual protection is enabled.
    pub enabled: bool,
}

/// The System Integrity Protection state parsed from `csrutil status`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SipState {
    /// `System Integrity Protection status: enabled.`
    Enabled,
    /// `System Integrity Protection status: disabled.`
    Disabled,
    /// A custom / partial configuration — `csrutil status` printed a
    /// "Configuration:" block listing individual protections. Carries the
    /// per-protection breakdown in the order printed.
    Custom(Vec<SipProtection>),
}

impl SipState {
    /// Whether SIP is effectively disabled for the purpose of hosting a
    /// self-signed ES client.
    ///
    /// - [`SipState::Disabled`] → `true`.
    /// - [`SipState::Enabled`] → `false`.
    /// - [`SipState::Custom`] → `true` only if **every** listed protection is
    ///   disabled (a partial configuration with any protection still enabled is
    ///   not treated as "SIP off"). An empty protection list is treated as
    ///   *not* disabled, since nothing proves the relevant protections are off.
    pub fn is_disabled(&self) -> bool {
        match self {
            SipState::Disabled => true,
            SipState::Enabled => false,
            SipState::Custom(protections) => {
                !protections.is_empty() && protections.iter().all(|p| !p.enabled)
            }
        }
    }
}

/// Parse the output of `csrutil status` into a [`SipState`].
///
/// Recognized forms (all real `csrutil` output):
///
/// ```text
/// System Integrity Protection status: enabled.
/// ```
/// ```text
/// System Integrity Protection status: disabled.
/// ```
/// ```text
/// System Integrity Protection status: unknown (Custom Configuration).
///
/// Configuration:
///     Apple Internal: disabled
///     Kext Signing: disabled
///     Filesystem Protections: disabled
///     Debugging Restrictions: disabled
///     ...
/// ```
///
/// A custom configuration is detected by the phrase `Custom Configuration`
/// anywhere in the status line; the individual protections are parsed from the
/// `name: enabled|disabled` lines that follow. If a status line is neither the
/// plain `enabled`/`disabled` form nor a custom block, `None` is returned.
pub fn parse_sip_status(output: &str) -> Option<SipState> {
    // Find the "status:" line (there is exactly one in real output).
    let status_line = output.lines().find(|l| l.contains("System Integrity Protection status:"))?;
    let lowered = status_line.to_ascii_lowercase();

    if lowered.contains("custom configuration") {
        let protections = parse_sip_protections(output);
        return Some(SipState::Custom(protections));
    }

    // The state token follows "status:" and ends before the trailing period.
    // Match on the presence of the whole word to avoid "disabled" containing
    // "enabled" ambiguity.
    if lowered.contains("status: disabled") || lowered.contains(": disabled") {
        Some(SipState::Disabled)
    } else if lowered.contains("status: enabled") || lowered.contains(": enabled") {
        Some(SipState::Enabled)
    } else {
        None
    }
}

/// Parse the per-protection lines of a custom `csrutil status` block.
///
/// Each protection line looks like `\tKext Signing: enabled` (leading
/// whitespace, a name, a colon, and `enabled` or `disabled`). Lines that do not
/// carry an `enabled`/`disabled` verdict are ignored (blank lines, the header,
/// and the trailing "unsupported configuration" warning).
fn parse_sip_protections(output: &str) -> Vec<SipProtection> {
    let mut protections = Vec::new();
    for line in output.lines() {
        // Skip the top-level status line — it also contains a colon.
        if line.contains("System Integrity Protection status:") {
            continue;
        }
        let Some((name, value)) = line.rsplit_once(':') else {
            continue;
        };
        let name = name.trim();
        let value = value.trim().to_ascii_lowercase();
        let enabled = match value.as_str() {
            "enabled" => true,
            "disabled" => false,
            _ => continue,
        };
        if name.is_empty() {
            continue;
        }
        protections.push(SipProtection {
            name: name.to_string(),
            enabled,
        });
    }
    protections
}

// ---------------------------------------------------------------------------
// AMFI (Apple Mobile File Integrity) boot-args
// ---------------------------------------------------------------------------

/// The AMFI-relevant boot-args state parsed from `nvram boot-args`.
///
/// Each field is `true` when the corresponding AMFI boot-arg is present with a
/// non-zero value (`=1` or `=0x1`). All three fields are `false` when `boot-args`
/// is unset (the `nvram` "variable not found" error form) or contains no AMFI
/// flags.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AmfiState {
    /// `amfi_get_out_of_my_way` (the canonical AMFI kill-switch).
    pub get_out_of_my_way: bool,
    /// `amfi_allow_any_signature`.
    pub allow_any_signature: bool,
    /// `amfi_allow_unsigned_code`.
    pub allow_unsigned_code: bool,
    /// The raw `boot-args` value, or `None` when the variable is unset.
    pub raw_boot_args: Option<String>,
}

impl AmfiState {
    /// Whether at least one AMFI-disabling boot-arg is present and non-zero.
    ///
    /// A `.systemextension` self-signed ES client requires AMFI to be relaxed;
    /// any of the three recognized flags satisfies this posture check.
    pub fn has_amfi_disabling_flag(&self) -> bool {
        self.get_out_of_my_way || self.allow_any_signature || self.allow_unsigned_code
    }
}

/// Parse the output of `nvram boot-args` into an [`AmfiState`].
///
/// Handles three real cases:
///
/// 1. **Unset** — `nvram` prints an error to stderr and exits non-zero:
///    ```text
///    nvram: Error getting variable - 'boot-args': (iokit/common) data was not found
///    ```
///    This is a valid "no flags" state, not a parse failure: all flags `false`,
///    `raw_boot_args = None`.
///
/// 2. **Set** — a tab-separated key/value line:
///    ```text
///    boot-args<TAB>-v amfi_get_out_of_my_way=0x1
///    ```
///    The value is scanned for the three AMFI flags; `=1` and `=0x1` are both
///    accepted, and a flag is only counted when its value is non-zero.
///
/// 3. **Set, no AMFI flags** — e.g. `boot-args\t-v`: all flags `false`,
///    `raw_boot_args = Some("-v")`.
///
/// Because this always yields a well-defined state, it returns [`AmfiState`]
/// directly rather than an `Option`.
pub fn parse_boot_args(output: &str) -> AmfiState {
    // Unset case: nvram could not find the variable.
    let trimmed = output.trim();
    if trimmed.is_empty()
        || (trimmed.contains("boot-args") && trimmed.contains("data was not found"))
        || trimmed.contains("Error getting variable")
    {
        return AmfiState::default();
    }

    // Locate the boot-args value. Real output is `boot-args\t<value>`; be
    // lenient and also accept a bare value line without the key.
    let value = output
        .lines()
        .find_map(|line| {
            // Drop the tab/whitespace separator that follows the "boot-args" key.
            line.trim_end()
                .strip_prefix("boot-args")
                .map(|rest| rest.trim_start().to_string())
        })
        .unwrap_or_else(|| trimmed.to_string());

    AmfiState {
        get_out_of_my_way: flag_is_set(&value, "amfi_get_out_of_my_way"),
        allow_any_signature: flag_is_set(&value, "amfi_allow_any_signature"),
        allow_unsigned_code: flag_is_set(&value, "amfi_allow_unsigned_code"),
        raw_boot_args: Some(value),
    }
}

/// Whether `flag=<non-zero>` appears in a boot-args value string.
///
/// Accepts decimal (`=1`) and hex (`=0x1`) values; returns `false` for a
/// zero-valued flag (`=0`, `=0x0`) or an absent flag. Matching is
/// whitespace-delimited so `amfi_get_out_of_my_way` does not spuriously match a
/// longer token.
fn flag_is_set(boot_args: &str, flag: &str) -> bool {
    boot_args.split_whitespace().any(|token| {
        let Some((name, value)) = token.split_once('=') else {
            return false;
        };
        if name != flag {
            return false;
        }
        parse_bootarg_value(value).is_some_and(|v| v != 0)
    })
}

/// Parse a boot-arg numeric value that may be decimal or `0x`-prefixed hex.
fn parse_bootarg_value(value: &str) -> Option<u64> {
    let value = value.trim();
    if let Some(hex) = value.strip_prefix("0x").or_else(|| value.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).ok()
    } else {
        value.parse::<u64>().ok()
    }
}

// ---------------------------------------------------------------------------
// OSSystemExtensions developer mode
// ---------------------------------------------------------------------------

/// OSSystemExtensions developer-mode state parsed from
/// `systemextensionsctl developer`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DevMode {
    /// Developer mode is on (`systemextensionsctl developer on` has been run).
    On,
    /// Developer mode is off.
    Off,
}

/// Parse the output of `systemextensionsctl developer` into a [`DevMode`].
///
/// The real command (`systemextensionsctl developer [on|off]`, run with no
/// argument to query, or with `on`/`off` to set-and-confirm) prints exactly one
/// of these state lines:
///
/// ```text
/// Developer mode is on
/// ```
/// ```text
/// Developer mode is off
/// ```
///
/// Returns `None` when the state cannot be determined — most importantly the
/// **SIP-on** case, where the tool refuses and prints (captured live on the
/// SIP-on dev host):
///
/// ```text
/// At this time, this tool cannot be used if System Integrity Protection is enabled.
/// This limitation will be removed in the near future.
/// Please remember to re-enable System Integrity Protection!
/// ```
///
/// Developer mode is meaningless while SIP is on (the `SystemExtension` path is
/// unusable anyway), so an indeterminate result is the honest answer rather than
/// a guessed `Off`.
pub fn parse_developer_mode(output: &str) -> Option<DevMode> {
    let lowered = output.to_ascii_lowercase();
    if lowered.contains("developer mode is on") {
        Some(DevMode::On)
    } else if lowered.contains("developer mode is off") {
        Some(DevMode::Off)
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// ES-readiness decision
// ---------------------------------------------------------------------------

/// How the EndpointSecurity client is packaged, which determines its
/// prerequisites.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Packaging {
    /// A bare root CLI daemon. Needs only SIP disabled.
    Daemon,
    /// A `.systemextension`. Additionally needs an AMFI-disabling boot-arg and
    /// developer mode on.
    SystemExtension,
}

/// A single unmet prerequisite for hosting a self-signed ES client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Prerequisite {
    /// SIP must be disabled (`csrutil disable`).
    SipDisabled,
    /// An AMFI-disabling boot-arg must be present (e.g.
    /// `amfi_get_out_of_my_way=0x1`).
    AmfiDisablingBootArg,
    /// OSSystemExtensions developer mode must be on
    /// (`systemextensionsctl developer on`).
    DeveloperModeOn,
}

impl fmt::Display for Prerequisite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Prerequisite::SipDisabled => "SIP disabled (csrutil disable)",
            Prerequisite::AmfiDisablingBootArg => {
                "AMFI-disabling boot-arg (e.g. amfi_get_out_of_my_way=0x1)"
            }
            Prerequisite::DeveloperModeOn => "developer mode on (systemextensionsctl developer on)",
        };
        f.write_str(s)
    }
}

/// The verdict of [`es_client_ready`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EsReadiness {
    /// All static prerequisites for the requested packaging are satisfied.
    Ready,
    /// One or more prerequisites are unmet. Carries each unmet prerequisite in a
    /// stable order (SIP, then AMFI, then developer mode).
    Missing(Vec<Prerequisite>),
}

/// Decide whether a guest with the given security posture can host a
/// self-signed EndpointSecurity `AUTH_EXEC` client for the requested
/// `packaging`.
///
/// Rules (from the strategy research):
///
/// - **Any** packaging requires SIP disabled.
/// - **`SystemExtension`** additionally requires an AMFI-disabling boot-arg
///   **and** developer mode on. `devmode` is `None` when the state could not be
///   determined (e.g. SIP still on), which is treated as "not on" and reported
///   as [`Prerequisite::DeveloperModeOn`] missing.
///
/// Returns [`EsReadiness::Ready`] when every prerequisite is met, otherwise
/// [`EsReadiness::Missing`] naming each unmet prerequisite in a stable order.
///
/// Root and Full Disk Access are runtime/TCC gates and are intentionally **not**
/// checked here — see the module documentation.
pub fn es_client_ready(
    sip: &SipState,
    amfi: &AmfiState,
    devmode: Option<DevMode>,
    packaging: Packaging,
) -> EsReadiness {
    let mut missing = Vec::new();

    if !sip.is_disabled() {
        missing.push(Prerequisite::SipDisabled);
    }

    if packaging == Packaging::SystemExtension {
        if !amfi.has_amfi_disabling_flag() {
            missing.push(Prerequisite::AmfiDisablingBootArg);
        }
        if devmode != Some(DevMode::On) {
            missing.push(Prerequisite::DeveloperModeOn);
        }
    }

    if missing.is_empty() {
        EsReadiness::Ready
    } else {
        EsReadiness::Missing(missing)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // -------------------------------------------------------------------
    // Fixture provenance
    // -------------------------------------------------------------------
    // LIVE (captured on this SIP-on Apple Silicon dev host, 2026-07-20):
    //   * SIP_ENABLED            — `csrutil status`
    //   * BOOT_ARGS_UNSET        — `nvram boot-args` (stderr, exit 1)
    //   * DEVMODE_SIP_BLOCKED    — `systemextensionsctl developer`
    // CONSTRUCTED from the known real formats (cannot be produced on a SIP-on
    // host, hand-written from documented `csrutil`/`nvram`/`systemextensionsctl`
    // output — "Developer mode is on/off" confirmed via the systemextensionsctl(8)
    // man page):
    //   * SIP_DISABLED, SIP_CUSTOM_ALL_DISABLED, SIP_CUSTOM_PARTIAL
    //   * BOOT_ARGS_* variants with AMFI flags
    //   * DEVMODE_ON / DEVMODE_OFF

    // ---- Live fixtures ----
    const SIP_ENABLED: &str = "System Integrity Protection status: enabled.\n";
    const BOOT_ARGS_UNSET: &str =
        "nvram: Error getting variable - 'boot-args': (iokit/common) data was not found\n";
    const DEVMODE_SIP_BLOCKED: &str = "At this time, this tool cannot be used if System Integrity Protection is enabled.\nThis limitation will be removed in the near future.\nPlease remember to re-enable System Integrity Protection!\n";

    // ---- Constructed fixtures ----
    const SIP_DISABLED: &str = "System Integrity Protection status: disabled.\n";
    const SIP_CUSTOM_ALL_DISABLED: &str = "System Integrity Protection status: unknown (Custom Configuration).\n\nConfiguration:\n\tApple Internal: disabled\n\tKext Signing: disabled\n\tFilesystem Protections: disabled\n\tDebugging Restrictions: disabled\n\tDTrace Restrictions: disabled\n\tNVRAM Protections: disabled\n\tBaseSystem Verification: disabled\n\nThis is an unsupported configuration, likely to break in the future and leave your machine in an unknown state.\n";
    const SIP_CUSTOM_PARTIAL: &str = "System Integrity Protection status: unknown (Custom Configuration).\n\nConfiguration:\n\tApple Internal: disabled\n\tKext Signing: disabled\n\tFilesystem Protections: enabled\n\tDebugging Restrictions: enabled\n\tDTrace Restrictions: disabled\n\tNVRAM Protections: enabled\n\tBaseSystem Verification: enabled\n\nThis is an unsupported configuration, likely to break in the future and leave your machine in an unknown state.\n";

    const DEVMODE_ON: &str = "Developer mode is on\n";
    const DEVMODE_OFF: &str = "Developer mode is off\n";

    // -------------------------------------------------------------------
    // SIP parsing
    // -------------------------------------------------------------------

    #[test]
    fn sip_enabled_parses() {
        assert_eq!(parse_sip_status(SIP_ENABLED), Some(SipState::Enabled));
        assert!(!SipState::Enabled.is_disabled());
    }

    #[test]
    fn sip_disabled_parses() {
        assert_eq!(parse_sip_status(SIP_DISABLED), Some(SipState::Disabled));
        assert!(SipState::Disabled.is_disabled());
    }

    #[test]
    fn sip_custom_all_disabled_parses_and_counts_as_disabled() {
        let state = parse_sip_status(SIP_CUSTOM_ALL_DISABLED).expect("custom parses");
        let SipState::Custom(protections) = &state else {
            panic!("expected Custom, got {state:?}");
        };
        assert_eq!(protections.len(), 7);
        assert_eq!(
            protections[0],
            SipProtection {
                name: "Apple Internal".to_string(),
                enabled: false,
            }
        );
        assert_eq!(protections[1].name, "Kext Signing");
        assert!(protections.iter().all(|p| !p.enabled));
        // All protections disabled → effectively disabled.
        assert!(state.is_disabled());
    }

    #[test]
    fn sip_custom_partial_parses_and_is_not_disabled() {
        let state = parse_sip_status(SIP_CUSTOM_PARTIAL).expect("custom parses");
        let SipState::Custom(protections) = &state else {
            panic!("expected Custom, got {state:?}");
        };
        assert_eq!(protections.len(), 7);
        // Spot-check a couple of per-protection verdicts.
        let by_name = |name: &str| {
            protections
                .iter()
                .find(|p| p.name == name)
                .unwrap_or_else(|| panic!("missing {name}"))
                .enabled
        };
        assert!(!by_name("Kext Signing"));
        assert!(by_name("Filesystem Protections"));
        assert!(by_name("NVRAM Protections"));
        // Some protections still enabled → NOT effectively disabled.
        assert!(!state.is_disabled());
    }

    #[test]
    fn sip_empty_custom_list_is_not_disabled() {
        // A Custom variant with no parsed protections must not read as disabled.
        assert!(!SipState::Custom(vec![]).is_disabled());
    }

    #[test]
    fn sip_unrecognized_output_returns_none() {
        assert_eq!(parse_sip_status("totally unrelated text\n"), None);
    }

    // -------------------------------------------------------------------
    // boot-args / AMFI parsing
    // -------------------------------------------------------------------

    #[test]
    fn boot_args_unset_is_no_flags_not_a_failure() {
        let state = parse_boot_args(BOOT_ARGS_UNSET);
        assert_eq!(state, AmfiState::default());
        assert_eq!(state.raw_boot_args, None);
        assert!(!state.has_amfi_disabling_flag());
    }

    #[test]
    fn boot_args_get_out_of_my_way_hex() {
        let state = parse_boot_args("boot-args\tamfi_get_out_of_my_way=0x1\n");
        assert!(state.get_out_of_my_way);
        assert!(!state.allow_any_signature);
        assert!(!state.allow_unsigned_code);
        assert!(state.has_amfi_disabling_flag());
        assert_eq!(
            state.raw_boot_args.as_deref(),
            Some("amfi_get_out_of_my_way=0x1")
        );
    }

    #[test]
    fn boot_args_get_out_of_my_way_decimal() {
        let state = parse_boot_args("boot-args\tamfi_get_out_of_my_way=1\n");
        assert!(state.get_out_of_my_way);
        assert!(state.has_amfi_disabling_flag());
    }

    #[test]
    fn boot_args_allow_any_signature() {
        let state = parse_boot_args("boot-args\tamfi_allow_any_signature=0x1\n");
        assert!(state.allow_any_signature);
        assert!(!state.get_out_of_my_way);
        assert!(state.has_amfi_disabling_flag());
    }

    #[test]
    fn boot_args_allow_unsigned_code_decimal() {
        let state = parse_boot_args("boot-args\tamfi_allow_unsigned_code=1\n");
        assert!(state.allow_unsigned_code);
        assert!(state.has_amfi_disabling_flag());
    }

    #[test]
    fn boot_args_flags_mixed_with_other_args() {
        // AMFI flag alongside an unrelated verbose-boot flag.
        let state = parse_boot_args("boot-args\t-v amfi_get_out_of_my_way=0x1\n");
        assert!(state.get_out_of_my_way);
        assert!(state.has_amfi_disabling_flag());
        assert_eq!(
            state.raw_boot_args.as_deref(),
            Some("-v amfi_get_out_of_my_way=0x1")
        );
    }

    #[test]
    fn boot_args_all_three_flags() {
        let state = parse_boot_args(
            "boot-args\t-v amfi_get_out_of_my_way=0x1 amfi_allow_any_signature=1 amfi_allow_unsigned_code=0x1\n",
        );
        assert!(state.get_out_of_my_way);
        assert!(state.allow_any_signature);
        assert!(state.allow_unsigned_code);
    }

    #[test]
    fn boot_args_set_but_no_amfi_flags() {
        let state = parse_boot_args("boot-args\t-v\n");
        assert!(!state.has_amfi_disabling_flag());
        assert_eq!(state.raw_boot_args.as_deref(), Some("-v"));
    }

    #[test]
    fn boot_args_zero_valued_flag_is_not_set() {
        // Explicitly-zero flags must not count as AMFI-disabling.
        let dec = parse_boot_args("boot-args\tamfi_get_out_of_my_way=0\n");
        assert!(!dec.get_out_of_my_way);
        let hex = parse_boot_args("boot-args\tamfi_get_out_of_my_way=0x0\n");
        assert!(!hex.get_out_of_my_way);
    }

    #[test]
    fn boot_args_similar_token_does_not_false_match() {
        // A token that merely contains the flag name as a prefix must not match.
        let state = parse_boot_args("boot-args\tamfi_get_out_of_my_way_extra=0x1\n");
        assert!(!state.get_out_of_my_way);
    }

    // -------------------------------------------------------------------
    // developer mode parsing
    // -------------------------------------------------------------------

    #[test]
    fn devmode_on_parses() {
        assert_eq!(parse_developer_mode(DEVMODE_ON), Some(DevMode::On));
    }

    #[test]
    fn devmode_off_parses() {
        assert_eq!(parse_developer_mode(DEVMODE_OFF), Some(DevMode::Off));
    }

    #[test]
    fn devmode_sip_blocked_is_indeterminate() {
        // On the SIP-on host the tool refuses; state is unknown, not Off.
        assert_eq!(parse_developer_mode(DEVMODE_SIP_BLOCKED), None);
    }

    // -------------------------------------------------------------------
    // es_client_ready — full truth table
    // -------------------------------------------------------------------

    fn amfi_on() -> AmfiState {
        parse_boot_args("boot-args\tamfi_get_out_of_my_way=0x1\n")
    }
    fn amfi_off() -> AmfiState {
        parse_boot_args(BOOT_ARGS_UNSET)
    }

    // ---- Daemon: needs only SIP disabled ----

    #[test]
    fn daemon_ready_when_sip_disabled() {
        // AMFI and devmode are irrelevant for a Daemon.
        assert_eq!(
            es_client_ready(&SipState::Disabled, &amfi_off(), None, Packaging::Daemon),
            EsReadiness::Ready
        );
        // Still Ready even with SIP-on-blocked devmode and no AMFI flags.
        assert_eq!(
            es_client_ready(
                &SipState::Disabled,
                &amfi_off(),
                Some(DevMode::Off),
                Packaging::Daemon
            ),
            EsReadiness::Ready
        );
    }

    #[test]
    fn daemon_missing_sip_when_enabled() {
        assert_eq!(
            es_client_ready(
                &SipState::Enabled,
                &amfi_on(),
                Some(DevMode::On),
                Packaging::Daemon
            ),
            EsReadiness::Missing(vec![Prerequisite::SipDisabled])
        );
    }

    #[test]
    fn daemon_ready_with_custom_all_disabled_sip() {
        let sip = parse_sip_status(SIP_CUSTOM_ALL_DISABLED).unwrap();
        assert_eq!(
            es_client_ready(&sip, &amfi_off(), None, Packaging::Daemon),
            EsReadiness::Ready
        );
    }

    #[test]
    fn daemon_missing_sip_with_custom_partial_sip() {
        let sip = parse_sip_status(SIP_CUSTOM_PARTIAL).unwrap();
        assert_eq!(
            es_client_ready(&sip, &amfi_off(), None, Packaging::Daemon),
            EsReadiness::Missing(vec![Prerequisite::SipDisabled])
        );
    }

    // ---- SystemExtension: needs SIP disabled + AMFI + devmode on ----

    #[test]
    fn sysext_ready_when_all_satisfied() {
        assert_eq!(
            es_client_ready(
                &SipState::Disabled,
                &amfi_on(),
                Some(DevMode::On),
                Packaging::SystemExtension
            ),
            EsReadiness::Ready
        );
    }

    #[test]
    fn sysext_missing_all_when_nothing_satisfied() {
        // SIP enabled, no AMFI, devmode indeterminate (None).
        assert_eq!(
            es_client_ready(
                &SipState::Enabled,
                &amfi_off(),
                None,
                Packaging::SystemExtension
            ),
            EsReadiness::Missing(vec![
                Prerequisite::SipDisabled,
                Prerequisite::AmfiDisablingBootArg,
                Prerequisite::DeveloperModeOn,
            ])
        );
    }

    #[test]
    fn sysext_missing_amfi_and_devmode_when_only_sip_ok() {
        assert_eq!(
            es_client_ready(
                &SipState::Disabled,
                &amfi_off(),
                Some(DevMode::Off),
                Packaging::SystemExtension
            ),
            EsReadiness::Missing(vec![
                Prerequisite::AmfiDisablingBootArg,
                Prerequisite::DeveloperModeOn,
            ])
        );
    }

    #[test]
    fn sysext_missing_only_amfi() {
        assert_eq!(
            es_client_ready(
                &SipState::Disabled,
                &amfi_off(),
                Some(DevMode::On),
                Packaging::SystemExtension
            ),
            EsReadiness::Missing(vec![Prerequisite::AmfiDisablingBootArg])
        );
    }

    #[test]
    fn sysext_missing_only_devmode_when_indeterminate() {
        // devmode None (SIP-blocked reading) counts as not-on.
        assert_eq!(
            es_client_ready(
                &SipState::Disabled,
                &amfi_on(),
                None,
                Packaging::SystemExtension
            ),
            EsReadiness::Missing(vec![Prerequisite::DeveloperModeOn])
        );
    }

    #[test]
    fn sysext_missing_only_devmode_when_off() {
        assert_eq!(
            es_client_ready(
                &SipState::Disabled,
                &amfi_on(),
                Some(DevMode::Off),
                Packaging::SystemExtension
            ),
            EsReadiness::Missing(vec![Prerequisite::DeveloperModeOn])
        );
    }

    #[test]
    fn sysext_missing_sip_and_devmode_when_amfi_ok() {
        assert_eq!(
            es_client_ready(
                &SipState::Enabled,
                &amfi_on(),
                Some(DevMode::Off),
                Packaging::SystemExtension
            ),
            EsReadiness::Missing(vec![
                Prerequisite::SipDisabled,
                Prerequisite::DeveloperModeOn,
            ])
        );
    }

    #[test]
    fn sysext_missing_sip_and_amfi_when_devmode_ok() {
        assert_eq!(
            es_client_ready(
                &SipState::Enabled,
                &amfi_off(),
                Some(DevMode::On),
                Packaging::SystemExtension
            ),
            EsReadiness::Missing(vec![
                Prerequisite::SipDisabled,
                Prerequisite::AmfiDisablingBootArg,
            ])
        );
    }

    #[test]
    fn prerequisite_display_is_human_readable() {
        assert!(Prerequisite::SipDisabled.to_string().contains("csrutil disable"));
        assert!(
            Prerequisite::AmfiDisablingBootArg
                .to_string()
                .contains("amfi_get_out_of_my_way")
        );
        assert!(Prerequisite::DeveloperModeOn.to_string().contains("developer mode on"));
    }
}
