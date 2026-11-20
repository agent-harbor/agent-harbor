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
    // The operator's telemetry vendors' keys (the presets'). The exporters of
    // what a server launches read them from their own environment: the session's
    // `ah`, its recorder and its `llm-api-proxy` processes, whose table names the
    // variables and which inherit them from the server
    // (specs/OpenTelemetry-Observability-Export.md § "Exporter Lifecycle"), so
    // removing them here would end every session's export. The agent itself
    // exports nothing and needs none; cutting them from its environment, where a
    // nested `ah` it starts may still need them, is HS-M4 unit U7's, delivered as
    // OpenTelemetry export M8 (issue
    // 2026-11-12-an-agent-inherits-the-operators-telemetry-vendor-keys.org).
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
    ("AWS_SECRET_ACCESS_KEY", "ah vm provisions with it"),
    ("AWS_SESSION_TOKEN", "ah vm provisions with it"),
    ("AWS_SHARED_CREDENTIALS_FILE", "ah vm provisions with it"),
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

#[cfg(test)]
mod tests {
    use super::*;
    use ah_process_output::ReliableOutput as _;
    use std::collections::BTreeSet;
    use std::path::Path;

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

    /// A test's own switch, which guards nothing of a server's: a name with the
    /// word `TEST` or `TESTS` in it (`AH_TEST_HOME`,
    /// `_AH_ALLOW_REAL_CREDENTIAL_STORE_IN_TEST`). A word, not a substring: an
    /// `AH_LATEST_TOKEN` would be a server's secret like any other.
    fn is_test_switch(name: &str) -> bool {
        name.split('_').any(|word| word == "TEST" || word == "TESTS")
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
