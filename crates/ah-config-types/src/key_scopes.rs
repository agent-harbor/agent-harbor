// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **scope** of every configuration key: which layers it may come from and
//! which process reads it (`specs/Configuration.md` § "Key scopes: daemon-wide
//! and task-scoped keys", CKS-AREQ2 and CKS-AREQ5).
//!
//! One table, [`KEY_SCOPES`], declares each key or section once. Every consumer
//! reads it and nothing else: the loader (`config-core`, which removes a
//! daemon-wide key from a layer its scope does not admit before pins and the
//! policy floor), the daemon's host resolution, `ah config get`, `ah config set`
//! (which refuses to write a daemon-wide key where it would be refused) and the
//! `--explain` and `--explain-security` reports. So the reader, the writer and
//! the report cannot disagree about where a key may come from.
//!
//! # Lookup
//!
//! An entry is a dotted key or a section prefix; `*` stands for one segment of
//! a table keyed by name (`servers.*.enroll`). The **longest** matching entry
//! (most segments) decides, so a section entry covers every key in it and a key
//! inside a section may override its section's entry
//! ([`declared_entry`]). A key no entry matches is `task`
//! ([`DEFAULT_SCOPE`]); the completeness tests in `config-core` make that
//! fallback unreachable for every key the schema describes and every
//! security-critical key.
//!
//! # Dependency direction
//!
//! `config-core` depends on this crate, so `config_core::Scope` cannot appear
//! here. A layer is named to this module by its [`LayerClass`], and
//! `config_core::Scope::layer_class` maps every scope to one with a
//! wildcard-free `match`, as `Scope::trust_tier` does for trust.

/// The scope of a configuration key (`specs/Configuration.md` § "The scopes").
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum KeyScope {
    /// Read by a long-lived process shared by every workspace on the host, for
    /// its own behaviour. Admitted only from the built-in defaults and the
    /// system, managed and user files, plus the reading process's own input
    /// where the declaration admits it ([`ProcessInput`]).
    Host,
    /// A daemon-wide value a workspace or repository may narrow for its own
    /// tasks, in the direction [`Narrowing`] states. Until per-task narrowing
    /// is resolved (CKS-M2), the loader admits and reports it exactly as
    /// [`KeyScope::Host`].
    HostNarrowable,
    /// Resolved for each task at its workspace and repository: every layer.
    Task,
    /// Read by the foreground `ah` process for its own presentation: every
    /// layer, at the invocation's working directory. The daemon never reads one.
    Invocation,
}

impl KeyScope {
    /// Every scope.
    pub const ALL: &'static [Self] = &[
        Self::Host,
        Self::HostNarrowable,
        Self::Task,
        Self::Invocation,
    ];

    /// The spelling the specification and the reports use.
    pub const fn id(self) -> &'static str {
        match self {
            Self::Host => "host",
            Self::HostNarrowable => "host-narrowable",
            Self::Task => "task",
            Self::Invocation => "invocation",
        }
    }

    /// Whether the daemon holds the key's value for the host: the scopes whose
    /// value the workspace, database and repository layers may not set.
    pub const fn is_daemon_wide(self) -> bool {
        match self {
            Self::Host | Self::HostNarrowable => true,
            Self::Task | Self::Invocation => false,
        }
    }
}

impl std::fmt::Display for KeyScope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.id())
    }
}

/// Whether a daemon-wide key admits the environment, `--config` and command
/// line of the process that reads it (`specs/Configuration.md` § "The scopes",
/// "The daemon's own environment and command line").
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProcessInput {
    /// The environment, `--config` and flags of the reading process are not
    /// read for this key. The default for a daemon-wide key: a daemon a CLI
    /// started inherits that shell's environment.
    NotAdmitted,
    /// The key is a per-process override; the text names the variable or flag.
    Admitted(&'static str),
}

/// The direction in which a workspace or repository may move a
/// [`KeyScope::HostNarrowable`] key's value for its own tasks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Narrowing {
    /// A boolean that may only be turned off (`false` wins).
    TurnOff,
    /// A list of exclusions that may only grow (union).
    AddExclusions,
}

