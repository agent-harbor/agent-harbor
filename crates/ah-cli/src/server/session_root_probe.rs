// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Can the account this executor runs agent sessions as become root?
//!
//! The informational exposure label of `specs/Executor-Enrollment.md` §3.1.1
//! ("Identity domains"): on a personal, BYO or operator host the agent
//! session and the executor's identity share one operating system, so a
//! session account that can become root (or Administrator) can read the SVID
//! key (§2.3.3). The enrollment daemon reports the answer in its `Hello`
//! ([`ah_domain_types::executor_features::session_root`]), the executor
//! listing shows it, and `ah health` prints it for this host. Nothing is
//! refused or placed differently because of it (owner decision, 2026-10-26).
//!
//! What is asked, per platform:
//!
//! - **Unix**: whether the account has a passwordless `sudo` rule to root for
//!   every command (`sudo -n -l`, or `sudo -n -l -U <account>` from a root
//!   daemon), or a `permit nopass` `doas` rule (`doas -C /etc/doas.conf`,
//!   run as the account), or is uid 0. `-n` never prompts, so the probe
//!   cannot block on a password.
//! - **Windows**: whether the account is a member of the local Administrators
//!   group (`S-1-5-32-544`), directly or through a nested group
//!   (`NetUserGetLocalGroups` with `LG_INCLUDE_INDIRECT`). An Administrator
//!   can elevate, and User Account Control is not a security boundary
//!   (<https://learn.microsoft.com/en-us/windows/security/application-security/application-control/user-account-control/>).
//!
//! The parsers are platform-independent, so they are tested on every host;
//! only the runners are platform-specific.
//!
//! References: `sudo -l` output, <https://www.sudo.ws/docs/man/sudo.man/>
//! (`-l`, `-U`, `-n`) and <https://www.sudo.ws/docs/man/sudoers.man/> (tags,
//! `authenticate`); `doas -C`, <https://man.openbsd.org/doas.1>.

use ah_domain_types::executor_features::session_root::{SessionRootAccess, SessionRootReport};

/// One tool's verdict on the session account, before it is labelled with the
/// account ([`SessionRootReport`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    /// The answer.
    pub access: SessionRootAccess,
    /// How the account gains root, when it can.
    pub via: Option<&'static str>,
    /// One line explaining the answer.
    pub detail: String,
}

impl Verdict {
    fn new(
        access: SessionRootAccess,
        via: Option<&'static str>,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            access,
            via,
            detail: detail.into(),
        }
    }
}

/// Classify the output of `sudo -n -l` (run as the account) or
/// `sudo -n -l -U <account>` (run by root).
///
/// - A rule that runs **every** command (`ALL`) as root without a password
///   (`NOPASSWD:`, or a `Defaults` that turns `authenticate` off) is `Yes`.
/// - Passwordless rules to root for specific commands only are `Unknown`:
///   whether one of those commands reaches a root shell is not analysed.
/// - No rule, a refusal, or a listing that asks for a password (`-n` makes
///   sudo fail instead of prompting, which it does only when no rule is
///   passwordless) is `No`.
/// - Anything else (sudo refused to list another account, unparsable output)
///   is `Unknown`.
pub fn classify_sudo_listing(exit_success: bool, stdout: &str, stderr: &str) -> Verdict {
    let combined = format!("{stdout}\n{stderr}");
    if combined.contains("is not allowed to run sudo") || combined.contains("may not run sudo") {
        return Verdict::new(
            SessionRootAccess::No,
            None,
            "sudo: the account may not run sudo",
        );
    }
    if !exit_success {
        if combined.contains("password is required") {
            return Verdict::new(
                SessionRootAccess::No,
                None,
                "sudo: every rule asks for a password",
            );
        }
        return Verdict::new(
            SessionRootAccess::Unknown,
            None,
            format!("sudo: the listing failed: {}", first_line(&combined)),
        );
    }

    // `Defaults !authenticate` makes every rule passwordless.
    let mut no_authentication = false;
    let mut in_defaults = false;
    let mut in_rules = false;
    let mut limited: Option<String> = None;
    for line in stdout.lines() {
        if !line.starts_with(char::is_whitespace) {
            let header = line.trim();
            in_defaults = header.starts_with("Matching Defaults entries");
            in_rules = header.contains("may run the following commands");
            continue;
        }
        let entry = line.trim();
        if entry.is_empty() {
            continue;
        }
        if in_defaults {
            if entry.split(',').any(|option| option.trim() == "!authenticate") {
                no_authentication = true;
            }
            continue;
        }
        if !in_rules {
            continue;
        }
        match classify_sudo_rule(entry, no_authentication) {
            RuleReach::EveryCommand => {
                return Verdict::new(
                    SessionRootAccess::Yes,
                    Some("sudo"),
                    format!("sudo: {entry}"),
                );
            }
            RuleReach::SomeCommands => {
                limited.get_or_insert_with(|| entry.to_string());
            }
            RuleReach::Nothing => {}
        }
    }
    match limited {
        Some(entry) => Verdict::new(
            SessionRootAccess::Unknown,
            None,
            format!(
                "sudo: passwordless to root for specific commands only ({entry}); whether one \
                 of them reaches a root shell is not analysed"
            ),
        ),
        None => Verdict::new(
            SessionRootAccess::No,
            None,
            "sudo: no passwordless rule to root",
        ),
    }
}

