// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What must stay with the server: the environment variables that authenticate
//! to it, unlock it or hold its credentials, and the removal of them from
//! everything it starts.
//!
//! The server's environment is whatever started it, and a process it starts
//! inherits all of it. Much of what it starts runs code the server does not
//! vouch for: an agent reads what it is given and runs commands a model chose,
//! a branch or Git hook is the repository's, a plugin is a third party's. So
//! every such launch goes through [`scrub_std`] or [`scrub_tokio`], before it
//! sets what that child is explicitly meant to have (an explicit setting made
//! afterwards wins, which is how a session gets its own scoped token).
//!
//! What is removed is decided when the command is built, from the names set
//! then, by [`is_server_secret`]:
//!
//! - **The rule.** Any `AH_*` name containing a word of [`SECRET_WORDS`], or
//!   ending in `DATABASE_URL`. A new `AH_*` secret needs no entry anywhere.
//! - **The list.** [`SERVER_SECRET_ENV_VARS`]: the other names a server binary
//!   reads as its own credential. Generic names no server reads as its own
//!   (`DATABASE_URL`, `PG*`, `GH_TOKEN`, the cloud providers') are the
//!   operator's and a project's, and pass through.
//! - **The exceptions.** [`CHILD_NEEDS_ENV_VARS`], each with its reason.
//!
//! The test at the end of this file scans the sources as a second check on the
//! list. It reads the forms its self-test names; a name built at run time is
//! out of its reach, and for `AH_*` that is what the rule is for.

use std::ffi::OsString;

/// The words that make an `AH_*` name a secret, matched anywhere in it: a name
/// like `AH_APIKEY` is caught, at the cost of an exception for `..._HOTKEY`.
pub const SECRET_WORDS: &[&str] = &[
    "KEY",
    "SECRET",
    "TOKEN",
    "PASSWORD",
    "PASSPHRASE",
    "KEK",
    "JWT",
    "BEARER",
    "BASIC_AUTH",
    "CREDENTIAL",
];

/// The names outside `AH_*` that a server binary reads as its own credential,
/// and the credentials only the vault may hand to a child (the SaaS connectors').
pub const SERVER_SECRET_ENV_VARS: &[&str] = &[
    // The secret shield's values, and where they are read from: what the agent
    // must never see. A launch that shields secrets gets them through
    // `launch_secrets` (its descriptor), and no other child inherits them.
    "AH_SHIELD_SECRET",
    "AH_SHIELD_FROM",
    "AH_SHIELD_ENV",
    // `ah server`, and the access point: encrypts stored SSO secrets.
    "SSO_SECRETS_KEK",
    "SSO_SECRETS_KEK_ID",
    // `ah server`: authenticates its webhook and notification delivery.
    "N8N_WEBHOOK_TOKEN",
    "TWILIO_AUTH_TOKEN",
    // `ah-billing`.
    "STRIPE_SECRET_KEY",
    "STRIPE_WEBHOOK_SECRET",
    "BILLING_API_TOKEN",
    "BILLING_PROJECTION_SIGNING_KEY",
    // `ah-admin-api`.
    "ADMIN_API_BEARER_TOKENS",
    "PORTAL_API_SESSION_TOKENS",
    // `ah server` and the proxy read their sealed secrets from this directory.
    "CREDENTIALS_DIRECTORY",
    // The Extensions' credentials: the Department SaaS connectors'
    // (`ah-mcp-connector`) and the other Extensions' (Figma). No server binary
    // reads them, and no child may inherit them either: an Extension receives
    // its credential from the vault, set on its own process by the Extension
    // launch through the manifest's `[[credentials]] inject_as`
    // (specs/Department-SaaS-Connectors.md, "Credentials"), and an explicit
    // setting made after the scrub wins. A value in the server's environment
    // would reach every session, the agent included, without the vault or its
    // consent, so it stops here.
    "FIGMA_API_KEY",
    "STRIPE_API_KEY",
    "BREX_API_TOKEN",
    "DOCUSIGN_ACCESS_TOKEN",
    "GOOGLE_ANALYTICS_ACCESS_TOKEN",
    "GOOGLE_WORKSPACE_ACCESS_TOKEN",
    "HUBSPOT_ACCESS_TOKEN",
    "LINKEDIN_ACCESS_TOKEN",
    "MERCURY_API_TOKEN",
    "NOTION_ACCESS_TOKEN",
    "PANDADOC_ACCESS_TOKEN",
    "QUICKBOOKS_ACCESS_TOKEN",
    "SALESFORCE_ACCESS_TOKEN",
    "WEBFLOW_API_TOKEN",
    "WORDPRESS_COM_ACCESS_TOKEN",
    "XERO_ACCESS_TOKEN",
    "X_ACCESS_TOKEN",
    // ah-cloud-vm's AWS credential chain (277a4fd006): the container
    // credentials endpoint's token. The hub reads it through `var` and no
    // child of it inherits it: the fleet hub does not run on ECS. An
    // ECS-hosted hub whose `ah vm` children resolve container credentials
    // would need this revisited.
    "AWS_CONTAINER_AUTHORIZATION_TOKEN",
    // The semantic index's example embedding API key variable (5715a57e78).
    "EMBEDDINGS_TOKEN",
    // MiniMax Code's credentials (1f387830a4): its launches never inherit them
    // (ah-agents `minimax_code` STRIPPED_ENV); the vault hands the key over.
    "MAVIS_ACCESS_TOKEN",
    "MCODE_PROVIDER_API_KEY",
];