impl Narrowing {
    /// The direction, as the specification states it.
    pub const fn describe(self) -> &'static str {
        match self {
            Self::TurnOff => "may only be turned off (false wins)",
            Self::AddExclusions => "may only add entries (union)",
        }
    }
}

/// The kind of layer a value came from, for scope admission.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum LayerClass {
    /// Agent Harbor's built-in defaults and the system, managed and user
    /// files: the host's own layers.
    Host,
    /// The reading process's environment, `--config` file and flags.
    ProcessInput,
    /// A workspace file (at any revision), a database layer, a repository's
    /// file or the repo-user file.
    WorkspaceOrDatabase,
}

/// One declaration of [`KEY_SCOPES`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct KeyScopeEntry {
    /// The dotted key or section prefix; `*` matches one segment.
    pub prefix: &'static str,
    /// Its scope.
    pub scope: KeyScope,
    /// For a daemon-wide key: whether process input is admitted.
    pub process_input: ProcessInput,
    /// For a daemon-wide key: the process that reads it, as
    /// [`KeyScopeEntry::describe`] names it. The daemon, unless the entry
    /// declares another reader.
    pub reader: &'static str,
    /// For a [`KeyScope::HostNarrowable`] key: its narrowing direction.
    pub narrowing: Option<Narrowing>,
    /// Whether the key may hold values scoped to an organization and a team
    /// (`specs/Configuration.md` § "Organization-scoped values"). Declared
    /// here; such values are loaded by CKS-M3.
    pub org_scoped: bool,
}

impl KeyScopeEntry {
    const fn of(prefix: &'static str, scope: KeyScope) -> Self {
        Self {
            prefix,
            scope,
            process_input: ProcessInput::NotAdmitted,
            reader: "the daemon",
            narrowing: None,
            org_scoped: false,
        }
    }

    const fn host(prefix: &'static str) -> Self {
        Self::of(prefix, KeyScope::Host)
    }

    const fn task(prefix: &'static str) -> Self {
        Self::of(prefix, KeyScope::Task)
    }

    const fn invocation(prefix: &'static str) -> Self {
        Self::of(prefix, KeyScope::Invocation)
    }

    const fn admitting(self, input: &'static str) -> Self {
        Self {
            process_input: ProcessInput::Admitted(input),
            ..self
        }
    }

    const fn read_by(self, reader: &'static str) -> Self {
        Self { reader, ..self }
    }

    const fn narrowable(self, narrowing: Narrowing) -> Self {
        Self {
            scope: KeyScope::HostNarrowable,
            narrowing: Some(narrowing),
            ..self
        }
    }

    const fn org_scoped(self) -> Self {
        Self {
            org_scoped: true,
            ..self
        }
    }

    /// Whether a value of this key is taken from a layer of `class`.
    pub const fn admits(&self, class: LayerClass) -> bool {
        if !self.scope.is_daemon_wide() {
            return true;
        }
        match class {
            LayerClass::Host => true,
            LayerClass::ProcessInput => {
                matches!(self.process_input, ProcessInput::Admitted(_))
            }
            LayerClass::WorkspaceOrDatabase => false,
        }
    }

    /// The scope with the layers it admits, as `ah config --explain` prints it
    /// after `key scope:`.
    pub fn describe(&self) -> String {
        match self.scope {
            KeyScope::Host | KeyScope::HostNarrowable => {
                let mut text = format!(
                    "{} (read by {} from the system, managed and user files",
                    self.scope, self.reader
                );
                if let ProcessInput::Admitted(input) = self.process_input {
                    text.push_str(&format!(", and from its own {input}"));
                }
                text.push(')');
                if let Some(narrowing) = self.narrowing {
                    text.push_str(&format!(
                        "; a workspace or repository {} for its own tasks once per-task \
                         narrowing is resolved, and is refused until then",
                        narrowing.describe()
                    ));
                }
                if self.org_scoped {
                    text.push_str("; org-scoped");
                }
                text
            }
            KeyScope::Task => {
                "task (resolved for each task in its workspace and repository)".to_string()
            }
            KeyScope::Invocation => {
                "invocation (read by the foreground ah process in its working directory)"
                    .to_string()
            }
        }
    }
}