/// What one `sudo -l` rule line grants.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RuleReach {
    /// Every command, as root, without a password.
    EveryCommand,
    /// Some commands, as root, without a password.
    SomeCommands,
    /// Nothing as root without a password.
    Nothing,
}

/// Classify one rule line of a `sudo -l` listing, such as
/// `(ALL : ALL) NOPASSWD: ALL` or `(root) NOPASSWD: /bin/ls, PASSWD: /bin/rm`.
///
/// A missing `(runas)` list runs as root. Tags (`NOPASSWD:`, `PASSWD:`,
/// `SETENV:`, …) apply to the command they precede and to every later
/// command of the same line until another tag changes them (sudoers(5),
/// "Tag_Spec").
fn classify_sudo_rule(entry: &str, no_authentication: bool) -> RuleReach {
    let (runas, commands) = match entry.strip_prefix('(') {
        Some(rest) => match rest.split_once(')') {
            Some((runas, commands)) => (Some(runas), commands),
            None => return RuleReach::Nothing,
        },
        None => (None, entry),
    };
    let as_root = match runas {
        None => true,
        Some(runas) => {
            // `(users : groups)`: only the user list decides the target uid.
            // A negated entry (`(ALL, !root)`, sudoers(5) "Runas_List")
            // excludes that target, so a list that negates root does not run
            // as root however broad the rest of it is.
            let users: Vec<&str> =
                runas.split(':').next().unwrap_or_default().split(',').map(str::trim).collect();
            let is_root = |user: &str| user == "root" || user == "#0";
            users.iter().any(|user| *user == "ALL" || is_root(user))
                && !users
                    .iter()
                    .any(|user| user.strip_prefix('!').map(str::trim).is_some_and(is_root))
        }
    };
    if !as_root {
        return RuleReach::Nothing;
    }
    let mut passwordless = no_authentication;
    let mut reach = RuleReach::Nothing;
    for spec in commands.split(',') {
        let mut command = spec.trim();
        // Peel the tags (`NOPASSWD:`, `PASSWD:`, `SETENV:`, …).
        while let Some((tag, rest)) = command.split_once(':') {
            let tag = tag.trim();
            if tag.is_empty() || !tag.chars().all(|c| c.is_ascii_uppercase() || c == '_') {
                break;
            }
            match tag {
                "NOPASSWD" => passwordless = true,
                "PASSWD" => passwordless = false,
                _ => {}
            }
            command = rest.trim();
        }
        if !passwordless || command.is_empty() {
            continue;
        }
        if command == "ALL" {
            return RuleReach::EveryCommand;
        }
        reach = RuleReach::SomeCommands;
    }
    reach
}

