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
    /// An organization's or a team's database layer: set by its administrators.
    OrganizationDatabase,
    /// A workspace file (at any revision), a repository's file, the repo-user
    /// file, or a workspace's or a repository's database layer.
    WorkspaceOrRepository,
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
    /// For a [`KeyScope::HostNarrowable`] key: its narrowing direction.
    pub narrowing: Option<Narrowing>,
    /// Whether the key may hold values scoped to an organization and a team
    /// (`specs/Configuration.md` § "Organization-scoped values"). Declared
    /// here; such values are loaded by CKS-M3.
    pub org_scoped: bool,
    /// Whether the key admits only the host's own layers (built-in defaults,
    /// system, managed and user files) although its scope admits more: never
    /// process input, a workspace file, a database or a repository. For a key
    /// whose value a repository must not choose (`l10n.dir`,
    /// `specs/Localization.md` § "Catalog providers selected at build time").
    pub host_files_only: bool,
    /// Whether the key admits no [`LayerClass::WorkspaceOrRepository`] layer,
    /// although its scope does: what an agent may run as another user
    /// (`specs/Configuration.md` § "`[sudo]` Section").
    pub not_from_workspace_or_repository: bool,
}

impl KeyScopeEntry {
    const fn of(prefix: &'static str, scope: KeyScope) -> Self {
        Self {
            prefix,
            scope,
            process_input: ProcessInput::NotAdmitted,
            narrowing: None,
            org_scoped: false,
            host_files_only: false,
            not_from_workspace_or_repository: false,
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

    const fn narrowable(self, narrowing: Narrowing) -> Self {
        Self {
            scope: KeyScope::HostNarrowable,
            narrowing: Some(narrowing),
            ..self
        }
    }

    const fn host_files_only(self) -> Self {
        Self {
            host_files_only: true,
            ..self
        }
    }

    const fn not_from_workspace_or_repository(self) -> Self {
        Self {
            not_from_workspace_or_repository: true,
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
        if self.host_files_only {
            return matches!(class, LayerClass::Host);
        }
        if self.not_from_workspace_or_repository
            && matches!(class, LayerClass::WorkspaceOrRepository)
        {
            return false;
        }
        if !self.scope.is_daemon_wide() {
            return true;
        }
        match class {
            LayerClass::Host => true,
            LayerClass::ProcessInput => {
                matches!(self.process_input, ProcessInput::Admitted(_))
            }
            LayerClass::OrganizationDatabase | LayerClass::WorkspaceOrRepository => false,
        }
    }

    /// The scope with the layers it admits, as `ah config --explain` prints it
    /// after `key scope:`.
    pub fn describe(&self) -> String {
        match self.scope {
            KeyScope::Host | KeyScope::HostNarrowable => {
                let mut text = format!(
                    "{} (read by the daemon from the system, managed and user files",
                    self.scope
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
            KeyScope::Task if self.not_from_workspace_or_repository => {
                "task (resolved for each task; not from a workspace or repository layer)"
                    .to_string()
            }
            KeyScope::Task => {
                "task (resolved for each task in its workspace and repository)".to_string()
            }
            KeyScope::Invocation if self.host_files_only => {
                "invocation (read by the foreground ah process from the system, managed and \
                 user files only)"
                    .to_string()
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
/// reads it for its own behaviour from the host's own layers.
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
    // The Active Proxy question rewrite (specs/Active-Proxy.md): read only from
    // the host's own files, never from a repository, workspace or database layer.
    KeyScopeEntry::host("active-proxy"),
    KeyScopeEntry::host("daemon"),
    KeyScopeEntry::host("daemon.idle-timeout-secs")
        .admitting("`ah server start --idle-timeout` flag"),
    // Inbound agent policies set the posture of the sessions inbound
    // messages start, which no repository chooses for itself
    // (`specs/Inbound-Agent-Policies.md` § "Which layers define policies").
    KeyScopeEntry::host("inbound_policy").org_scoped(),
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
    // The directories a sandbox job's working directory may be in
    // (`specs/REST-Service/Direct-Sandbox-Launch.md` § `workingDirectory`):
    // a choice of the host's owner, so only the host's own layers set it.
    KeyScopeEntry::host("sandbox-jobs"),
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
    KeyScopeEntry::task("credentials"),
    KeyScopeEntry::task("data-sources"),
    KeyScopeEntry::task("default-agents"),
    KeyScopeEntry::task("enforced"),
    KeyScopeEntry::task("execution-profiles"),
    KeyScopeEntry::task("execution-profiles.*.sudo").not_from_workspace_or_repository(),
    KeyScopeEntry::task("execution-profiles.*.sandbox.sudo").not_from_workspace_or_repository(),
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
    KeyScopeEntry::task("sandbox.sudo").not_from_workspace_or_repository(),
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
    KeyScopeEntry::task("sudo").not_from_workspace_or_repository(),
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
    // specs/Localization.md: the interface language, and the `files` provider's
    // directory, which a repository may not choose.
    KeyScopeEntry::invocation("l10n").host_files_only(),
    KeyScopeEntry::invocation("locale"),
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
    declared_entry_at(&dotted.split('.').collect::<Vec<_>>())
}

fn declared_entry_at(segments: &[&str]) -> Option<&'static KeyScopeEntry> {
    KEY_SCOPES
        .iter()
        .filter(|entry| prefix_matches(entry.prefix, segments))
        .max_by_key(|entry| entry.prefix.split('.').count())
}

/// The entry that decides the key at `segments`, the names of the tables in a
/// document and of the key. A name may hold a dot
/// (`[execution-profiles."a.b"]`), which a dotted key cannot tell from two
/// names; whoever has the document asks here.
pub fn entry_at(segments: &[&str]) -> &'static KeyScopeEntry {
    declared_entry_at(segments).unwrap_or(&DEFAULT_SCOPE)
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

/// The entries inside the table at `dotted` (strictly beneath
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
            "the fragment sets or pins {}: {} is {} scope, read by the daemon only from the \
             system, managed and user files, so a database layer may not hold it; set it in the \
             user file (`ah config set --scope user`)",
            self.key, self.entry.prefix, self.entry.scope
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
/// nothing when it answers. It asks for a key that **no** database layer may
/// hold: `[sudo]`, which an organization's or a team's may, is refused from a
/// workspace's or a repository's when it is loaded. A pin on a table that merely contains such a key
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
        (!entry.admits(LayerClass::OrganizationDatabase))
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
            assert!(!admits(key, OrganizationDatabase), "{key}");
            assert!(!admits(key, WorkspaceOrRepository), "{key}");
        }
        assert!(admits("daemon.idle-timeout-secs", ProcessInput));
        assert!(!admits("daemon.autostart", ProcessInput));
        assert!(admits("user-config-location", ProcessInput));
        for class in [
            Host,
            ProcessInput,
            OrganizationDatabase,
            WorkspaceOrRepository,
        ] {
            assert!(admits("sandbox.mode", class));
            assert!(admits("editor", class));
            assert!(admits("locale", class));
        }
        // specs/Localization.md: only the host's own files choose `l10n.dir`.
        assert_eq!(scope_of("l10n.dir"), KeyScope::Invocation);
        assert!(admits("l10n.dir", Host));
        assert!(!admits("l10n.dir", ProcessInput));
        assert!(!admits("l10n.dir", OrganizationDatabase));
        assert!(!admits("l10n.dir", WorkspaceOrRepository));
    }

    /// `[sudo]` and `[sandbox.sudo]` come from every layer but a workspace's or
    /// a repository's; the rest of `[sandbox]` from every layer.
    #[test]
    fn sudo_is_admitted_from_no_workspace_or_repository_layer() {
        use LayerClass::*;
        for key in [
            "sudo",
            "sudo.allowed-commands",
            "sandbox.sudo",
            "sandbox.sudo.run-as",
            "execution-profiles.p.sudo",
            "execution-profiles.p.sandbox.sudo.run-as",
        ] {
            assert_eq!(scope_of(key), KeyScope::Task, "{key}");
            for class in [Host, ProcessInput, OrganizationDatabase] {
                assert!(admits(key, class), "{key}, {class:?}");
            }
            assert!(!admits(key, WorkspaceOrRepository), "{key}");
            let text = entry_for(key).describe();
            assert!(
                text.contains("not from a workspace or repository"),
                "{text}"
            );
        }
        assert!(admits("sudoers", WorkspaceOrRepository));
        assert!(admits(
            "execution-profiles.p.sandbox.mode",
            WorkspaceOrRepository
        ));
        assert!(!entry_at(&["execution-profiles", "a.b", "sudo"]).admits(WorkspaceOrRepository));
        let within = |class| -> Vec<&str> {
            refused_entries_within("sandbox", class).map(|entry| entry.prefix).collect()
        };
        assert_eq!(within(WorkspaceOrRepository), ["sandbox.sudo"]);
        assert_eq!(
            refused_entries_within("execution-profiles.p", WorkspaceOrRepository)
                .map(|entry| entry.prefix)
                .collect::<Vec<_>>(),
            [
                "execution-profiles.*.sudo",
                "execution-profiles.*.sandbox.sudo"
            ]
        );
        assert!(within(OrganizationDatabase).is_empty());
        assert_eq!(
            refused_fragment_key(
                &serde_json::json!({ "sudo": { "allow-dynamic": false } }),
                &["sandbox.sudo".to_string()],
            ),
            None,
            "an organization's database layer may set and pin them"
        );
    }

    #[test]
    fn a_table_lists_the_entries_inside_it_a_layer_may_not_set() {
        let within: Vec<&str> =
            refused_entries_within("servers", LayerClass::WorkspaceOrRepository)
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
                LayerClass::WorkspaceOrRepository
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