/// Names that look secret and are left to the child, each with the reason. For
/// `AH_*` this is the only way out of the rule.
pub const CHILD_NEEDS_ENV_VARS: &[(&str, &str)] = &[
    // A model provider's key is how an agent reaches its model. It is the
    // operator's, opens nothing of the server's, and a launch that declares an
    // envelope removes the ones its agent does not read
    // (`ah_agents::llm_credentials::unrelated_credential_env_vars`).
    ("AMP_API_KEY", "an agent's provider credential"),
    ("ANTHROPIC_API_KEY", "an agent's provider credential"),
    ("ANTHROPIC_API_KEY_FILE", "an agent's provider credential"),
    ("ANTHROPIC_AUTH_TOKEN", "an agent's provider credential"),
    ("CLAUDE_CODE_OAUTH_TOKEN", "an agent's provider credential"),
    ("CODEX_API_KEY", "an agent's provider credential"),
    (
        "AH_CODEX_OPENAI_ACCESS_TOKEN",
        "an agent's provider credential",
    ),
    (
        "AH_REQUEST_CAPTURE_CODEX_API_KEY",
        "an agent's provider credential, in request capture",
    ),
    ("COPILOT_GITHUB_TOKEN", "an agent's provider credential"),
    ("CURSOR_API_KEY", "an agent's provider credential"),
    ("CURSOR_AUTH_TOKEN", "an agent's provider credential"),
    ("GEMINI_API_KEY", "an agent's provider credential"),
    ("GOOGLE_API_KEY", "an agent's provider credential"),
    ("META_API_KEY", "an agent's provider credential"),
    ("OPENAI_API_KEY", "an agent's provider credential"),
    ("OPENAI_API_KEY_FILE", "an agent's provider credential"),
    ("OPENCODE_API_KEY", "an agent's provider credential"),
    ("OPENROUTER_API_KEY", "an agent's provider credential"),
    // ZCode's own login and key, read by the `zcode` CLI. Like the other
    // agents' credentials they are the operator's and open nothing of the
    // server's; `ah_agents::zcode` removes all four from every ZCode launch
    // (`STRIPPED_ENV`), so a launch home never unlocks with the operator's.
    (
        "ZCODE_API_KEY",
        "an agent's provider credential (ah_agents::zcode strips it from a launch)",
    ),
    (
        "ZCODE_CREDENTIALS_FILE",
        "an agent's provider credential (ah_agents::zcode strips it from a launch)",
    ),
    (
        "ZCODE_CREDENTIAL_SECRET",
        "an agent's provider credential (ah_agents::zcode strips it from a launch)",
    ),
    (
        "ZCODE_CREDENTIAL_SECRET_FILE",
        "an agent's provider credential (ah_agents::zcode strips it from a launch)",
    ),
    // The operator's telemetry vendors' keys (the presets'). The exporters of
    // what a server launches read them from their own environment: the session's
    // `ah`, its recorder and its `llm-api-proxy` processes, whose table names the
    // variables and which inherit them from the server, so removing them here
    // would end every session's export. Each place `ah` starts the agent removes
    // them (specs/OpenTelemetry-Observability-Export.md § "Exporter Lifecycle",
    // "Vendor credentials stop at the exporters").
    ("DD_API_KEY", "read by the launch's own telemetry exporters"),
    (
        "HONEYCOMB_API_KEY",
        "read by the launch's own telemetry exporters",
    ),
    (
        "LANGFUSE_PUBLIC_KEY",
        "read by the launch's own telemetry exporters",
    ),
    (
        "LANGFUSE_SECRET_KEY",
        "read by the launch's own telemetry exporters",
    ),
    ("ACP_LLM_API_KEY", "an agent's provider credential"),
    ("ANTHROPIC_AWS_API_KEY", "an agent's provider credential"),
    (
        "ANTHROPIC_FOUNDRY_API_KEY",
        "an agent's provider credential",
    ),
    (
        "ANTHROPIC_FOUNDRY_AUTH_TOKEN",
        "an agent's provider credential",
    ),
    ("ANTHROPIC_IDENTITY_TOKEN", "an agent's provider credential"),
    (
        "ANTHROPIC_IDENTITY_TOKEN_FILE",
        "an agent's provider credential",
    ),
    ("AWS_BEARER_TOKEN_BEDROCK", "an agent's provider credential"),
    ("CAPI_HMAC_KEY", "an agent's provider credential"),
    (
        "CLAUDE_BRIDGE_OAUTH_TOKEN",
        "an agent's provider credential",
    ),
    (
        "CLAUDE_CODE_API_KEY_FILE_DESCRIPTOR",
        "an agent's provider credential",
    ),
    (
        "CLAUDE_CODE_GATEWAY_TOKEN",
        "an agent's provider credential",
    ),
    (
        "CLAUDE_CODE_GATEWAY_TOKEN_FILE_DESCRIPTOR",
        "an agent's provider credential",
    ),
    (
        "CLAUDE_CODE_OAUTH_REFRESH_TOKEN",
        "an agent's provider credential",
    ),
    (
        "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR",
        "an agent's provider credential",
    ),
    (
        "CLAUDE_CODE_SESSION_ACCESS_TOKEN",
        "an agent's provider credential",
    ),
    (
        "CLAUDE_SESSION_INGRESS_TOKEN_FILE",
        "an agent's provider credential",
    ),
    (
        "CLAUDE_TRUSTED_DEVICE_TOKEN",
        "an agent's provider credential",
    ),
    ("COPILOT_HMAC_KEY", "an agent's provider credential"),
    ("COPILOT_PROVIDER_API_KEY", "an agent's provider credential"),
    (
        "COPILOT_PROVIDER_BEARER_TOKEN",
        "an agent's provider credential",
    ),
    ("CURSOR_ACCESS_TOKEN", "an agent's provider credential"),
    ("GITHUB_COPILOT_API_TOKEN", "an agent's provider credential"),
    ("GITHUB_COPILOT_TOKEN", "an agent's provider credential"),
    (
        "GOOGLE_APPLICATION_CREDENTIALS",
        "an agent's provider credential",
    ),
    (
        "GOOGLE_CLOUD_ACCESS_TOKEN",
        "an agent's provider credential",
    ),
    ("GOOSE_ANTHROPIC_API_KEY", "an agent's provider credential"),
    ("GOOSE_GEMINI_API_KEY", "an agent's provider credential"),
    ("GOOSE_GOOGLE_API_KEY", "an agent's provider credential"),
    ("GOOSE_OPENAI_API_KEY", "an agent's provider credential"),
    ("GOOSE_OPENROUTER_API_KEY", "an agent's provider credential"),
    ("GOOSE_PROVIDER__API_KEY", "an agent's provider credential"),
    ("GROK_CODE_XAI_API_KEY", "an agent's provider credential"),
    ("QWEN_API_KEY", "an agent's provider credential"),
    ("XAI_API_KEY", "an agent's provider credential"),
    // Reach a forge: `git` and an agent's `gh` use them. The operator's.
    ("GH_TOKEN", "git and gh reach the forge with it"),
    ("GH_TOKEN_FILE", "git and gh reach the forge with it"),
    ("GITHUB_TOKEN", "git and gh reach the forge with it"),
    ("GITHUB_TOKEN_FILE", "git and gh reach the forge with it"),
    // Reach a cloud or VM host: `ah vm starting-point` provisions with them.
    ("AH_VM_HARNESS_TOKEN", "ah vm reaches its harness with it"),
    (
        "AH_VM_HARNESS_TOKEN_FILE",
        "ah vm reaches its harness with it",
    ),
    ("AWS_ACCESS_KEY_ID", "ah vm provisions with it"),
    (
        "AWS_CONTAINER_CREDENTIALS_FULL_URI",
        "ah vm provisions with it",
    ),
    (
        "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI",
        "ah vm provisions with it",
    ),
    ("AWS_SECRET_ACCESS_KEY", "ah vm provisions with it"),
    ("AWS_SESSION_TOKEN", "ah vm provisions with it"),
    ("AWS_SHARED_CREDENTIALS_FILE", "ah vm provisions with it"),
    ("AWS_WEB_IDENTITY_TOKEN_FILE", "ah vm provisions with it"),
    ("AZURE_ACCESS_TOKEN", "ah vm provisions with it"),
    ("DIGITALOCEAN_TOKEN", "ah vm provisions with it"),
    ("DO_TOKEN", "ah vm provisions with it"),
    ("GCP_BEARER_TOKEN", "ah vm provisions with it"),
    ("GOOGLE_OAUTH_ACCESS_TOKEN", "ah vm provisions with it"),
    ("HCLOUD_TOKEN", "ah vm provisions with it"),
    ("KUBE_TOKEN", "ah vm provisions with it"),
    ("NOMAD_TOKEN", "ah vm provisions with it"),
    ("OS_PASSWORD", "ah vm provisions with it"),
    ("OVH_APPLICATION_KEY", "ah vm provisions with it"),
    ("OVH_APPLICATION_SECRET", "ah vm provisions with it"),
    ("OVH_CONSUMER_KEY", "ah vm provisions with it"),
    // The agent launch's own: where its provider credential is, and how to get it.
    (
        "AH_CLAUDE_CREDENTIALS_JSON_FILE",
        "an agent's provider credential",
    ),
    (
        "AH_CREDENTIALS_FORCE_CLAUDE_LOGIN_METHOD",
        "chooses an agent's login",
    ),
    (
        "AH_CREDENTIALS_WAIT_OUT_SESSION_LIMIT_UP_TO",
        "a duration for an agent's login",
    ),
    ("AH_CREDENTIAL_ACCOUNT", "names an account, for attribution"),
    ("AH_CURSOR_FORCE_FILE_CREDENTIALS", "a switch"),
    ("AH_CURSOR_PROJECT_KEYCHAIN_CREDENTIALS", "a switch"),
    ("AH_DISABLE_KEYCHAIN_FALLBACK", "a switch"),
    (
        "AH_EXTRAS_FIXTURE_CREDENTIAL_ENV",
        "names a fixture's variable",
    ),
    // Not secrets, whatever their names say.
    ("AH_PROVISION_PUBLIC_KEY", "a public key"),
    ("AH_INBOUND_EMAIL_REVOKED_KEY_IDS", "key ids, not keys"),
    ("AH_SECRET_SHIELD_MODE", "a mode"),
    ("AH_TRUST_SECRET_SOURCES", "a setting"),
    ("GIT_CONFIG_KEY", "a Git configuration name"),
    (
        "AGENT_CLI_CREDENTIAL_STORE",
        "chooses a store, not a secret",
    ),
    (
        "_AH_INTERNAL_CREDENTIALS_STORAGE_PATH",
        "a path an agent launch sets",
    ),
    ("PORTAL_API_ACCEPT_API_KEYS", "a switch"),
    ("TOKENS_LIMIT", "a usage API's value, not a variable"),
    (
        "AH_CHAT_HISTORY_KEY_FILE",
        "a path: ah reads it to decide what the sandbox hides",
    ),
    ("AH_ACCESS_TOKEN_TTL_SECS", "a duration"),
    ("AH_REFRESH_TOKEN_TTL_SECS", "a duration"),
    ("AH_AUTHORIZED_KEYS", "public keys"),
    ("AH_BACKGROUND_CHAT_HOTKEY", "a keyboard shortcut"),
    ("AH_BACKGROUND_CODING_HOTKEY", "a keyboard shortcut"),
    ("AH_BACKGROUND_HOLD_TO_TALK_HOTKEY", "a keyboard shortcut"),
    ("AH_BACKGROUND_HOTKEY", "a keyboard shortcut"),
    ("AH_BACKGROUND_TRAY_TARGET_TOKENS_PER_SEC", "a rate"),
    ("AH_TARGET_TOKENS_PER_SEC", "a rate"),
    ("AH_JWT_AUDIENCE", "public claims of a token"),
    ("AH_JWT_ISSUER", "public claims of a token"),
];