/// Classify the output of `doas -C /etc/doas.conf true` run as the account:
/// doas prints `permit nopass`, `permit` or `deny` for the account running
/// the command as root (doas(1), `-C`).
pub fn classify_doas_check(exit_success: bool, stdout: &str, stderr: &str) -> Verdict {
    let answer = stdout.trim();
    if answer.starts_with("permit") && answer.split_whitespace().any(|word| word == "nopass") {
        return Verdict::new(
            SessionRootAccess::Yes,
            Some("doas"),
            format!("doas: {answer}"),
        );
    }
    if answer.starts_with("permit") {
        return Verdict::new(
            SessionRootAccess::No,
            None,
            "doas: permitted with a password",
        );
    }
    if answer.starts_with("deny") {
        return Verdict::new(SessionRootAccess::No, None, "doas: denied");
    }
    Verdict::new(
        SessionRootAccess::Unknown,
        None,
        format!(
            "doas: the check {}: {}",
            if exit_success {
                "answered nothing usable"
            } else {
                "failed"
            },
            first_line(&format!("{stdout}\n{stderr}"))
        ),
    )
}

/// Combine the per-tool verdicts: any path to root makes it `Yes`; otherwise
/// a tool that could not answer leaves it `Unknown`; otherwise `No`. No tool
/// at all (`verdicts` empty) is `No`.
pub fn combine(account: Option<String>, verdicts: &[Verdict]) -> SessionRootReport {
    if let Some(yes) = verdicts.iter().find(|v| v.access == SessionRootAccess::Yes) {
        return SessionRootReport {
            access: SessionRootAccess::Yes,
            account,
            via: yes.via.map(str::to_string),
            detail: Some(yes.detail.clone()),
        };
    }
    let detail = if verdicts.is_empty() {
        "neither sudo nor doas is installed".to_string()
    } else {
        verdicts.iter().map(|v| v.detail.as_str()).collect::<Vec<_>>().join("; ")
    };
    let access = if verdicts.iter().any(|v| v.access == SessionRootAccess::Unknown) {
        SessionRootAccess::Unknown
    } else {
        SessionRootAccess::No
    };
    SessionRootReport {
        access,
        account,
        via: None,
        detail: Some(detail),
    }
}

fn first_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("no output")
        .chars()
        .take(200)
        .collect()
}

/// Probe this host: resolve the account its sessions run as when no request
/// decides it (`in_vm_local_services::session_account_for_report`)
/// and ask whether it can become root. Blocking (it runs `sudo`/`doas` or
/// queries the account database); callers on an async runtime run it on a
/// blocking thread.
///
/// Never fails: anything it cannot answer is
/// [`SessionRootAccess::Unknown`], with the reason in `detail`.
pub fn probe_session_root() -> SessionRootReport {
    let target = match crate::server::in_vm_local_services::session_account_for_report() {
        Ok(target) => target,
        Err(reason) => {
            return SessionRootReport::unknown(
                None,
                format!("the session account is decided per request: {reason}"),
            );
        }
    };
    platform::probe(&target)
}

/// The `ah health` section for `report`: the verdict, the account, the
/// probe's explanation and what it means.
pub fn format_human(report: &SessionRootReport) -> String {
    let mut out = String::from("\nSession account root access: ");
    out.push_str(report.access.as_str());
    if let Some(via) = &report.via {
        out.push_str(&format!(" ({via})"));
    }
    if let Some(account) = &report.account {
        out.push_str(&format!(", account '{account}'"));
    }
    out.push('\n');
    if let Some(detail) = &report.detail {
        out.push_str(&format!("  {detail}\n"));
    }
    let meaning = match report.access {
        SessionRootAccess::Yes => {
            "  Agent sessions here can become root, so they can read an executor identity key \
             on this host and act as the executor. Informational: personal, BYO and operator \
             hosts keep this by design; hosted and managed executors keep the identity out of \
             the session (specs/Executor-Enrollment.md §3.1.1).\n"
        }
        SessionRootAccess::No => "  Agent sessions here cannot become root without a password.\n",
        SessionRootAccess::Unknown => {
            "  Not determined; see the reason above (specs/Executor-Enrollment.md §3.1.1).\n"
        }
    };
    out.push_str(meaning);
    out
}