/// The scope of a key no entry declares: `task`, which admits every layer, as
/// the loader did before scopes existed (`specs/Configuration.md` § "Default
/// scope and migration"). Unreachable for every schema key and every
/// security-critical key (the completeness tests in `config-core`).
pub const DEFAULT_SCOPE: KeyScopeEntry = KeyScopeEntry::task("");

/// The scope declarations, one per key or section
/// (`specs/configuration-keys-inventory.md` § "Key scopes" publishes the same
/// classification).
///
/// Grouped by scope. A `host` entry's reason is its section's statement that
/// the daemon, or another process shared by every workspace on the host,
/// reads it for its own behaviour from the host's own layers; `[sudo]`, the
/// one entry declared `host` for its admission rule alone, names its reader.
pub const KEY_SCOPES: &[KeyScopeEntry] = &[
    // ---- host: daemon-wide -------------------------------------------------
    // The repository state fetcher of the daemon (RSF-M1 amendment 27). The
    // exclusions narrow per task (a workspace may add remotes to leave alone),
    // and both they and `enabled` are about the repositories of one
    // organization's tasks.
    KeyScopeEntry::host("repository-fetcher"),
    KeyScopeEntry::host("repository-fetcher.enabled").org_scoped(),
    KeyScopeEntry::host("repository-fetcher.exclude")
        .narrowable(Narrowing::AddExclusions)
        .org_scoped(),
    // The periodic merge detector (badge M6) and the VCS activity metrics
    // consumer (VAM-M1): one per daemon, over every workspace on the machine.
    KeyScopeEntry::host("badges"),
    KeyScopeEntry::host("vcs-activity-metrics"),
    // Where the user file is read from: honoured only at system scope, and
    // from `AH_USER_CONFIG_LOCATION`.
    KeyScopeEntry::host("user-config-location").admitting("AH_USER_CONFIG_LOCATION"),
    // The per-user daemon's own settings.
    KeyScopeEntry::host("daemon"),
    KeyScopeEntry::host("daemon.idle-timeout-secs")
        .admitting("`ah server start --idle-timeout` flag"),
    // The daemon's fleet balance model (Fleet-Balance/Balance-Model.md): one
    // balance per organization over every repository on the host, read from
    // the host layers including the daemon's environment.
    KeyScopeEntry::host("fleet-balance").admitting("AH_FLEET_BALANCE_* environment"),
    // Fleet enrollment declarations (Self-Hosted-Fleet.md §3.2.1, §3.2.2):
    // they name a key file and a server to send the key to.
    KeyScopeEntry::host("servers.*.enroll"),
    KeyScopeEntry::host("servers.*.join_vault"),
    KeyScopeEntry::host("servers.*.vault_fingerprint"),
    KeyScopeEntry::host("servers.*.device_name"),
    // The enrolled executor's host settings, and its connection pool's
    // handshake bound.
    KeyScopeEntry::host("enrollment"),
    KeyScopeEntry::host("network.quic-handshake-timeout"),
    // The cloud adapters the daemon builds (Cloud-VM-Adapters.md).
    KeyScopeEntry::host("cloud.public-address"),
    KeyScopeEntry::host("cloud.aws"),
    // The account limits refresh scheduler of a device daemon. The setup-token
    // probe may be turned off, and accounts excluded from it, by a workspace
    // or repository for its own accounts; the probe's switch and exclusions
    // concern one organization's accounts.
    KeyScopeEntry::host("credentials.account-limits"),
    KeyScopeEntry::host("credentials.account-limits.probe.enabled")
        .narrowable(Narrowing::TurnOff)
        .org_scoped(),
    KeyScopeEntry::host("credentials.account-limits.probe.exclude-accounts")
        .narrowable(Narrowing::AddExclusions)
        .org_scoped(),
    // The next-item selector of the inbox the daemon serves. The level a new
    // session starts at is the launch's own (task, below).
    KeyScopeEntry::host("inbox"),
    // Agent Session Supervision's runner settings (`[supervision]` declares
    // its scopes per key).
    KeyScopeEntry::host("supervision"),
    // The sudo broker (`specs/Sandboxing/Sudo-Broker.md` § "Configuration").
    // The one `host` entry declared for its admission rule rather than for a
    // daemon-wide reader: `ah agent start` reads the section for each launch,
    // the daemon's launches included, and hands it to the launch as
    // `AH_SUDO_CONFIG_JSON` (`ah-cli` `main.rs`). A non-empty
    // `allowed-commands` or `allow-dynamic = true` arms the broker, which runs
    // the commands an agent passes to `sudo` with elevated privileges (root by
    // default), without a prompt where sudoers grant NOPASSWD. Admitted from
    // every layer (`task`), a cloned repository's `.agents/config.toml` could
    // arm it for every agent started in it. So the section comes only from the
    // host's own files and the reader's `--config` file: never from a
    // repository's files, the workspace file at any revision or a database
    // layer (`specs/Configuration.md` § "Security-critical keys and the
    // monotonic policy floor"). The sudo flags and the `AH_SUDO_<KEY>`
    // variables do not pass through the loader: the launch applies them over
    // the section (`SudoSettings::resolve`), as the admitted input says.
    KeyScopeEntry::host("sudo")
        .read_by("`ah agent start`")
        .admitting("`--config` file, command line and `AH_SUDO_<KEY>` environment"),
    // ---- task: resolved for each task --------------------------------------
    KeyScopeEntry::task("inbox.default-priority"),
    KeyScopeEntry::task("supervision.launch"),
    KeyScopeEntry::task("agent-config"),
    KeyScopeEntry::task("agent-session-user"),
    KeyScopeEntry::task("anti-halting"),
    KeyScopeEntry::task("anti_halting"),
    KeyScopeEntry::task("areq-ledger"),
    KeyScopeEntry::task("branch"),
    KeyScopeEntry::task("breakage-reports"),
    KeyScopeEntry::task("browser-automation"),
    KeyScopeEntry::task("browser-profile"),
    KeyScopeEntry::task("capability_policy"),
    KeyScopeEntry::task("captcha-solver"),
    KeyScopeEntry::task("chatgpt-username"),
    KeyScopeEntry::task("cloud"),
    KeyScopeEntry::task("codex-workspace"),
    // The interpreter of a configured command string, one entry per spelling
    // (an entry matches whole segments). Resolved for each task; a
    // repository's value is kept out by the policy floor, where every
    // spelling is a trusted-scopes-only key, not by the scope.
    KeyScopeEntry::task("command-execution-shell"),
    KeyScopeEntry::task("command-execution-shell-android"),
    KeyScopeEntry::task("command-execution-shell-dragonfly"),
    KeyScopeEntry::task("command-execution-shell-freebsd"),
    KeyScopeEntry::task("command-execution-shell-haiku"),
    KeyScopeEntry::task("command-execution-shell-illumos"),
    KeyScopeEntry::task("command-execution-shell-ios"),
    KeyScopeEntry::task("command-execution-shell-linux"),
    KeyScopeEntry::task("command-execution-shell-macos"),
    KeyScopeEntry::task("command-execution-shell-netbsd"),
    KeyScopeEntry::task("command-execution-shell-openbsd"),
    KeyScopeEntry::task("command-execution-shell-redox"),
    KeyScopeEntry::task("command-execution-shell-solaris"),
    KeyScopeEntry::task("command-execution-shell-tvos"),
    KeyScopeEntry::task("command-execution-shell-visionos"),
    KeyScopeEntry::task("command-execution-shell-watchos"),
    KeyScopeEntry::task("command-execution-shell-windows"),
    KeyScopeEntry::task("credentials"),
    KeyScopeEntry::task("data-sources"),
    KeyScopeEntry::task("default-agents"),
    KeyScopeEntry::task("enforced"),
    KeyScopeEntry::task("execution-profiles"),
    KeyScopeEntry::task("experimental"),
    KeyScopeEntry::task("experimental-features"),
    KeyScopeEntry::task("extensions"),
    KeyScopeEntry::task("fleet"),
    KeyScopeEntry::task("fleet_manager"),
    KeyScopeEntry::task("history"),
    KeyScopeEntry::task("history-accounts"),
    KeyScopeEntry::task("import"),
    KeyScopeEntry::task("inbound-email"),
    KeyScopeEntry::task("intents"),
    KeyScopeEntry::task("llm-provider"),
    KeyScopeEntry::task("llm-providers"),
    KeyScopeEntry::task("llm-proxy"),
    KeyScopeEntry::task("log-level"),
    KeyScopeEntry::task("manager"),
    KeyScopeEntry::task("manager_agent"),
    KeyScopeEntry::task("milestones"),
    KeyScopeEntry::task("monitoring"),
    KeyScopeEntry::task("network"),
    KeyScopeEntry::task("notifications"),
    KeyScopeEntry::task("org"),
    KeyScopeEntry::task("plugin-host"),
    KeyScopeEntry::task("project-materializers"),
    KeyScopeEntry::task("remote-server"),
    KeyScopeEntry::task("rendezvous"),
    KeyScopeEntry::task("repo"),
    KeyScopeEntry::task("research"),
    KeyScopeEntry::task("sandbox"),
    KeyScopeEntry::task("sandbox-profile"),
    KeyScopeEntry::task("sandbox-profiles"),
    KeyScopeEntry::task("screen-activity"),
    KeyScopeEntry::task("secret-shielding"),
    KeyScopeEntry::task("semantic-index"),
    KeyScopeEntry::task("server"),
    KeyScopeEntry::task("servers"),
    KeyScopeEntry::task("service-base-url"),
    KeyScopeEntry::task("session"),
    KeyScopeEntry::task("sharing"),
    KeyScopeEntry::task("spend"),
    KeyScopeEntry::task("starting-points"),
    KeyScopeEntry::task("step-up"),
    KeyScopeEntry::task("task"),
    KeyScopeEntry::task("telemetry"),
    KeyScopeEntry::task("upgrades"),
    // ---- invocation: the foreground process's presentation ------------------
    KeyScopeEntry::invocation("default-split-mode"),
    KeyScopeEntry::invocation("editor"),
    KeyScopeEntry::invocation("editor-open-command"),
    KeyScopeEntry::invocation("editor-placement"),
    KeyScopeEntry::invocation("fleet-followers"),
    KeyScopeEntry::invocation("fleetctl"),
    KeyScopeEntry::invocation("keymap"),
    KeyScopeEntry::invocation("multiplexer-navigation"),
    KeyScopeEntry::invocation("session-viewer"),
    KeyScopeEntry::invocation("terminal-multiplexer"),
    KeyScopeEntry::invocation("tui"),
    KeyScopeEntry::invocation("tui-font"),
    KeyScopeEntry::invocation("tui-font-style"),
    KeyScopeEntry::invocation("tui-user-shell"),
    KeyScopeEntry::invocation("ui"),
    KeyScopeEntry::invocation("ui-default"),
    KeyScopeEntry::invocation("workspace-tools"),
];