/// Whether a launch must not inherit `name`.
pub fn is_server_secret(name: &str) -> bool {
    if CHILD_NEEDS_ENV_VARS.iter().any(|(known, _)| *known == name) {
        return false;
    }
    if SERVER_SECRET_ENV_VARS.contains(&name) {
        return true;
    }
    // Upper-cased because Windows matches environment names without case.
    let upper = name.to_ascii_uppercase();
    upper.starts_with("AH_")
        && (upper.ends_with("DATABASE_URL") || SECRET_WORDS.iter().any(|word| upper.contains(word)))
}

/// Every variable to remove from a launch, for the environment this process
/// has now: the list's names, and each name set now that [`is_server_secret`]
/// names. A name that is not valid Unicode is judged by its readable part.
pub fn server_secret_names() -> Vec<OsString> {
    let mut names: Vec<OsString> = SERVER_SECRET_ENV_VARS.iter().map(OsString::from).collect();
    names.extend(
        std::env::vars_os()
            .map(|(name, _)| name)
            .filter(|name| is_server_secret(&name.to_string_lossy())),
    );
    names
}

/// Whether `command` was scrubbed: it removes every name of the list. Only for
/// a site's test, which reads the built command, so removing the site's scrub
/// goes red without a live server.
pub fn command_is_scrubbed(command: &std::process::Command) -> bool {
    SERVER_SECRET_ENV_VARS.iter().all(|name| {
        command
            .get_envs()
            .any(|(key, value)| key == std::ffi::OsStr::new(name) && value.is_none())
    })
}

/// Remove the server's secrets from what a blocking command would inherit.
/// Call it before setting what the child is explicitly meant to have.
pub fn scrub_std(command: &mut std::process::Command) {
    for name in server_secret_names() {
        command.env_remove(name);
    }
}

/// Remove the server's secrets from what an async command would inherit.
/// Call it before setting what the child is explicitly meant to have.
#[cfg(feature = "tokio")]
pub fn scrub_tokio(command: &mut tokio::process::Command) {
    for name in server_secret_names() {
        command.env_remove(name);
    }
}

/// The words that make an `AH_*` name look like a secret's to the
/// allow-list ([`child_env_allowed`]), whatever [`is_server_secret`] says of
/// it: a variable added later under such a name stays out of a child that
/// runs repository code by default (hub-perf lead, 2026-12-03).
pub const SECRET_LOOKING_WORDS: &[&str] = &[
    "KEY",
    "TOKEN",
    "SECRET",
    "PASSWORD",
    "CREDENTIAL",
    "PRIVATE",
];

/// `AH_*` names that look like a secret's ([`name_looks_secret`]) but that
/// a child running repository code receives all the same, each by its exact
/// name, with why. Every other look-alike stays out.
pub const ALLOWED_SECRET_LOOKING_AH_VARS: &[(&str, &str)] = &[(
    "AH_CHAT_HISTORY_KEY_FILE",
    "a path, not a key: `ah` reads it to know which file the sandboxes it builds must hide",
)];

/// The variables, other than `AH_*` ones, that a child running repository
/// code receives ([`allow_list_std`]): what `ah` and `git` need to run,
/// find their configuration and write in the right locale and time zone.
/// `LOCALE_ARCHIVE` and `TZDIR` are where a Nix-built program finds its
/// locales and time zones (the hub's unit sets both).
pub const ALLOWED_CHILD_ENV_VARS: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "TMPDIR",
    "LANG",
    "LANGUAGE",
    "TZ",
    "LOCALE_ARCHIVE",
    "TZDIR",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_STATE_HOME",
    "XDG_CACHE_HOME",
    "XDG_RUNTIME_DIR",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "NIX_SSL_CERT_FILE",
    "RUST_LOG",
    "RUST_BACKTRACE",
];

/// The prefixes of the other variables such a child receives: the locale
/// categories and Git's author and committer identity.
pub const ALLOWED_CHILD_ENV_PREFIXES: &[&str] = &["LC_", "GIT_AUTHOR_", "GIT_COMMITTER_"];

/// Whether `name` contains one of [`SECRET_LOOKING_WORDS`], in any case (as a
/// substring: `AH_HOTKEY_MAP` counts too, and stays out).
pub fn name_looks_secret(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    SECRET_LOOKING_WORDS.iter().any(|word| upper.contains(word))
}

/// Whether a child that runs repository code may receive `name`
/// ([`allow_list_std`]): an `AH_*` name that is neither a server's secret
/// ([`is_server_secret`]) nor looks like one ([`name_looks_secret`]), or a name of
/// [`ALLOWED_CHILD_ENV_VARS`] / [`ALLOWED_CHILD_ENV_PREFIXES`].
pub fn child_env_allowed(name: &std::ffi::OsStr) -> bool {
    let Some(name) = name.to_str() else {
        return false;
    };
    if name.starts_with("AH_") {
        return !is_server_secret(name)
            && (!name_looks_secret(name)
                || ALLOWED_SECRET_LOOKING_AH_VARS.iter().any(|(allowed, _)| *allowed == name));
    }
    ALLOWED_CHILD_ENV_VARS.contains(&name)
        || ALLOWED_CHILD_ENV_PREFIXES.iter().any(|prefix| name.starts_with(prefix))
}

/// Give a blocking command that runs repository code (or code that may run
/// it: Git hooks, a repository's finishing helper) only the allow-listed
/// part of this process's environment ([`child_env_allowed`]), instead of
/// all of it minus the known secrets ([`scrub_std`]): every variable this
/// process has now that the allow-list refuses (a name that is not UTF-8
/// too) is removed, each as its own removal. Call it before setting what
/// the child is explicitly meant to have, which the allow-list does not
/// limit.
///
/// It does not `env_clear`: after a clear, [`std::process::Command`] records
/// no later `env_remove`, so [`command_is_scrubbed`], a site test's guard
/// that a scrub is in place, could no longer see [`scrub_std`]'s removals.
/// The removals are taken from the environment as it is when this is called:
/// build the command and spawn it in one call, as the sites do, so that no
/// variable set in between reaches the child.
pub fn allow_list_std(command: &mut std::process::Command) {
    for (name, _) in std::env::vars_os() {
        if !child_env_allowed(&name) {
            command.env_remove(name);
        }
    }
}