#[cfg(unix)]
mod platform {
    use ah_process_output::ReliableWaitWithOutput;
    use std::process::{Command, Stdio};
    use std::time::Duration;

    use super::{Verdict, classify_doas_check, classify_sudo_listing, combine};
    use crate::server::in_vm_local_services::SessionAccountForReport;
    use ah_domain_types::executor_features::session_root::{SessionRootAccess, SessionRootReport};

    const DOAS_CANDIDATES: &[&str] = &[
        "/run/wrappers/bin/doas",
        "/usr/bin/doas",
        "/bin/doas",
        "/usr/local/bin/doas",
    ];
    const DOAS_CONFIG: &str = "/etc/doas.conf";
    /// A probe that has not answered by then is reported unknown.
    const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

    pub(super) fn probe(target: &SessionAccountForReport) -> SessionRootReport {
        let account = target.account().to_string();
        if target.is_superuser() {
            return SessionRootReport {
                access: SessionRootAccess::Yes,
                account: Some(account),
                via: Some("uid0".to_string()),
                detail: Some("the session account is uid 0".to_string()),
            };
        }
        let mut verdicts = Vec::new();
        if let Some(sudo) = target.sudo_binary() {
            let argv = target.sudo_listing_argv(&sudo);
            verdicts.push(match run(argv) {
                Ok((success, stdout, stderr)) => classify_sudo_listing(success, &stdout, &stderr),
                Err(error) => Verdict::new(
                    SessionRootAccess::Unknown,
                    None,
                    format!("sudo: could not run the listing: {error}"),
                ),
            });
        }
        let doas = DOAS_CANDIDATES
            .iter()
            .find(|path| std::path::Path::new(path).exists())
            .filter(|_| std::path::Path::new(DOAS_CONFIG).exists());
        if let Some(doas) = doas {
            let argv = target.as_account(vec![
                doas.to_string(),
                "-C".to_string(),
                DOAS_CONFIG.to_string(),
                "true".to_string(),
            ]);
            verdicts.push(match run(argv) {
                Ok((success, stdout, stderr)) => classify_doas_check(success, &stdout, &stderr),
                Err(error) => Verdict::new(
                    SessionRootAccess::Unknown,
                    None,
                    format!("doas: could not run the check: {error}"),
                ),
            });
        }
        combine(Some(account), &verdicts)
    }

    /// Run `argv` with no stdin, bounded by [`PROBE_TIMEOUT`]; return its
    /// success and output.
    fn run(argv: (String, Vec<String>)) -> std::io::Result<(bool, String, String)> {
        let (program, args) = argv;
        let mut child = Command::new(&program)
            .args(&args)
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let deadline = std::time::Instant::now() + PROBE_TIMEOUT;
        loop {
            if child.try_wait()?.is_some() {
                break;
            }
            if std::time::Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    format!("{program} did not answer within {PROBE_TIMEOUT:?}"),
                ));
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        let output = child.reliable_wait_with_output()?;
        Ok((
            output.status.success(),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        ))
    }
}

#[cfg(windows)]
mod platform {
    use crate::server::in_vm_local_services::SessionAccountForReport;
    use ah_domain_types::executor_features::session_root::{SessionRootAccess, SessionRootReport};

    pub(super) fn probe(target: &SessionAccountForReport) -> SessionRootReport {
        let account = target.account().to_string();
        match windows_admin::is_administrator(&account) {
            Ok(true) => SessionRootReport {
                access: SessionRootAccess::Yes,
                account: Some(account),
                via: Some("administrators".to_string()),
                detail: Some(
                    "the session account is a member of the local Administrators group".to_string(),
                ),
            },
            Ok(false) => SessionRootReport {
                access: SessionRootAccess::No,
                account: Some(account),
                via: None,
                detail: Some(
                    "the session account is not a member of the local Administrators group"
                        .to_string(),
                ),
            },
            Err(error) => SessionRootReport::unknown(
                Some(account),
                format!("the Administrators membership could not be read: {error}"),
            ),
        }
    }