/// Whether `pattern` (an entry's prefix) matches the first segments of
/// `segments`; `*` matches any one segment.
fn prefix_matches(pattern: &str, segments: &[&str]) -> bool {
    let pattern: Vec<&str> = pattern.split('.').collect();
    pattern.len() <= segments.len()
        && pattern
            .iter()
            .zip(segments)
            .all(|(want, have)| *want == "*" || *have == "*" || want == have)
}

/// The entry that declares `dotted`: the longest entry whose prefix matches
/// it, or `None` when no entry does. A `*` segment in `dotted` (a templated
/// key, `data-sources.*.masking`) matches any one entry segment.
pub fn declared_entry(dotted: &str) -> Option<&'static KeyScopeEntry> {
    let segments: Vec<&str> = dotted.split('.').collect();
    KEY_SCOPES
        .iter()
        .filter(|entry| prefix_matches(entry.prefix, &segments))
        .max_by_key(|entry| entry.prefix.split('.').count())
}

/// The entry that decides `dotted`, falling back to [`DEFAULT_SCOPE`].
pub fn entry_for(dotted: &str) -> &'static KeyScopeEntry {
    declared_entry(dotted).unwrap_or(&DEFAULT_SCOPE)
}

/// The scope of `dotted`.
pub fn scope_of(dotted: &str) -> KeyScope {
    entry_for(dotted).scope
}