/// [`allow_list_std`]'s removals and [`scrub_std`]'s, as a list of names, for a
/// launcher that builds its own command from a configuration's removals (the
/// Manager's ACP agent: `ah_agents`' `AcpHostConfig::env_remove`). It lists
/// every variable this process has now that [`child_env_allowed`] refuses (a
/// name that is not UTF-8 too) and every server secret
/// ([`server_secret_names`]), so the scrub still holds where
/// [`take_at_server_start`] left the secrets in place. Like [`allow_list_std`],
/// it reads the environment as it is now: take the list right before the
/// launch.
pub fn allow_list_removals() -> Vec<OsString> {
    let mut names: Vec<OsString> = std::env::vars_os()
        .map(|(name, _)| name)
        .filter(|name| !child_env_allowed(name))
        .collect();
    for name in server_secret_names() {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

/// A test's own switch, which guards nothing of a server's: a name with the
/// word `TEST` or `TESTS` in it (`AH_TEST_HOME`,
/// `_AH_ALLOW_REAL_CREDENTIAL_STORE_IN_TEST`). A word, not a substring: an
/// `AH_LATEST_TOKEN` would be a server's secret like any other.
/// [`take_at_server_start`] leaves these where they are, and the source scans
/// do not ask for them.
pub fn is_test_switch(name: &str) -> bool {
    name.split('_')
        .any(|word| word.eq_ignore_ascii_case("TEST") || word.eq_ignore_ascii_case("TESTS"))
}

/// The values [`take_at_server_start`] took out of this process's environment,
/// as (name, value). Set once; unset in every process that is not a server, and
/// in a server that left its secrets in place.
static TAKEN: std::sync::OnceLock<Vec<(OsString, OsString)>> = std::sync::OnceLock::new();

/// Read a variable the way [`std::env::var`] does, except that a server secret
/// [`take_at_server_start`] took out of the environment is answered from what it
/// took. Every read of a server secret goes through this or [`var_os`]: in a
/// server the variable is gone by the time anything reads it lazily, and in any
/// other process this is [`std::env::var`]. The source scan in this file's tests
/// refuses a direct read.
pub fn var(name: impl AsRef<std::ffi::OsStr>) -> Result<String, std::env::VarError> {
    match var_os(name) {
        Some(value) => value.into_string().map_err(std::env::VarError::NotUnicode),
        None => Err(std::env::VarError::NotPresent),
    }
}

/// [`var`] for a value that need not be Unicode: [`std::env::var_os`], or what
/// [`take_at_server_start`] took.
pub fn var_os(name: impl AsRef<std::ffi::OsStr>) -> Option<OsString> {
    let name = name.as_ref();
    TAKEN
        .get()
        .and_then(|taken| taken.iter().find(|(held, _)| held == name))
        .map(|(_, value)| value.clone())
        .or_else(|| std::env::var_os(name))
}

/// What [`take_at_server_start`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartRemoval {
    /// The secrets set at start-up are out of the environment and out of the
    /// memory `/proc/<pid>/environ` reads; [`var`] answers them. `names` counts
    /// them.
    Removed {
        /// How many variables were taken.
        names: usize,
    },
    /// No server secret was set.
    NothingToRemove,
    /// The secrets stay in the environment, for `reason`, which was reported.
    /// Every launch site still removes them ([`scrub_std`], [`scrub_tokio`]).
    LeftInPlace {
        /// Why they could not be taken.
        reason: String,
    },
}

/// Take the server's secrets out of its own environment, so that nothing it
/// starts can inherit one, whichever crate builds the command: every variable
/// set now that [`is_server_secret`] names, except a test's switches
/// ([`is_test_switch`]). The values stay readable through [`var`]. On Linux the
/// value bytes are also overwritten where the process started with them, so
/// `/proc/<pid>/environ`, which shows that memory and not the current
/// environment, no longer holds them either.
///
/// Call it first thing in a server's `main`, before the async runtime, logging
/// or anything else starts a thread: changing the environment is sound only
/// while nothing else can read it (`std::env::remove_var` is `unsafe` for that
/// reason). It checks: a process with another thread, or whose thread count
/// cannot be read, keeps its secrets and says why on stderr
/// ([`StartRemoval::LeftInPlace`]). So does every platform but Linux, where the
/// count is not read. The per-site scrub stays as the second line in every case.
///
/// The live-upgrade successor and a relaunched session do not need the server's
/// environment: the first is started by the activation command, not by the
/// server, and the second gets what it needs through
/// [`crate::launch_secrets`], which reads through [`var`].
pub fn take_at_server_start() -> StartRemoval {
    take_at_server_start_reporting(&mut std::io::stderr().lock())
}

/// [`take_at_server_start`], reporting a secret left in place to `report`
/// instead of stderr. Logging is not set up this early, so the report is the
/// only record (specs/Logging-Guidelines.md, "Before logging is initialized").
pub fn take_at_server_start_reporting(report: &mut dyn std::io::Write) -> StartRemoval {
    let names: Vec<OsString> = std::env::vars_os()
        .map(|(name, _)| name)
        .filter(|name| {
            let name = name.to_string_lossy();
            is_server_secret(&name) && !is_test_switch(&name)
        })
        .collect();
    if names.is_empty() {
        return StartRemoval::NothingToRemove;
    }
    let left_in_place = |report: &mut dyn std::io::Write, reason: String| {
        let _ = writeln!(
            report,
            "agent harbor: the server's secrets stay in its environment ({reason}); each \
             launch still removes them"
        );
        StartRemoval::LeftInPlace { reason }
    };
    #[cfg(target_os = "linux")]
    {
        match start_memory::thread_count_settled() {
            Ok(1) => {}
            Ok(threads) => {
                return left_in_place(report, format!("the process already has {threads} threads"));
            }
            Err(error) => {
                return left_in_place(
                    report,
                    format!("its thread count could not be read: {error}"),
                );
            }
        }
        let taken: Vec<(OsString, OsString)> = names
            .iter()
            .filter_map(|name| std::env::var_os(name).map(|value| (name.clone(), value)))
            .collect();
        // SAFETY: the process has one thread (checked just above), so nothing
        // else reads or changes the environment while it is rewritten, and
        // nothing has started that could.
        unsafe {
            start_memory::overwrite_values(&names);
            for name in &names {
                std::env::remove_var(name);
            }
        }
        let count = taken.len();
        // A second call finds nothing to take (the variables are gone), so the
        // first call's values are the ones kept.
        let _ = TAKEN.set(taken);
        StartRemoval::Removed { names: count }
    }
    #[cfg(not(target_os = "linux"))]
    {
        left_in_place(
            report,
            "only on Linux does the server check that it has one thread".to_string(),
        )
    }
}

/// The memory a Linux process's environment lives in.
#[cfg(target_os = "linux")]
mod start_memory {
    use std::ffi::{CStr, OsString};
    use std::os::unix::ffi::OsStrExt as _;

    unsafe extern "C" {
        /// The C library's environment: an array of `NAME=value` strings, ended
        /// by a null pointer. <https://man7.org/linux/man-pages/man7/environ.7.html>
        static mut environ: *mut *mut libc::c_char;
    }

    /// How many threads this process has: the entries of `/proc/self/task`
    /// (<https://man7.org/linux/man-pages/man5/proc_pid_task.5.html>).
    pub(super) fn thread_count() -> std::io::Result<usize> {
        let mut count = 0;
        for entry in std::fs::read_dir("/proc/self/task")? {
            entry?;
            count += 1;
        }
        Ok(count)
    }

    /// [`thread_count`], given a moment to fall to one: a thread that has just
    /// been joined (`ah` parses its command line on a thread of its own before
    /// this runs) leaves `/proc/self/task` shortly after the join returns, not at
    /// once. Waits at most about 100 ms, and only while more than one is listed.
    pub(super) fn thread_count_settled() -> std::io::Result<usize> {
        let mut count = thread_count()?;
        for _ in 0..50 {
            if count == 1 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
            count = thread_count()?;
        }
        Ok(count)
    }

    /// Zero the value of each of `names`, in place, wherever this process holds
    /// it: in the strings the C library's `environ` points to now, and in the
    /// block the kernel copied the environment into at `execve`, which is what
    /// `/proc/<pid>/environ` shows whatever the current environment says
    /// (fields `env_start` and `env_end` of `/proc/self/stat`:
    /// <https://man7.org/linux/man-pages/man5/proc_pid_stat.5.html>). The two
    /// are usually the same memory; they differ for a variable set after start.
    ///
    /// # Safety
    ///
    /// No other thread may exist: the environment is read and written without
    /// the lock `std::env` takes.
    pub(super) unsafe fn overwrite_values(names: &[OsString]) {
        let wanted = |entry: &[u8]| -> Option<usize> {
            let equals = entry.iter().position(|byte| *byte == b'=')?;
            names
                .iter()
                .any(|name| name.as_bytes() == &entry[..equals])
                .then_some(equals + 1)
        };
        // SAFETY: the caller guarantees one thread. `environ` is a valid,
        // null-terminated array of valid, NUL-terminated strings, and each is
        // writable memory this process owns (the start-up block or a string
        // `setenv` allocated); the write stays inside the string, before its NUL.
        unsafe {
            let mut entry = std::ptr::addr_of!(environ).read();
            while !entry.is_null() && !(*entry).is_null() {
                let string = *entry;
                let bytes = CStr::from_ptr(string).to_bytes();
                if let Some(value_at) = wanted(bytes) {
                    std::ptr::write_bytes(string.add(value_at), 0, bytes.len() - value_at);
                }
                entry = entry.add(1);
            }
        }
        let Some((start, end)) = environment_block() else {
            return;
        };
        // SAFETY: `[start, end)` is the environment block of this process's own
        // stack, mapped readable and writable for its whole life, and nothing
        // else touches it (one thread). Each write stays inside one entry.
        unsafe {
            let block = std::slice::from_raw_parts_mut(start as *mut u8, end - start);
            let mut at = 0;
            while at < block.len() {
                let length =
                    block[at..].iter().position(|byte| *byte == 0).unwrap_or(block.len() - at);
                if let Some(value_at) = wanted(&block[at..at + length]) {
                    block[at + value_at..at + length].fill(0);
                }
                at += length + 1;
            }
        }
    }

    /// `env_start` and `env_end` of `/proc/self/stat`: fields 50 and 51, counted
    /// from 1, after the command name in parentheses, which may itself hold
    /// spaces and parentheses (so the split is at the last `)`).
    fn environment_block() -> Option<(usize, usize)> {
        let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
        let fields: Vec<&str> = stat[stat.rfind(')')? + 1..].split_whitespace().collect();
        // The first field after the name is field 3.
        let start: usize = fields.get(50 - 3)?.parse().ok()?;
        let end: usize = fields.get(51 - 3)?.parse().ok()?;
        (start != 0 && end > start).then_some((start, end))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_process_output::ReliableOutput as _;
    use std::collections::BTreeSet;
    use std::path::Path;

    /// Outside a server (no snapshot taken: [`TAKEN`] is unset), [`var`] and
    /// [`var_os`] read the process environment as [`std::env::var`] does. A
    /// CLI run or an agent launch that reads a server secret through them
    /// (MiniMax Code's key, the AWS credential chain, `ah credentials aws`)
    /// sees what the operator exported.
    #[test]
    #[serial_test::serial(env)]
    fn outside_a_server_var_reads_the_environment() {
        let name = "MCODE_PROVIDER_API_KEY";
        assert!(
            TAKEN.get().is_none(),
            "premise: this process took no snapshot"
        );
        assert!(is_server_secret(name), "premise: {name} is a server secret");
        let previous = std::env::var_os(name);
        // SAFETY: `serial(env)`; restored below.
        unsafe { std::env::set_var(name, "exported-by-the-operator") };
        let (read, read_os) = (var(name), var_os(name));
        // SAFETY: as above.
        unsafe {
            match previous {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        }
        assert_eq!(read.as_deref(), Ok("exported-by-the-operator"));
        assert_eq!(
            read_os.as_deref(),
            Some(std::ffi::OsStr::new("exported-by-the-operator"))
        );
    }

    /// [`allow_list_std`] removes a variable the allow-list refuses as its
    /// own removal, visible in the built command, and leaves an allowed one
    /// to be inherited. After an `env_clear` neither would show, and
    /// [`command_is_scrubbed`] could not see [`scrub_std`]'s removals.
    #[test]
    #[serial_test::serial(env)]
    fn a_built_command_shows_each_refused_variable_as_removed() {
        let refused = "HUB_HOST_ONLY_SETTING_7a3f";
        let previous = std::env::var_os(refused);
        // SAFETY: `serial(env)`; restored below.
        unsafe { std::env::set_var(refused, "planted") };
        let mut command = std::process::Command::new("true");
        allow_list_std(&mut command);
        scrub_std(&mut command);
        // SAFETY: as above.
        unsafe {
            match previous {
                Some(value) => std::env::set_var(refused, value),
                None => std::env::remove_var(refused),
            }
        }
        let envs: Vec<_> = command.get_envs().collect();
        assert!(
            envs.contains(&(std::ffi::OsStr::new(refused), None)),
            "the refused variable is removed visibly: {envs:?}"
        );
        assert!(
            !envs.iter().any(|(name, _)| *name == std::ffi::OsStr::new("PATH")),
            "an allowed variable is left to be inherited: {envs:?}"
        );
        assert!(
            command_is_scrubbed(&command),
            "the scrub's removals still show"
        );
    }

    /// The removals a launcher that builds its own command is given name
    /// what [`allow_list_std`] removes (here a variable set now that the
    /// allow-list refuses) and every secret of the list, set or not, and leave
    /// out a variable the allow-list keeps.
    #[test]
    #[serial_test::serial(env)]
    fn the_removal_list_names_each_refused_variable_and_every_listed_secret() {
        // A name and a value of its own: the scrub test that may run beside
        // this one refuses any inherited value that says "planted".
        let refused = "HUB_HOST_ONLY_REMOVAL_LIST_SETTING_5c1e";
        let previous = std::env::var_os(refused);
        // SAFETY: `serial(env)`; restored below.
        unsafe { std::env::set_var(refused, "refused by the allow-list") };
        let removals = allow_list_removals();
        // SAFETY: as above.
        unsafe {
            match previous {
                Some(value) => std::env::set_var(refused, value),
                None => std::env::remove_var(refused),
            }
        }
        assert!(removals.contains(&OsString::from(refused)), "{removals:?}");
        for name in SERVER_SECRET_ENV_VARS.iter().copied() {
            assert!(
                removals.contains(&OsString::from(name)),
                "{name} is not removed: {removals:?}"
            );
        }
        assert!(
            !removals.contains(&OsString::from("PATH")),
            "an allowed variable is removed: {removals:?}"
        );
    }

    /// The allow-list for children that run repository code: what `ah` and
    /// `git` need passes, the server's secrets do not, and neither does an
    /// `AH_*` name that only looks like a secret's (one added later, or one
    /// [`CHILD_NEEDS_ENV_VARS`] lets through the scrub), nor any other name.
    #[test]
    fn the_allow_list_keeps_what_a_child_needs_and_nothing_secret_looking() {
        let allowed = |name: &str| child_env_allowed(std::ffi::OsStr::new(name));
        for name in [
            "PATH",
            "HOME",
            "LANG",
            "LC_ALL",
            "LOCALE_ARCHIVE",
            "TZDIR",
            "XDG_RUNTIME_DIR",
            "RUST_LOG",
            "GIT_AUTHOR_NAME",
            "GIT_COMMITTER_EMAIL",
            "AH_HOME",
            "AH_DAEMON_DB_PATH",
            "AH_SNAPSHOT_PROVIDER",
        ] {
            assert!(allowed(name), "{name} reaches the child");
        }
        for name in [
            "AH_VAULT_PASSPHRASE",
            "AH_API_KEY_FILE",
            "AH_API_KEYS_DIR",
            "CREDENTIALS_DIRECTORY",
            "AH_FUTURE_SECRET_TOKEN",
            "AH_SIGNING_PRIVATE_PEM",
            "AH_HUB_POSTGRES_URL_PASSWORD",
            "RUNTIME_DIRECTORY",
            "GIT_SSH_COMMAND",
            "SOME_HOST_SETTING",
        ] {
            assert!(!allowed(name), "{name} stays out of the child");
        }
        // Each exact exception passes; any other look-alike, including one
        // that only extends an exception's name, stays out.
        for (name, _) in ALLOWED_SECRET_LOOKING_AH_VARS {
            assert!(allowed(name), "{name} is allowed by its exact name");
            assert!(!allowed(&format!("{name}_2")), "{name}_2 is not");
        }
        for (name, _) in CHILD_NEEDS_ENV_VARS {
            let excepted =
                ALLOWED_SECRET_LOOKING_AH_VARS.iter().any(|(allowed, _)| allowed == name);
            if name.starts_with("AH_") && name_looks_secret(name) && !excepted {
                assert!(!allowed(name), "{name} looks secret and stays out");
            }
        }
    }

    /// Outside `AH_*`, a name looks secret when it has a secret word as a word,
    /// singular or plural, so `HOTKEY` and `KEYCHAIN` do not count there.
    fn looks_secret(name: &str) -> bool {
        let spaced = format!("_{name}_");
        SECRET_WORDS.iter().any(|word| {
            spaced.contains(&format!("_{word}_")) || spaced.contains(&format!("_{word}S_"))
        })
    }

    fn is_name_char(c: char) -> bool {
        c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'
    }

    /// The upper-case name opening `rest`, which starts after an opening quote,
    /// when the string is that name or a `format!` with that name as its head.
    fn quoted_name(rest: &str) -> Option<String> {
        let name: String = rest.chars().take_while(|c| is_name_char(*c)).collect();
        (!name.is_empty() && rest[name.len()..].starts_with(['"', '{']))
            .then(|| name.trim_end_matches('_').to_string())
    }

    /// The quoted name right after `marker`, past optional white space.
    fn quoted_after(text: &str, marker: &str, names: &mut BTreeSet<String>) {
        for (at, _) in text.match_indices(marker) {
            let rest = text[at + marker.len()..].trim_start();
            if let Some(name) = rest.strip_prefix('"').and_then(quoted_name) {
                names.insert(name);
            }
        }
    }

    /// `env!` and `option_env!` read at compile time, so nothing is inherited.
    fn without_compile_time_reads(value: &str) -> String {
        let mut kept = String::new();
        let mut rest = value;
        while let Some(at) = rest.find("env!(") {
            kept.push_str(&rest[..at]);
            let after = &rest[at..];
            let end = after.find(')').map_or(after.len(), |end| end + 1);
            rest = &after[end..];
        }
        kept.push_str(rest);
        kept
    }

    /// The endings of an item's name that say it holds words, not variable
    /// names (`ENV_SECRET_SUFFIXES`, `SECRET_WORDS`): [`names_in_items`] skips
    /// such an item.
    const VOCABULARY_ITEMS: [&str; 3] = ["_SUFFIXES", "_PREFIXES", "_WORDS"];

    /// Every name in a `const` or `static` string or string array, the value on
    /// the same line or a later one.
    fn names_in_items(text: &str, keyword: &str, names: &mut BTreeSet<String>) {
        for (at, _) in text.match_indices(keyword) {
            let item = &text[at + keyword.len()..];
            let Some(colon) = item.find(':') else {
                continue;
            };
            let label = item[..colon].trim().trim_start_matches("mut ").trim();
            if label.is_empty() || !label.chars().all(is_name_char) {
                continue;
            }
            // A list of words names no variable: `ENV_SECRET_SUFFIXES` holds
            // `PASSWORD`, `TOKEN` and the rest, the endings a credential's name
            // has, and reading them as names made every word a variable.
            if VOCABULARY_ITEMS.iter().any(|ending| label.ends_with(ending)) {
                continue;
            }
            let Some(end) = item.find(';') else { continue };
            let Some((kind, value)) = item[colon..end].split_once('=') else {
                continue;
            };
            if !kind.contains("str") {
                continue;
            }
            let value = without_compile_time_reads(value);
            for piece in value.split('"').skip(1).step_by(2) {
                if !piece.is_empty() && piece.chars().all(is_name_char) {
                    names.insert(piece.trim_end_matches('_').to_string());
                }
            }
        }
    }

    /// The secret-looking names `text` reads: through `env::var`, `var_os` and
    /// the local `nonempty` helpers, a clap `env` in any spacing, a run-time name
    /// whose head `format!` writes, and a `const` or `static` that holds it.
    ///
    /// Out of its reach, and not claimed: a name assembled at run time beyond
    /// that head, or held in a local. `AH_*` needs no help for those, because
    /// [`is_server_secret`] judges what is really set.
    fn environment_names(text: &str) -> BTreeSet<String> {
        let mut names = BTreeSet::new();
        for marker in [
            "var(",
            "var_os(",
            "nonempty(",
            "nonempty_env(",
            "env_var(",
            "env=",
            "env =",
            "format!(",
        ] {
            quoted_after(text, marker, &mut names);
        }
        names_in_items(text, "const ", &mut names);
        names_in_items(text, "static ", &mut names);
        names.retain(|name| looks_secret(name));
        names
    }

    fn scan(directory: &Path, found: &mut BTreeSet<String>) {
        for entry in std::fs::read_dir(directory).expect("read a source directory") {
            let path = entry.expect("read an entry").path();
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
            if path.is_dir() {
                // Tests read their own fixtures' names, which guard nothing.
                if name != "tests" && name != "benches" && name != "target" {
                    scan(&path, found);
                }
            } else if name.ends_with(".rs") && !name.contains("test") && name != "server_secrets.rs"
            {
                let source = std::fs::read_to_string(&path).expect("read a source file");
                // A test module ends the file by this workspace's convention.
                let source = source.split("#[cfg(test)]\nmod tests").next().unwrap_or("");
                found.extend(environment_names(source));
            }
        }
    }

    fn scan_crates(crates: &Path, found: &mut BTreeSet<String>) {
        for entry in std::fs::read_dir(crates).expect("read a crates directory") {
            let source = entry.expect("read an entry").path().join("src");
            if source.is_dir() {
                scan(&source, found);
            }
        }
    }

    /// The names in this workspace's crates and in `platform/`, whose binaries
    /// are servers too. `platform/` is a submodule, so a checkout may lack it.
    fn workspace_names() -> (BTreeSet<String>, bool) {
        let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("the crates directory");
        let mut found = BTreeSet::new();
        scan_crates(crates, &mut found);
        let platform = crates.parent().expect("the repository").join("platform/crates");
        let has_platform = platform.is_dir();
        if has_platform {
            scan_crates(&platform, &mut found);
        }
        (found, has_platform)
    }

    /// Every `const` or `static` string in `text` that holds a variable name, as
    /// (item, name): how a read names a variable it does not spell out.
    fn name_items(text: &str, found: &mut std::collections::BTreeMap<String, String>) {
        for keyword in ["const ", "static "] {
            for (at, _) in text.match_indices(keyword) {
                let item = &text[at + keyword.len()..];
                let Some(colon) = item.find(':') else {
                    continue;
                };
                let label = item[..colon].trim();
                if label.is_empty() || !label.chars().all(is_name_char) {
                    continue;
                }
                let Some(end) = item.find(';') else { continue };
                let Some((kind, value)) = item[colon..end].split_once('=') else {
                    continue;
                };
                let value = value.trim();
                if kind.contains("str")
                    && value.len() >= 2
                    && value.starts_with('"')
                    && value.ends_with('"')
                {
                    let name = &value[1..value.len() - 1];
                    if !name.is_empty() && name.chars().all(is_name_char) {
                        found.insert(label.to_string(), name.to_string());
                    }
                }
            }
        }
    }

    /// The `const` / `static` name items of the scanned sources, by crate
    /// (its package name with `-` as `_`, as a path names it). One table for
    /// every crate made a name two crates define (`SOCKET_ENV`) resolve to
    /// whichever file the scan read last, in `read_dir` order, so the scan
    /// passed or failed with the filesystem (issue
    /// 2026-11-26-the-server-secret-read-scan-resolves-a-constant-by-whichever-crate-it-reads-last).
    #[derive(Default)]
    struct NameItems {
        by_crate: std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>,
    }

    impl NameItems {
        /// Add the items of `text`, a source of crate `krate`.
        fn add(&mut self, krate: &str, text: &str) {
            name_items(text, self.by_crate.entry(krate.to_string()).or_default());
        }

        /// The variable names `path` (`NAME`, `crate::m::NAME`,
        /// `other_crate::m::NAME`) may hold, read in `text`, a source of crate
        /// `reader`. A path that starts with another scanned crate resolves
        /// there; a bare name `text` imports from another crate (`use
        /// other_crate::…::{…, NAME, …};`) resolves in that crate; any other
        /// path resolves in `reader`. A name none of these defines may be any
        /// crate's: every definition is returned, so the scan flags the read
        /// when any of them is a secret rather than missing one.
        fn resolve(&self, reader: &str, text: &str, path: &str) -> Vec<String> {
            let mut segments: Vec<&str> = path.split("::").filter(|s| !s.is_empty()).collect();
            let Some(item) = segments.pop() else {
                return Vec::new();
            };
            let krate = match segments.first() {
                Some(first) if self.by_crate.contains_key(*first) => first.to_string(),
                _ => imported_from(text, item)
                    .filter(|krate| self.by_crate.contains_key(krate))
                    .unwrap_or_else(|| reader.to_string()),
            };
            if let Some(name) = self.by_crate.get(&krate).and_then(|items| items.get(item)) {
                return vec![name.clone()];
            }
            self.by_crate.values().filter_map(|items| items.get(item).cloned()).collect()
        }
    }

    /// The crate a `use` statement of `text` imports `item` from: the first
    /// segment of the first `use` that names `item` as a whole word. `crate`,
    /// `self` and `super` are this crate, so they answer nothing.
    fn imported_from(text: &str, item: &str) -> Option<String> {
        for (at, _) in text.match_indices("use ") {
            if at > 0
                && (text.as_bytes()[at - 1].is_ascii_alphanumeric()
                    || text.as_bytes()[at - 1] == b'_')
            {
                continue;
            }
            let statement = &text[at + "use ".len()..];
            let statement = &statement[..statement.find(';').unwrap_or(statement.len())];
            let names_item = statement
                .split(|c: char| !(is_name_char(c) || c.is_ascii_lowercase()))
                .any(|word| word == item);
            if !names_item {
                continue;
            }
            let first = statement.trim_start().trim_start_matches("::").split("::").next()?.trim();
            if !matches!(first, "crate" | "self" | "super") && !first.is_empty() {
                return Some(first.to_string());
            }
        }
        None
    }

    /// The server secrets `text` reads straight from the environment, past
    /// [`var`]: `std::env::var` or `var_os` (any path to it, any spacing) of a
    /// quoted name or of a `const` holding one (`items`). Not claimed: a name
    /// held in a local, a parameter or built at run time, which a helper such
    /// as `nonempty_env(name)` passes on; such a helper reads through [`var`]
    /// itself.
    fn direct_secret_reads(text: &str, reader: &str, items: &NameItems) -> BTreeSet<String> {
        let mut reads = BTreeSet::new();
        for marker in ["env::var(", "env::var_os("] {
            for (at, _) in text.match_indices(marker) {
                // `server_secrets::var(` ends in `var(` too, but not `env::var(`.
                let rest = text[at + marker.len()..].trim_start();
                let names = if let Some(quoted) = rest.strip_prefix('"') {
                    quoted.split('"').next().map(str::to_string).into_iter().collect()
                } else {
                    let item: String = rest
                        .trim_start_matches('&')
                        .chars()
                        .take_while(|c| is_name_char(*c) || c.is_ascii_lowercase() || *c == ':')
                        .collect();
                    items.resolve(reader, text, &item)
                };
                for name in names {
                    if is_server_secret(&name) && !is_test_switch(&name) {
                        reads.insert(name);
                    }
                }
            }
        }
        reads
    }

    /// `text` with the body of every `#[cfg(test)] mod name { ... }` blanked,
    /// wherever it is: code after a test module in the middle of a file is
    /// production code too. The brace matching skips string and character
    /// literals well enough for this workspace's sources.
    fn without_test_modules(text: &str) -> String {
        let bytes = text.as_bytes();
        let mut kept = bytes.to_vec();
        let mut from = 0;
        while let Some(found) = text[from..].find("#[cfg(test)]") {
            let start = from + found;
            let after = text[start + "#[cfg(test)]".len()..].trim_start();
            let after = after
                .strip_prefix("pub(crate) ")
                .or_else(|| after.strip_prefix("pub "))
                .unwrap_or(after);
            let Some(rest) = after.strip_prefix("mod ") else {
                from = start + 1;
                continue;
            };
            let Some(open) = rest.find(['{', ';']).filter(|at| rest.as_bytes()[*at] == b'{') else {
                from = start + 1;
                continue;
            };
            let mut at = text.len() - rest.len() + open;
            let (mut depth, mut in_string) = (0usize, false);
            while at < bytes.len() {
                match bytes[at] {
                    b'\\' if in_string => at += 1,
                    b'"' => in_string = !in_string,
                    b'\'' if !in_string && bytes.get(at + 2) == Some(&b'\'') => at += 2,
                    b'{' if !in_string => depth += 1,
                    b'}' if !in_string => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
                at += 1;
            }
            let end = (at + 1).min(bytes.len());
            for byte in &mut kept[start..end] {
                if *byte != b'\n' {
                    *byte = b' ';
                }
            }
            from = end;
        }
        String::from_utf8_lossy(&kept).into_owned()
    }

    /// Every production source of the workspace's crates, without its test
    /// modules: (path, text). Not `platform/`'s: its binaries are servers of
    /// their own that do not take their secrets out of their environment.
    fn production_sources() -> Vec<(String, std::path::PathBuf, String)> {
        fn walk(
            krate: &str,
            directory: &Path,
            found: &mut Vec<(String, std::path::PathBuf, String)>,
        ) {
            for entry in std::fs::read_dir(directory).expect("read a source directory") {
                let path = entry.expect("read an entry").path();
                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
                if path.is_dir() {
                    if name != "tests" && name != "benches" && name != "target" {
                        walk(krate, &path, found);
                    }
                } else if name.ends_with(".rs") && !name.contains("test") {
                    let source = std::fs::read_to_string(&path).expect("read a source file");
                    found.push((krate.to_string(), path, without_test_modules(&source)));
                }
            }
        }
        let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("the crates directory");
        let mut found = Vec::new();
        for entry in std::fs::read_dir(crates).expect("read the crates directory") {
            let directory = entry.expect("read an entry").path();
            let source = directory.join("src");
            if source.is_dir() {
                // The directory is the package's name (`ah-core`); a path
                // names the crate with `_` (`ah_core::`).
                let krate =
                    directory.file_name().and_then(|n| n.to_str()).unwrap_or("").replace('-', "_");
                walk(&krate, &source, &mut found);
            }
        }
        found
    }

    /// A server takes its secrets out of its environment at start-up
    /// ([`take_at_server_start`]), so a read of one straight from the
    /// environment afterwards finds nothing: every read goes through [`var`],
    /// which is the environment everywhere else. This scan is what keeps a new
    /// lazy reader from silently losing its value in a server.
    #[test]
    fn every_server_secret_read_goes_through_the_snapshot() {
        let sources = production_sources();
        let mut items = NameItems::default();
        for (krate, _, text) in &sources {
            items.add(krate, text);
        }
        let mut direct = Vec::new();
        let mut through_var = 0;
        for (krate, path, text) in &sources {
            if path.ends_with("ah-proc-contain/src/server_secrets.rs") {
                continue;
            }
            through_var += text.matches("server_secrets::var").count();
            for name in direct_secret_reads(text, krate, &items) {
                direct.push(format!("{}: {name}", path.display()));
            }
        }
        assert!(
            through_var > 10,
            "vacuity guard: the scan reads the sources that use the snapshot ({through_var})"
        );
        assert!(
            direct.is_empty(),
            "read these through ah_proc_contain::server_secrets::var / var_os: {direct:#?}"
        );
    }

    /// Each way the read scan claims, and the reads it must not count.
    #[test]
    fn the_read_scan_finds_each_direct_read() {
        let mut items = NameItems::default();
        items.add("ours", r#"pub const OUR_NAME: &str = "AH_OUR_TOKEN";"#);
        items.add("ours", r#"const NOT_SECRET: &str = "AH_SESSION_ID";"#);
        for source in [
            r#"std::env::var("AH_OUR_TOKEN")"#,
            r#"env::var_os( "AH_OUR_TOKEN" )"#,
            "std::env::var(\n    \"AH_OUR_TOKEN\",\n)",
            r#"std::env::var(OUR_NAME)"#,
            r#"std::env::var_os(&crate::names::OUR_NAME)"#,
            r#"std::env::var("STRIPE_SECRET_KEY")"#,
        ] {
            assert!(
                !direct_secret_reads(source, "ours", &items).is_empty(),
                "{source}"
            );
        }
        // A read after a test module in the middle of a file is still found;
        // one inside it is not.
        let file = "fn a() {}\n#[cfg(test)]\nmod tests {\n    fn t() { let _ = '{'; std::env::var(\"AH_IN_TEST_TOKEN\"); }\n}\nfn b() { std::env::var(\"AH_AFTER_TOKEN\"); }\n";
        let reads = direct_secret_reads(&without_test_modules(file), "ours", &items);
        assert_eq!(
            reads.into_iter().collect::<Vec<_>>(),
            ["AH_AFTER_TOKEN"],
            "{file}"
        );
        for source in [
            r#"ah_proc_contain::server_secrets::var("AH_OUR_TOKEN")"#,
            r#"server_secrets::var_os(OUR_NAME)"#,
            r#"std::env::var("AH_SESSION_ID")"#,
            r#"std::env::var(NOT_SECRET)"#,
            r#"std::env::var("GH_TOKEN")"#,
            r#"std::env::var("AH_TEST_DAEMON_DB_KEYING")"#,
        ] {
            assert!(
                direct_secret_reads(source, "ours", &items).is_empty(),
                "{source}"
            );
        }
    }

    /// Two crates that define a constant of one name each resolve it to their
    /// own, whichever the scan read first: a crate's read of its own
    /// non-secret `SOCKET_ENV` is not taken for another crate's secret one.
    /// A path naming the other crate, or a name only another crate defines,
    /// still resolves there.
    #[test]
    fn a_constant_two_crates_define_resolves_in_the_reading_crate() {
        let secret = r#"pub const SOCKET_ENV: &str = "AH_LAUNCH_SECRETS_SOCKET";"#;
        let plain = r#"pub const SOCKET_ENV: &str = "AH_SUDO_BROKER_SOCKET";"#;
        let only_there = r#"pub const ONLY_THERE: &str = "AH_OUR_TOKEN";"#;
        for order in [
            [("keeper", secret), ("broker", plain)],
            [("broker", plain), ("keeper", secret)],
        ] {
            let mut items = NameItems::default();
            for (krate, text) in order {
                items.add(krate, text);
            }
            items.add("keeper", only_there);
            let read = r#"std::env::var(SOCKET_ENV)"#;
            assert!(
                direct_secret_reads(read, "broker", &items).is_empty(),
                "the broker reads its own SOCKET_ENV ({order:?})"
            );
            assert!(
                !direct_secret_reads(read, "keeper", &items).is_empty(),
                "the keeper's SOCKET_ENV is a secret ({order:?})"
            );
            assert!(
                !direct_secret_reads(r#"std::env::var(keeper::SOCKET_ENV)"#, "broker", &items)
                    .is_empty(),
                "a path naming the keeper resolves there ({order:?})"
            );
            assert!(
                !direct_secret_reads(r#"std::env::var(ONLY_THERE)"#, "broker", &items).is_empty(),
                "an imported name only the keeper defines resolves there ({order:?})"
            );
            // A third crate that imports the broker's name reads the broker's.
            let importer =
                "use broker::{Request, SOCKET_ENV};\nfn f() { std::env::var(SOCKET_ENV); }";
            assert!(
                direct_secret_reads(importer, "client", &items).is_empty(),
                "a name imported from the broker resolves in the broker ({order:?})"
            );
            let importer = "use keeper::SOCKET_ENV;\nfn f() { std::env::var(SOCKET_ENV); }";
            assert!(
                !direct_secret_reads(importer, "client", &items).is_empty(),
                "a name imported from the keeper resolves in the keeper ({order:?})"
            );
        }
    }

    #[test]
    fn a_test_switch_is_a_word_not_a_substring() {
        for name in [
            "_AH_ALLOW_REAL_CREDENTIAL_STORE_IN_TEST",
            "AH_TEST_SECRET",
            "OUR_TESTS_KEY",
            "TEST_TOKEN",
        ] {
            assert!(is_test_switch(name), "{name}");
        }
        for name in [
            "AH_LATEST_TOKEN",
            "AH_TESTIFY_SECRET",
            "AH_CONTEST_KEY",
            "AH_JWT_SECRET",
        ] {
            assert!(!is_test_switch(name), "{name}");
        }
    }

    #[test]
    fn every_secret_looking_environment_name_is_scrubbed_or_explained() {
        let (found, has_platform) = workspace_names();
        assert!(
            found.contains("AH_JWT_SECRET") && found.contains("ANTHROPIC_API_KEY"),
            "vacuity guard: the scan reads the sources: {found:?}"
        );
        assert!(
            !has_platform || found.contains("STRIPE_SECRET_KEY"),
            "vacuity guard: the scan reads platform/: {found:?}"
        );
        let unclassified: Vec<_> = found
            .iter()
            .filter(|name| {
                !is_server_secret(name)
                    && !CHILD_NEEDS_ENV_VARS.iter().any(|(known, _)| known == name)
                    && !is_test_switch(name)
            })
            .collect();
        assert!(
            unclassified.is_empty(),
            "add each to SERVER_SECRET_ENV_VARS, or to CHILD_NEEDS_ENV_VARS with the reason: {unclassified:?}"
        );
    }

    /// Every form the scan claims, and the two it must not count.
    #[test]
    fn the_scan_finds_each_way_of_naming_a_variable() {
        for source in [
            r#"std::env::var("OUR_NEW_SECRET")"#,
            r#"std::env::var_os( "OUR_NEW_SECRET" )"#,
            "std::env::var(\n    \"OUR_NEW_SECRET\",\n)",
            r#"nonempty("OUR_NEW_SECRET")"#,
            r#"nonempty_env("OUR_NEW_SECRET")"#,
            r#"env_var("OUR_NEW_SECRET")"#,
            r#"#[arg(long, env = "OUR_NEW_SECRET")]"#,
            r#"#[arg(long, env="OUR_NEW_SECRET")]"#,
            r#"std::env::var(format!("OUR_NEW_SECRET_{up}"))"#,
            r#"pub const NAME: &str = "OUR_NEW_SECRET"; var(NAME)"#,
            r#"static NAME: &str = "OUR_NEW_SECRET";"#,
            r#"const NAME: &'static str = "OUR_NEW_SECRET";"#,
            "pub const NAME: &str =\n    \"OUR_NEW_SECRET\";",
            r#"const NAMES: &[&str] = &["OTHER", "OUR_NEW_SECRET"];"#,
        ] {
            assert!(
                environment_names(source).contains("OUR_NEW_SECRET"),
                "{source}"
            );
        }
        for word in [
            "JWT",
            "BEARER",
            "BASIC_AUTH",
            "CREDENTIAL",
            "CREDENTIALS",
            "KEK",
            "TOKENS",
        ] {
            let source = format!(r#"std::env::var("OUR_{word}")"#);
            assert!(!environment_names(&source).is_empty(), "{source}");
        }
        for source in [
            // A vocabulary, not names: the recorder's credential-name endings.
            r#"const ENV_SECRET_SUFFIXES: &[&str] = &["PASSWORD", "TOKEN", "API_KEY"];"#,
            r#"static OUR_SECRET_WORDS: &[&str] = &["OUR_NEW_SECRET"];"#,
            r#"const KEY_PREFIXES: &[&str] = &["OUR_NEW_SECRET"];"#,
            r#"std::env::var("OUR_BACKGROUND_HOTKEY")"#,
            r#"env!("OUR_NEW_SECRET")"#,
            r#"option_env!("OUR_NEW_SECRET")"#,
            r#"const NAME: &str = env!("OUR_NEW_SECRET");"#,
            r#"const NAME: Option<&str> = option_env!("OUR_NEW_SECRET");"#,
        ] {
            assert!(environment_names(source).is_empty(), "{source}");
        }
    }

    #[test]
    fn the_rule_decides_a_name_on_no_list() {
        for name in [
            "AH_SOMETHING_TOKEN",
            "AH_JWT",
            "AH_REST_BEARER",
            "AH_BILLING_API_TOKEN",
            "AH_APIKEY",
            "AH_POSTMARK_BASIC_AUTH",
            "AH_SOME_CREDENTIALS",
            "AH_DATABASE_URL",
            "AH_SERVING_DATABASE_URL",
            "STRIPE_SECRET_KEY",
        ] {
            assert!(is_server_secret(name), "{name}");
        }
        for name in [
            "AH_SESSION_ID",
            "AH_BACKGROUND_HOTKEY",
            "AH_SECRET_SHIELD_MODE",
            "AH_VM_HARNESS_TOKEN",
            "DATABASE_URL",
            "MIGRATION_DATABASE_URL",
            "OWNER_DATABASE_URL",
            "PGHOST",
            "PGPASSWORD",
            "GH_TOKEN",
            "AWS_SECRET_ACCESS_KEY",
            "SOME_PROJECTS_TOKEN",
        ] {
            assert!(!is_server_secret(name), "{name}");
        }
    }

    /// Runs only as the child of the test below, with its planted environment.
    #[test]
    fn scrubbed_child_environment_helper() {
        if std::env::var_os("AH_SCRUB_HELPER").is_none() {
            return;
        }
        let mut command = std::process::Command::new("env");
        scrub_std(&mut command);
        command.env("AH_SESSION_TOKEN", "the session's own");
        let output = command.reliable_output().expect("run env");
        std::io::Write::write_all(&mut std::io::stdout(), &output.stdout).expect("print");
    }

    /// A real child of a process holding the names: what it actually inherits.
    #[test]
    fn a_child_inherits_no_secret_and_keeps_what_is_the_operators() {
        let output = std::process::Command::new(std::env::current_exe().expect("this test"))
            .args([
                "--exact",
                "server_secrets::tests::scrubbed_child_environment_helper",
            ])
            .args(["--nocapture", "--test-threads=1"])
            .env("AH_SCRUB_HELPER", "1")
            .env("AH_SOMETHING_TOKEN", "planted")
            .env("AH_JWT", "planted")
            .env("AH_SESSION_TOKEN", "the server's")
            .env("STRIPE_SECRET_KEY", "planted")
            // The secret shield's values: a launch gets them through its
            // descriptor (`launch_secrets`), and no other child inherits them.
            .env("AH_SHIELD_SECRET", "planted")
            .env("AH_SHIELD_FROM", "/planted")
            .env("AH_SHIELD_ENV", "PLANTED_NAME")
            .env("AH_SECRET_SHIELD_MODE", "on")
            .env("AH_SESSION_ID", "kept")
            .env("DATABASE_URL", "kept")
            .env("PGHOST", "kept")
            .env("GH_TOKEN", "kept")
            .reliable_output()
            .expect("run the helper");
        let seen = String::from_utf8_lossy(&output.stdout);
        assert!(seen.contains("DATABASE_URL=kept"), "vacuity guard: {seen}");
        assert!(
            !seen.contains("planted") && !seen.contains("PLANTED"),
            "{seen}"
        );
        assert!(
            seen.contains("AH_SECRET_SHIELD_MODE=on"),
            "the mode is the child's: {seen}"
        );
        assert!(!seen.contains("the server's"), "{seen}");
        for kept in ["AH_SESSION_ID=kept", "PGHOST=kept", "GH_TOKEN=kept"] {
            assert!(seen.contains(kept), "{kept}: {seen}");
        }
        assert!(
            seen.contains("AH_SESSION_TOKEN=the session's own"),
            "{seen}"
        );
    }

    #[test]
    fn no_name_is_both_scrubbed_and_left_to_the_child() {
        for (name, reason) in CHILD_NEEDS_ENV_VARS {
            assert!(!SERVER_SECRET_ENV_VARS.contains(name), "{name}");
            assert!(!reason.is_empty());
        }
    }

    #[test]
    fn a_built_command_says_whether_it_was_scrubbed() {
        let mut command = std::process::Command::new("true");
        assert!(!command_is_scrubbed(&command));
        scrub_std(&mut command);
        assert!(command_is_scrubbed(&command));
        command.env("STRIPE_SECRET_KEY", "explicit");
        assert!(!command_is_scrubbed(&command), "an explicit setting wins");
    }
}