    mod windows_admin {
        use windows_sys::Win32::NetworkManagement::NetManagement::{
            LG_INCLUDE_INDIRECT, LOCALGROUP_USERS_INFO_0, MAX_PREFERRED_LENGTH, NERR_Success,
            NetApiBufferFree, NetUserGetLocalGroups,
        };
        use windows_sys::Win32::Security::{
            CreateWellKnownSid, LookupAccountSidW, SECURITY_MAX_SID_SIZE, SID_NAME_USE,
            WinBuiltinAdministratorsSid,
        };

        /// The local Administrators group's name on this host (it is
        /// localized), resolved from its well-known SID `S-1-5-32-544`.
        fn administrators_group_name() -> Result<String, String> {
            let mut sid = [0u8; SECURITY_MAX_SID_SIZE as usize];
            let mut sid_len = SECURITY_MAX_SID_SIZE;
            // SAFETY: `sid` is a writable buffer of `sid_len` bytes, as the
            // API requires; no domain SID is needed for a builtin alias.
            let created = unsafe {
                CreateWellKnownSid(
                    WinBuiltinAdministratorsSid,
                    std::ptr::null_mut(),
                    sid.as_mut_ptr().cast(),
                    &mut sid_len,
                )
            };
            if created == 0 {
                return Err(format!(
                    "CreateWellKnownSid: {}",
                    std::io::Error::last_os_error()
                ));
            }
            let mut name = [0u16; 256];
            let mut name_len = name.len() as u32;
            let mut domain = [0u16; 256];
            let mut domain_len = domain.len() as u32;
            let mut kind: SID_NAME_USE = 0;
            // SAFETY: every buffer is writable for the length passed with it,
            // and `sid` holds the SID `CreateWellKnownSid` wrote.
            let found = unsafe {
                LookupAccountSidW(
                    std::ptr::null(),
                    sid.as_mut_ptr().cast(),
                    name.as_mut_ptr(),
                    &mut name_len,
                    domain.as_mut_ptr(),
                    &mut domain_len,
                    &mut kind,
                )
            };
            if found == 0 {
                return Err(format!(
                    "LookupAccountSidW: {}",
                    std::io::Error::last_os_error()
                ));
            }
            Ok(String::from_utf16_lossy(&name[..name_len as usize]))
        }

        /// Whether `account` (`name` or `DOMAIN\name`) belongs to the local
        /// Administrators group, directly or through a nested group.
        pub(super) fn is_administrator(account: &str) -> Result<bool, String> {
            let administrators = administrators_group_name()?;
            let wide: Vec<u16> = account.encode_utf16().chain(std::iter::once(0)).collect();
            let mut buffer: *mut u8 = std::ptr::null_mut();
            let mut read = 0u32;
            let mut total = 0u32;
            // SAFETY: `wide` is NUL-terminated; the API allocates `buffer`,
            // which is freed below with `NetApiBufferFree` whatever happens.
            let status = unsafe {
                NetUserGetLocalGroups(
                    std::ptr::null(),
                    wide.as_ptr(),
                    0,
                    LG_INCLUDE_INDIRECT,
                    &mut buffer,
                    MAX_PREFERRED_LENGTH,
                    &mut read,
                    &mut total,
                )
            };
            let groups = if status == NERR_Success && !buffer.is_null() {
                // SAFETY: on success `buffer` holds `read` level-0 entries.
                let entries = unsafe {
                    std::slice::from_raw_parts(
                        buffer.cast::<LOCALGROUP_USERS_INFO_0>(),
                        read as usize,
                    )
                };
                Ok(entries
                    .iter()
                    .map(|entry| {
                        // SAFETY: each name is a NUL-terminated wide string
                        // inside the API's buffer, which is still alive.
                        let len = (0..)
                            .take_while(|&i| unsafe { *entry.lgrui0_name.add(i) } != 0)
                            .count();
                        let name = unsafe { std::slice::from_raw_parts(entry.lgrui0_name, len) };
                        String::from_utf16_lossy(name)
                    })
                    .collect::<Vec<_>>())
            } else {
                // A `NERR_*` code (2221 is "user not found") or a Win32 error.
                Err(format!(
                    "NetUserGetLocalGroups({account}) returned {status}: {}",
                    std::io::Error::from_raw_os_error(status as i32)
                ))
            };
            if !buffer.is_null() {
                // SAFETY: `buffer` was allocated by `NetUserGetLocalGroups`.
                unsafe { NetApiBufferFree(buffer.cast()) };
            }
            Ok(groups?.iter().any(|group| group.eq_ignore_ascii_case(&administrators)))
        }
    }
}