/// Whether a value of `dotted` is taken from a layer of `class`.
pub fn admits(dotted: &str, class: LayerClass) -> bool {
    entry_for(dotted).admits(class)
}

/// The daemon-wide entries inside the table at `dotted` (strictly beneath
/// it) that a layer of `class` may not set: what a pin on that table must not
/// mask, because the pinning layer has no say over them.
pub fn refused_entries_within(
    dotted: &str,
    class: LayerClass,
) -> impl Iterator<Item = &'static KeyScopeEntry> + '_ {
    let segments: Vec<&str> = dotted.split('.').collect();
    KEY_SCOPES.iter().filter(move |entry| {
        let pattern: Vec<&str> = entry.prefix.split('.').collect();
        pattern.len() > segments.len() && prefix_matches(dotted, &pattern) && !entry.admits(class)
    })
}

/// A database fragment write refused because the fragment sets or pins a
/// daemon-wide key ([`refused_fragment_key`]). Its `Display` names the key,
/// its scope and the remedy, never a value.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RefusedFragmentKey {
    /// The dotted key the fragment sets, or the pin it declares.
    pub key: String,
    /// The declaration that refuses it.
    pub entry: &'static KeyScopeEntry,
}

impl std::fmt::Display for RefusedFragmentKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the fragment sets or pins {}: {} is {} scope, read by {} only from the system, \
             managed and user files, so a database layer may not hold it; set it in the user \
             file (`ah config set --scope user`)",
            self.key, self.entry.prefix, self.entry.scope, self.entry.reader
        )
    }
}