#[cfg(not(any(unix, windows)))]
mod platform {
    use crate::server::in_vm_local_services::SessionAccountForReport;
    use ah_domain_types::executor_features::session_root::SessionRootReport;

    pub(super) fn probe(target: &SessionAccountForReport) -> SessionRootReport {
        SessionRootReport::unknown(
            Some(target.account().to_string()),
            "no root-access probe exists for this platform",
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use ah_process_output::ReliableOutput;

    /// The listing the executor images produce for the `agent` account
    /// (`agent ALL=(ALL) NOPASSWD: ALL`) is a path to root.
    #[test]
    #[serial_test::parallel(env)]
    fn a_passwordless_sudo_rule_for_every_command_is_root() {
        let listing = "Matching Defaults entries for agent on vm:\n    env_reset, \
                       secure_path=/run/wrappers/bin\n\nUser agent may run the following \
                       commands on vm:\n    (ALL) NOPASSWD: ALL\n";
        let verdict = classify_sudo_listing(true, listing, "");
        assert_eq!(verdict.access, SessionRootAccess::Yes, "{verdict:?}");
        assert_eq!(verdict.via, Some("sudo"));

        let groups = "User agent may run the following commands on vm:\n    (ALL : ALL) \
                      NOPASSWD:SETENV: ALL\n";
        assert_eq!(
            classify_sudo_listing(true, groups, "").access,
            SessionRootAccess::Yes
        );
    }

    /// `Defaults !authenticate` makes a plain `ALL` rule passwordless.
    #[test]
    #[serial_test::parallel(env)]
    fn a_defaults_entry_without_authentication_makes_every_rule_passwordless() {
        let listing = "Matching Defaults entries for dev on h:\n    env_reset, !authenticate\n\n\
                       User dev may run the following commands on h:\n    (ALL) ALL\n";
        assert_eq!(
            classify_sudo_listing(true, listing, "").access,
            SessionRootAccess::Yes
        );
    }

    /// A rule that asks for a password, a rule to another account, and a
    /// refusal are not a path to root.
    #[test]
    #[serial_test::parallel(env)]
    fn password_rules_other_targets_and_refusals_are_not_root() {
        let password = "User dev may run the following commands on h:\n    (ALL : ALL) ALL\n";
        assert_eq!(
            classify_sudo_listing(true, password, "").access,
            SessionRootAccess::No
        );
        let other = "User dev may run the following commands on h:\n    (builder) NOPASSWD: ALL\n";
        assert_eq!(
            classify_sudo_listing(true, other, "").access,
            SessionRootAccess::No
        );
        assert_eq!(
            classify_sudo_listing(false, "", "sudo: a password is required\n").access,
            SessionRootAccess::No,
            "`-n` fails only when no rule is passwordless"
        );
        assert_eq!(
            classify_sudo_listing(true, "User dev is not allowed to run sudo on h.\n", "").access,
            SessionRootAccess::No
        );
    }

    /// A run-as list that negates root (`(ALL, !root)`) does not run as root,
    /// so even a passwordless rule for every command is no path to it.
    #[test]
    #[serial_test::parallel(env)]
    fn a_run_as_list_that_excludes_root_is_not_root() {
        let header = "User dev may run the following commands on h:\n";
        let excluded = format!("{header}    (ALL, !root) NOPASSWD: ALL\n");
        assert_eq!(
            classify_sudo_listing(true, &excluded, "").access,
            SessionRootAccess::No
        );
        let by_uid = format!("{header}    (ALL, ! #0) NOPASSWD: ALL\n");
        assert_eq!(
            classify_sudo_listing(true, &by_uid, "").access,
            SessionRootAccess::No
        );
        let other_excluded = format!("{header}    (ALL, !builder) NOPASSWD: ALL\n");
        assert_eq!(
            classify_sudo_listing(true, &other_excluded, "").access,
            SessionRootAccess::Yes,
            "excluding another account still runs as root"
        );
    }

    /// Passwordless rules for specific commands are not claimed either way,
    /// and a tag carries forward until another changes it.
    #[test]
    #[serial_test::parallel(env)]
    fn passwordless_rules_for_specific_commands_are_unknown() {
        let narrow = "User dev may run the following commands on h:\n    (root) NOPASSWD: \
                      /usr/bin/systemctl restart foo\n";
        assert_eq!(
            classify_sudo_listing(true, narrow, "").access,
            SessionRootAccess::Unknown
        );
        let reset = "User dev may run the following commands on h:\n    (root) NOPASSWD: \
                     /bin/ls, PASSWD: ALL\n";
        assert_eq!(
            classify_sudo_listing(true, reset, "").access,
            SessionRootAccess::Unknown,
            "`PASSWD:` takes the password back for `ALL`"
        );
    }

    /// A listing sudo refused to give (a non-root daemon asking about another
    /// account) answers nothing.
    #[test]
    #[serial_test::parallel(env)]
    fn a_refused_listing_is_unknown() {
        let verdict = classify_sudo_listing(
            false,
            "",
            "sudo: you are not permitted to use the -U option\n",
        );
        assert_eq!(verdict.access, SessionRootAccess::Unknown, "{verdict:?}");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn doas_answers_are_classified() {
        assert_eq!(
            classify_doas_check(true, "permit nopass\n", "").access,
            SessionRootAccess::Yes
        );
        assert_eq!(
            classify_doas_check(true, "permit\n", "").access,
            SessionRootAccess::No
        );
        assert_eq!(
            classify_doas_check(false, "deny\n", "").access,
            SessionRootAccess::No
        );
        assert_eq!(
            classify_doas_check(false, "", "doas: /etc/doas.conf: Permission denied\n").access,
            SessionRootAccess::Unknown
        );
    }

    /// `ah health` names the verdict, how, the account and the reason.
    #[test]
    #[serial_test::parallel(env)]
    fn the_health_section_names_the_verdict_and_its_reason() {
        let text = format_human(&SessionRootReport {
            access: SessionRootAccess::Yes,
            account: Some("agent".to_string()),
            via: Some("sudo".to_string()),
            detail: Some("sudo: (ALL) NOPASSWD: ALL".to_string()),
        });
        assert!(
            text.contains("Session account root access: yes (sudo), account 'agent'"),
            "{text}"
        );
        assert!(text.contains("sudo: (ALL) NOPASSWD: ALL"), "{text}");
        assert!(text.contains("Informational"), "{text}");
        let text = format_human(&SessionRootReport::default());
        assert!(
            text.contains("Session account root access: unknown"),
            "{text}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn verdicts_combine_to_the_strongest_answer() {
        let yes = Verdict::new(SessionRootAccess::Yes, Some("doas"), "doas: permit nopass");
        let no = Verdict::new(
            SessionRootAccess::No,
            None,
            "sudo: no passwordless rule to root",
        );
        let unknown = Verdict::new(SessionRootAccess::Unknown, None, "sudo: listing failed");
        let report = combine(Some("agent".into()), &[no.clone(), yes]);
        assert_eq!(report.access, SessionRootAccess::Yes);
        assert_eq!(report.via.as_deref(), Some("doas"));
        assert_eq!(
            combine(None, &[no.clone(), unknown]).access,
            SessionRootAccess::Unknown
        );
        assert_eq!(combine(None, &[no]).access, SessionRootAccess::No);
        assert_eq!(combine(None, &[]).access, SessionRootAccess::No);
    }

    /// The probe answers for this host (it never panics or hangs), and a
    /// `yes` it gives through `sudo` is sound: this process, when it is the
    /// session account, can then really run a command as root without a
    /// password. A listing that grants every command passwordless to root is
    /// never reported as anything but `yes`.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn the_unix_probe_answers_for_this_host() {
        let report = probe_session_root();
        let own = nix::unistd::User::from_uid(nix::unistd::geteuid())
            .ok()
            .flatten()
            .map(|user| user.name);
        if report.account.is_none() || report.account != own {
            // The session account is not this process's own (a root or
            // service test runner): only the shape is checked.
            assert!(report.detail.is_some(), "{report:?}");
            return;
        }
        let sudo = ["/run/wrappers/bin/sudo", "/usr/bin/sudo", "/bin/sudo"]
            .into_iter()
            .find(|path| std::path::Path::new(path).exists());
        let Some(sudo) = sudo else {
            assert_ne!(report.via.as_deref(), Some("sudo"), "{report:?}");
            return;
        };
        let runs_as_root = std::process::Command::new(sudo)
            .args(["-n", "true"])
            .stdin(std::process::Stdio::null())
            .reliable_output()
            .is_ok_and(|output| output.status.success());
        if report.via.as_deref() == Some("sudo") {
            assert!(
                runs_as_root,
                "a `yes` through sudo must mean `sudo -n` really works: {report:?}"
            );
        }
        let listing = std::process::Command::new(sudo)
            .args(["-n", "-l"])
            .env("LC_ALL", "C")
            .stdin(std::process::Stdio::null())
            .reliable_output()
            .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
            .unwrap_or_default();
        if listing.lines().any(|line| {
            let line = line.trim();
            (line.starts_with("(ALL") || line.starts_with("(root"))
                && line.contains("NOPASSWD")
                && line.trim_end().ends_with("ALL")
        }) {
            assert_eq!(
                report.access,
                SessionRootAccess::Yes,
                "{report:?}\n{listing}"
            );
        }
    }

    /// On Windows the verdict is the session account's membership of the
    /// local Administrators group (`S-1-5-32-544`), which `whoami /groups`
    /// also lists (as a deny-only group under User Account Control).
    #[cfg(windows)]
    #[test]
    #[serial_test::parallel(env)]
    fn the_windows_probe_matches_the_administrators_membership() {
        use ah_process_output::ReliableOutput;
        let report = probe_session_root();
        let Some(account) = report.account.clone() else {
            // A service test runner: the account is decided per request.
            assert_eq!(report.access, SessionRootAccess::Unknown, "{report:?}");
            return;
        };
        // System32's `whoami`, not a POSIX one a Git or MSYS PATH may put first.
        let whoami = std::env::var("SystemRoot")
            .map(|root| std::path::Path::new(&root).join("System32").join("whoami.exe"))
            .unwrap_or_else(|_| std::path::PathBuf::from("whoami.exe"));
        let groups = std::process::Command::new(whoami)
            .args(["/groups", "/fo", "csv", "/nh"])
            .reliable_output()
            .expect("run whoami /groups");
        let groups = String::from_utf8_lossy(&groups.stdout);
        let member = groups.contains("S-1-5-32-544");
        let expected = if member {
            SessionRootAccess::Yes
        } else {
            SessionRootAccess::No
        };
        assert_eq!(
            report.access, expected,
            "{account}: Administrators membership per whoami={member}; {report:?}"
        );
    }
}