impl std::error::Error for RefusedFragmentKey {}

/// The first key a database configuration fragment may not hold, or `None`
/// (`specs/Configuration.md` § "Enforcement at load", "Writes").
///
/// `document` is the fragment's configuration document and `enforced` its
/// pins (dotted keys). Every database layer is one a daemon-wide (`host` or
/// `host-narrowable`) key's scope does not admit, so the loader would remove
/// such a value, or refuse such a pin, at load: a writer that stores a
/// fragment a user or an administrator supplied calls this first and stores
/// nothing when it answers. A pin on a table that merely contains such a key
/// is not refused (the loader applies it to the rest of the table), and a
/// value is never part of the answer. Pure: no IO.
pub fn refused_fragment_key(
    document: &serde_json::Value,
    enforced: &[String],
) -> Option<RefusedFragmentKey> {
    fn leaves(value: &serde_json::Value, prefix: &str, out: &mut Vec<String>) {
        match value {
            serde_json::Value::Object(map) => {
                for (key, child) in map {
                    let path = if prefix.is_empty() {
                        key.clone()
                    } else {
                        format!("{prefix}.{key}")
                    };
                    leaves(child, &path, out);
                }
            }
            _ if !prefix.is_empty() => out.push(prefix.to_string()),
            _ => {}
        }
    }
    let mut keys = Vec::new();
    leaves(document, "", &mut keys);
    keys.extend(enforced.iter().cloned());
    keys.into_iter().find_map(|key| {
        let entry = entry_for(&key);
        (!entry.admits(LayerClass::WorkspaceOrDatabase))
            .then_some(RefusedFragmentKey { key, entry })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_longest_matching_entry_decides() {
        assert_eq!(scope_of("repository-fetcher.interval"), KeyScope::Host);
        assert_eq!(
            scope_of("repository-fetcher.exclude"),
            KeyScope::HostNarrowable
        );
        assert_eq!(scope_of("inbox.cache-boost"), KeyScope::Host);
        assert_eq!(scope_of("inbox.default-priority"), KeyScope::Task);
        assert_eq!(scope_of("supervision.launch"), KeyScope::Task);
        assert_eq!(scope_of("supervision.stale-after"), KeyScope::Host);
        assert_eq!(scope_of("credentials.storage"), KeyScope::Task);
        assert_eq!(
            scope_of("credentials.account-limits.probe.min-interval"),
            KeyScope::Host
        );
        assert_eq!(scope_of("llm-proxy.url"), KeyScope::Task);
        // Read by every launch through a proxy too, so `task`; `ah server
        // start` keeps its own operator-layer rule for its reading.
        assert_eq!(scope_of("llm-proxy.allow-plain-http"), KeyScope::Task);
        assert_eq!(scope_of("editor"), KeyScope::Invocation);
    }

    #[test]
    fn a_wildcard_matches_one_segment_of_a_named_table() {
        assert_eq!(scope_of("servers.prod.enroll"), KeyScope::Host);
        assert_eq!(scope_of("servers.prod.url"), KeyScope::Task);
        assert_eq!(scope_of("servers.*.join_vault"), KeyScope::Host);
        // A prefix shorter than the entry is the section, not the key.
        assert_eq!(scope_of("servers.prod"), KeyScope::Task);
    }

    #[test]
    fn an_undeclared_key_is_task() {
        assert!(declared_entry("no-such-section.key").is_none());
        assert_eq!(scope_of("no-such-section.key"), KeyScope::Task);
    }

    #[test]
    fn admission_follows_the_scope_and_the_process_input() {
        use LayerClass::*;
        for key in ["repository-fetcher.interval", "repository-fetcher.exclude"] {
            assert!(admits(key, Host), "{key}");
            assert!(!admits(key, ProcessInput), "{key}");
            assert!(!admits(key, WorkspaceOrDatabase), "{key}");
        }
        assert!(admits("daemon.idle-timeout-secs", ProcessInput));
        assert!(!admits("daemon.autostart", ProcessInput));
        assert!(admits("user-config-location", ProcessInput));
        for class in [Host, ProcessInput, WorkspaceOrDatabase] {
            assert!(admits("sandbox.mode", class));
            assert!(admits("editor", class));
        }
    }

    /// `[sudo]` arms the sudo broker, which runs an agent's `sudo` as root:
    /// the section is read only from the host's own files and the invoking
    /// user's own environment, `--config` and command line, never from a
    /// repository's files, the workspace file or a database layer, and a
    /// database fragment can neither set nor pin it
    /// (`specs/Configuration.md` § "Security-critical keys and the monotonic
    /// policy floor"; `specs/Sandboxing/Sudo-Broker.md` § "Configuration").
    #[test]
    fn the_sudo_section_is_read_only_from_host_layers_and_process_input() {
        use LayerClass::*;
        for key in [
            "sudo",
            "sudo.allowed-commands",
            "sudo.allow-dynamic",
            "sudo.run-as",
            "sudo.use-daemon",
            "sudo.keepalive-secs",
        ] {
            assert_eq!(scope_of(key), KeyScope::Host, "{key}");
            assert!(admits(key, Host), "{key}");
            assert!(admits(key, ProcessInput), "{key}");
            assert!(!admits(key, WorkspaceOrDatabase), "{key}");
        }
        // `ah config --explain` names the section's reader, and a daemon-wide
        // key's description is unchanged.
        assert_eq!(
            entry_for("sudo.allowed-commands").describe(),
            "host (read by `ah agent start` from the system, managed and user files, and from \
             its own `--config` file, command line and `AH_SUDO_<KEY>` environment)"
        );
        assert!(
            entry_for("repository-fetcher.interval")
                .describe()
                .starts_with("host (read by the daemon from the system, managed and user files)")
        );
        let set = refused_fragment_key(
            &serde_json::json!({ "sudo": { "allowed-commands": "*" } }),
            &[],
        )
        .expect("a fragment arming the broker is refused");
        assert_eq!(set.key, "sudo.allowed-commands");
        let pinned = refused_fragment_key(&serde_json::json!({}), &["sudo".to_string()])
            .expect("a fragment pinning the section is refused");
        assert_eq!(pinned.key, "sudo");
    }

    #[test]
    fn a_table_lists_the_entries_inside_it_a_layer_may_not_set() {
        let within: Vec<&str> = refused_entries_within("servers", LayerClass::WorkspaceOrDatabase)
            .map(|entry| entry.prefix)
            .collect();
        assert_eq!(
            within,
            [
                "servers.*.enroll",
                "servers.*.join_vault",
                "servers.*.vault_fingerprint",
                "servers.*.device_name"
            ]
        );
        assert!(refused_entries_within("servers", LayerClass::Host).next().is_none());
        assert!(
            refused_entries_within(
                "repository-fetcher.interval",
                LayerClass::WorkspaceOrDatabase
            )
            .next()
            .is_none()
        );
    }

    /// A fragment that sets a daemon-wide key, or pins one, is refused, naming
    /// the key and `--scope user` and never the value; a pin on a table that
    /// contains one, and a task key, are admitted.
    #[test]
    fn a_fragment_setting_or_pinning_a_daemon_wide_key_is_refused() {
        let set = refused_fragment_key(
            &serde_json::json!({ "repository-fetcher": { "interval": "1m" } }),
            &[],
        )
        .expect("a set host key is refused");
        assert_eq!(set.key, "repository-fetcher.interval");
        let message = set.to_string();
        assert!(message.contains("repository-fetcher.interval"), "{message}");
        assert!(message.contains("--scope user"), "{message}");
        assert!(
            !message.contains("1m"),
            "the value is never quoted: {message}"
        );

        let pinned = refused_fragment_key(
            &serde_json::json!({}),
            &["repository-fetcher.exclude".to_string()],
        )
        .expect("a pinned host key is refused");
        assert_eq!(pinned.key, "repository-fetcher.exclude");
        assert_eq!(pinned.entry.scope, KeyScope::HostNarrowable);

        assert_eq!(
            refused_fragment_key(
                &serde_json::json!({ "credentials": { "storage": "os-keychain" } }),
                &["credentials".to_string()],
            ),
            None,
            "a task key and a pin on a table containing a host key are admitted"
        );
        assert_eq!(
            refused_fragment_key(
                &serde_json::json!({ "servers": { "hub": { "url": "https://hub.example" } } }),
                &[],
            ),
            None
        );
        assert!(
            refused_fragment_key(
                &serde_json::json!({ "servers": { "hub": { "enroll": true } } }),
                &[],
            )
            .is_some_and(|refused| refused.key == "servers.hub.enroll")
        );
    }

    /// Every spelling of the `command-execution-shell` family is declared, as
    /// a key of its own (an entry matches whole segments, so the bare key's
    /// entry would not cover `command-execution-shell-linux`), and `task`
    /// scope: the interpreter is resolved for each task at its workspace and
    /// repository, and what keeps a repository's value out is the policy
    /// floor, not the scope (`config-core`'s completeness test requires a
    /// declaration of every security-critical key).
    #[test]
    fn the_command_execution_shell_family_is_declared_task_scope() {
        use crate::command_execution::{
            COMMAND_EXECUTION_SHELL_KEY, COMMAND_EXECUTION_SHELL_OS_PREFIX, KNOWN_OS_SUFFIXES,
        };
        let spellings = std::iter::once(COMMAND_EXECUTION_SHELL_KEY.to_string()).chain(
            KNOWN_OS_SUFFIXES
                .iter()
                .map(|os| format!("{COMMAND_EXECUTION_SHELL_OS_PREFIX}{os}")),
        );
        for dotted in spellings {
            let entry =
                declared_entry(&dotted).unwrap_or_else(|| panic!("{dotted} has no scope entry"));
            assert_eq!(entry.prefix, dotted);
            assert_eq!(entry.scope, KeyScope::Task, "{dotted}");
            assert!(admits(&dotted, LayerClass::WorkspaceOrDatabase), "{dotted}");
        }
    }

    /// Each prefix is declared once, so the longest match is unambiguous.
    #[test]
    fn every_prefix_is_declared_once() {
        let mut seen = std::collections::BTreeSet::new();
        for entry in KEY_SCOPES {
            assert!(seen.insert(entry.prefix), "{} twice", entry.prefix);
        }
    }

    /// The declaration's own invariants (`specs/Configuration.md` § "The
    /// scopes"): only a daemon-wide key declares process input or
    /// organization scoping, and a key is host-narrowable exactly when it
    /// declares a narrowing direction.
    #[test]
    fn the_declarations_are_consistent() {
        for entry in KEY_SCOPES {
            if !entry.scope.is_daemon_wide() {
                assert_eq!(
                    entry.process_input,
                    ProcessInput::NotAdmitted,
                    "{}",
                    entry.prefix
                );
                assert!(!entry.org_scoped, "{}", entry.prefix);
            }
            assert_eq!(
                entry.scope == KeyScope::HostNarrowable,
                entry.narrowing.is_some(),
                "{}",
                entry.prefix
            );
        }
    }
}
