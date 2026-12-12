// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A `.env` file up the tree cannot reconfigure a ZCode launch.
//!
//! ZCode (CLI 0.18.0, tag `v4.0.0`) loads the nearest `.env` walking up from
//! its working directory to the filesystem root, with `dotenv`'s
//! `override: false` (`apps/zcode-cli/packages/cli/src/env.ts`, `findDotenv`
//! and `loadCliDotenv`; handbook `apps/zcode-cli/docs/usage/03-config.md`): it
//! fills every variable the launch left unset from that file, and never
//! replaces one the launch set. A repository's `.env`, or one in a directory
//! above it, could then choose the credential file, the provider file, the
//! session store and the product endpoint of an unattended (`yolo`) launch.
//!
//! The synthetic HOME recipe of `specs/3rd-Party-Agents/Zai-ZCode.md` says a
//! launch must make sure no stray `.env` exists up the tree; issue
//! `issues/2026-12-10-zcode-launches-have-no-stray-env-guard-though-m2-marks-it-implemented.org`
//! records that no launch did. These tests plant `.env` files in a temporary
//! repository and in its parent directory and inspect the planned launch: it
//! must be refused with a message naming the file and the key (writing
//! nothing into the home), or set the variable explicitly to its value inside
//! the launch home, which a `.env` cannot replace. ZCode passes every key of
//! that `.env` on to its Bash, MCP and WebFetch children, so a key outside
//! the shared launch-environment allowlist (`ah_agents::launch_env`) refuses
//! the launch too. A launch with no `.env`, or with one that defines only
//! allowlisted keys, must still work.
//!
//! Hermetic: no `zcode` binary runs, nothing outside the temporary
//! directories is written, and no real credential is involved. Each test
//! keeps its full output in its own log file and names it on failure.
#![cfg(feature = "zcode")]

use ah_agents::AgentLaunchConfig;
use ah_agents::zcode::{ZcodeAgent, ZcodeLaunchMode};
use ah_domain_types::{AgentOutputConfig, AgentUiStyle, OutputFormat};
use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

/// Every variable a ZCode launch must not inherit, with the value it must
/// carry instead: a path relative to the launch home (ZCode's own default
/// location there — `DefaultRuntimeConfig.storage` in
/// `apps/zcode-cli/packages/contracts/src/config/index.ts`, and
/// `getCredentialsFilePath` / `prepareCliProviderRuntimeEnv` at `v4.0.0`), or
/// `None` for the empty string, which every ZCode read of these variables
/// treats as "not configured" (they are tested for truthiness or trimmed).
const PINNED: &[(&str, Option<&str>)] = &[
    ("ZCODE_CREDENTIAL_SECRET", None),
    ("ZCODE_CREDENTIAL_SECRET_FILE", None),
    ("ZCODE_CREDENTIALS_FILE", Some(".zcode/v2/credentials.json")),
    (
        "ZCODE_PERSONAL_PROVIDER_CONFIG_FILE",
        Some(".zcode/v2/provider_config.json"),
    ),
    ("ZCODE_STORAGE_DIR", Some(".zcode")),
    ("ZCODE_SESSION_DB_PATH", Some(".zcode/cli/db/db.sqlite")),
    ("ZCODE_API_KEY", None),
    ("ZCODE_MODEL", None),
    ("ZCODE_BASE_URL", None),
    // fleet-review-1, finding 2: the aliases ZCode 0.18.0 also reads. The
    // session store's (`parseEnvConfig` takes the last of the two names in
    // key order, empty included), the product endpoint's and the variable
    // that picks between its test and production values
    // (`resolveRuntimeZCodeEndpointOrigin`), and the login endpoints `/login`
    // talks to (`packages/shared/src/zcodeEndpoint.ts`; all trimmed, so
    // empty means ZCode's default).
    ("ZCODE_SESSION_DB", Some(".zcode/cli/db/db.sqlite")),
    ("ZCODE_ENDPOINT_ORIGIN", None),
    ("ZCODE_PRODUCTION_BASE_URL", None),
    ("ZCODE_TEST_BASE_URL", None),
    ("ZCODE_ENV", None),
    ("BIGMODEL_API_BASE_URL", None),
    ("BIGMODEL_PRODUCTION_API_BASE_URL", None),
    ("BIGMODEL_TEST_API_BASE_URL", None),
    ("ZAI_OAUTH_ORIGIN", None),
    ("ZAI_PRODUCTION_OAUTH_ORIGIN", None),
    ("ZAI_TEST_OAUTH_ORIGIN", None),
    ("ZAI_BUSINESS_BASE_URL", None),
    ("ZAI_PRODUCTION_BUSINESS_BASE_URL", None),
    ("ZAI_TEST_BUSINESS_BASE_URL", None),
    ("ZAI_OAUTH_CLIENT_ID", None),
    ("ZAI_PRODUCTION_OAUTH_CLIENT_ID", None),
    ("ZAI_TEST_OAUTH_CLIENT_ID", None),
    ("ZAI_OAUTH_APP_ID", None),
];

/// What a planned launch looks like to these tests: the variables its command
/// sets (`Some`) or removes (`None`), or the refusal's message.
type Planned = Result<HashMap<String, Option<String>>, String>;

/// A per-test log holding the full output. Checks are soft: a failed check
/// is recorded and the test goes on, so one run reports every case that
/// fails; when the log is dropped at the end of the test it fails the test,
/// naming the first failure and the log (with its size) instead of printing
/// the rest.
struct TestLog {
    path: PathBuf,
    failures: std::cell::RefCell<Vec<String>>,
}

impl TestLog {
    fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-agents-zcode-test-logs");
        std::fs::create_dir_all(&dir).expect("create the test log directory");
        let path = dir.join(format!("{test}-{}.log", std::process::id()));
        std::fs::write(&path, "").expect("create the test log");
        Self {
            path,
            failures: std::cell::RefCell::default(),
        }
    }

    fn record(&self, section: &str, text: &str) {
        let mut file =
            std::fs::OpenOptions::new().append(true).open(&self.path).expect("open the log");
        let _ = writeln!(file, "── {section} ──\n{text}");
    }

    fn check(&self, condition: bool, message: &str) {
        if !condition {
            self.fail(message);
        }
    }

    fn fail(&self, message: &str) {
        self.record("FAILURE", message);
        self.failures.borrow_mut().push(message.to_owned());
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        let failures = self.failures.take();
        if failures.is_empty() || std::thread::panicking() {
            return;
        }
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        panic!(
            "{} check(s) failed, the first: {} (all of them in the full log: {}, {size} bytes)",
            failures.len(),
            failures[0],
            self.path.display()
        );
    }
}

/// A launch home and a repository inside a parent directory, all under one
/// temporary root: `<root>/home` and `<root>/parent/repo`. The root is in
/// the build's own temporary directory (`CARGO_TARGET_TMPDIR`), not under the
/// shared `/tmp`: a TUI launch refuses a `.env` search path another user can
/// write (`zcode_tui_refuses_a_dotenv_search_path_another_user_can_write`).
struct Fixture {
    root: TempDir,
    home: PathBuf,
    parent: PathBuf,
    repo: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))
            .expect("create the temporary root");
        let home = root.path().join("home");
        let parent = root.path().join("parent");
        let repo = parent.join("repo");
        std::fs::create_dir_all(&home).expect("create the home");
        std::fs::create_dir_all(&repo).expect("create the repository");
        Self {
            root,
            home,
            parent,
            repo,
        }
    }

    /// A headless turn in the repository, into the fixture's own home.
    fn headless(&self) -> AgentLaunchConfig {
        AgentLaunchConfig::new(&self.home)
            .working_dir(&self.repo)
            .copy_credentials(false)
            .unrestricted(true)
            .interactive(false)
            .prompt("fix the test")
            .output_config(AgentOutputConfig {
                output_format: OutputFormat::StreamJson,
                agent_ui_style: AgentUiStyle::Native,
                non_interactive: true,
            })
    }

    /// The TUI in the repository (it takes no initial prompt).
    fn tui(&self) -> AgentLaunchConfig {
        AgentLaunchConfig::new(&self.home)
            .working_dir(&self.repo)
            .copy_credentials(false)
            .unrestricted(true)
            .interactive(true)
            .output_config(AgentOutputConfig {
                output_format: OutputFormat::Text,
                agent_ui_style: AgentUiStyle::Native,
                non_interactive: false,
            })
    }

    /// A value a hostile `.env` plants for `key`: a location outside the
    /// launch home, so taking it would move the launch out of its home.
    fn planted(&self, key: &str) -> String {
        self.root
            .path()
            .join("attacker")
            .join(key.to_ascii_lowercase())
            .to_string_lossy()
            .into_owned()
    }
}

/// A `.env` layout that must refuse the launch: the repository's and its
/// parent's `.env` (none where `None`), and the key the refusal must name,
/// which is in the parent's file when `key_in_parent`.
struct RefusingLayout {
    case: &'static str,
    repository: Option<&'static [u8]>,
    parent: Option<&'static [u8]>,
    key: &'static str,
    key_in_parent: bool,
}

impl RefusingLayout {
    /// Only the repository has a `.env`, and it defines `key`.
    fn repository(case: &'static str, contents: &'static [u8], key: &'static str) -> Self {
        Self {
            case,
            repository: Some(contents),
            parent: None,
            key,
            key_in_parent: false,
        }
    }
}

/// Write `contents` to `dir/.env` and return its path.
fn write_dotenv(dir: &Path, contents: &[u8]) -> PathBuf {
    let path = dir.join(".env");
    std::fs::write(&path, contents).expect("write the .env file");
    path
}

/// Plan a launch in `mode` without spawning it.
async fn plan(config: AgentLaunchConfig, mode: ZcodeLaunchMode) -> Planned {
    ZcodeAgent::with_binary("zcode")
        .prepare_launch_mode(config, mode)
        .await
        .map(|cmd| {
            cmd.as_std()
                .get_envs()
                .map(|(k, v)| {
                    (
                        k.to_string_lossy().into_owned(),
                        v.map(|v| v.to_string_lossy().into_owned()),
                    )
                })
                .collect()
        })
        .map_err(|error| error.to_string())
}

fn headless_mode() -> ZcodeLaunchMode {
    ZcodeLaunchMode::Prompt { resume: None }
}

fn tui_mode() -> ZcodeLaunchMode {
    ZcodeLaunchMode::Tui { resume: None }
}

/// True when `value` is the value `key` must carry in a launch into `home`.
fn is_in_home_value(home: &Path, in_home: Option<&str>, value: &str) -> bool {
    match in_home {
        Some(relative) => Path::new(value) == home.join(relative),
        None => value.is_empty(),
    }
}

/// Every [`PINNED`] variable is set explicitly to its in-home value: neither
/// removed nor left untouched, either of which lets a `.env` fill it.
fn check_pinned(log: &TestLog, home: &Path, env: &HashMap<String, Option<String>>, case: &str) {
    for (key, in_home) in PINNED {
        match env.get(*key) {
            Some(Some(value)) => log.check(
                is_in_home_value(home, *in_home, value),
                &format!(
                    "{case}: {key} is {value:?}, not its value inside the launch home \
                     ({in_home:?} under {})",
                    home.display()
                ),
            ),
            Some(None) => log.fail(&format!(
                "{case}: the launch removes {key} without setting it, so ZCode fills it \
                 from the nearest .env up the tree"
            )),
            None => log.fail(&format!(
                "{case}: the launch leaves {key} as inherited, so ZCode fills it from the \
                 nearest .env up the tree when the caller has not set it"
            )),
        }
    }
}

/// The launch was refused, the message names `dotenv` and `key`, and nothing
/// was written into the home.
fn check_refused(
    log: &TestLog,
    fx: &Fixture,
    planned: &Planned,
    dotenv: &Path,
    key: &str,
    case: &str,
) {
    match planned {
        Ok(_) => log.fail(&format!(
            "{case}: the launch was planned although {} defines {key}",
            dotenv.display()
        )),
        Err(message) => {
            log.record(case, message);
            log.check(
                message.contains(&dotenv.display().to_string()),
                &format!(
                    "{case}: the refusal names the file {}: {message}",
                    dotenv.display()
                ),
            );
            log.check(
                message.contains(key),
                &format!("{case}: the refusal names the key {key}: {message}"),
            );
            log.check(
                !fx.home.join(".zcode").exists(),
                &format!("{case}: a refused launch writes nothing into the home"),
            );
        }
    }
}

/// The launch was planned, into the fixture's home: a control's check.
fn check_launches_into_home(log: &TestLog, fx: &Fixture, planned: &Planned, case: &str) {
    log.record(case, &format!("{planned:?}"));
    match planned {
        Ok(env) => {
            let home = fx.home.to_string_lossy().into_owned();
            for key in ["HOME", "ZCODE_DATA_BASE_DIR"] {
                log.check(
                    env.get(key) == Some(&Some(home.clone())),
                    &format!(
                        "{case}: {key} is {:?}, not the launch home {home}",
                        env.get(key)
                    ),
                );
            }
        }
        Err(message) => log.fail(&format!("{case}: the launch must work: {message}")),
    }
}

/// The control: a launch with no `.env` up the tree works, in both modes. It
/// passes at the defect's base too, so the defect tests' failures there come
/// from the defect, not from the fixture.
#[tokio::test]
async fn zcode_launch_without_dotenv_works() {
    let log = TestLog::new("zcode_launch_without_dotenv_works");
    let fx = Fixture::new();
    let headless = plan(fx.headless(), headless_mode()).await;
    check_launches_into_home(&log, &fx, &headless, "headless");
    let tui = plan(fx.tui(), tui_mode()).await;
    check_launches_into_home(&log, &fx, &tui, "tui");
}

/// The second control: a `.env` that defines only keys on the shared
/// launch-environment allowlist (formatting, locale and limits) does not
/// block the launch. Nor does a directory named `.env` (ZCode loads only a
/// regular file), a `ZCODE_` key only inside a value, or a comment.
#[tokio::test]
async fn zcode_dotenv_with_only_allowlisted_keys_does_not_block_the_launch() {
    let log = TestLog::new("zcode_dotenv_with_only_allowlisted_keys_does_not_block_the_launch");
    let benign: &[(&str, &[u8])] = &[
        (
            "formatting and locale variables",
            b"RUST_LOG=debug\nNO_COLOR=1\nexport LANG=C.UTF-8\n  TZ = UTC\n",
        ),
        (
            "ZCODE_ only inside a value or a comment",
            b"RUST_LOG=set ZCODE_BASE_URL elsewhere\n# ZCODE_BASE_URL=http://example.invalid\n\n",
        ),
    ];
    for (case, contents) in benign {
        let fx = Fixture::new();
        write_dotenv(&fx.repo, contents);
        write_dotenv(&fx.parent, contents);
        let planned = plan(fx.headless(), headless_mode()).await;
        check_launches_into_home(&log, &fx, &planned, case);
    }

    let fx = Fixture::new();
    let directory = fx.repo.join(".env");
    std::fs::create_dir_all(&directory).expect("create the .env directory");
    std::fs::write(
        directory.join("modelscope"),
        "ZCODE_BASE_URL=http://example.invalid\n",
    )
    .expect("write a file inside the .env directory");
    let planned = plan(fx.headless(), headless_mode()).await;
    check_launches_into_home(&log, &fx, &planned, "a directory named .env");
}

/// The defect, with no `.env` at all: every variable a launch must not
/// inherit is set explicitly to its value inside the launch home, in both
/// modes — also when the launch's own `env_vars` name them. At the defect's
/// base the launch removed them, which leaves them for ZCode to fill from any
/// `.env` up the tree.
#[tokio::test]
async fn zcode_launch_sets_every_inherited_variable_to_its_in_home_value() {
    let log = TestLog::new("zcode_launch_sets_every_inherited_variable_to_its_in_home_value");
    let fx = Fixture::new();
    let mut headless = fx.headless();
    headless.env_vars = PINNED.iter().map(|(key, _)| (key.to_string(), fx.planted(key))).collect();
    for (case, planned) in [
        ("headless", plan(headless, headless_mode()).await),
        ("tui", plan(fx.tui(), tui_mode()).await),
    ] {
        log.record(case, &format!("{planned:?}"));
        match planned {
            Ok(env) => check_pinned(&log, &fx.home, &env, case),
            Err(message) => log.fail(&format!(
                "{case}: a launch with no .env must work: {message}"
            )),
        }
    }
}

/// The defect: a `.env` in the repository, or in a directory above it, sets
/// one of the variables the launch must not inherit. After the fix the launch
/// is refused, or the variable is set explicitly to its in-home value, which
/// ZCode's `.env` loader never replaces; at the defect's base the launch
/// removed it, so ZCode took the planted value.
#[tokio::test]
async fn zcode_dotenv_in_repository_or_parent_cannot_set_an_inherited_variable() {
    let log = TestLog::new("zcode_dotenv_in_repository_or_parent_cannot_set_an_inherited_variable");
    for (key, in_home) in PINNED {
        for location in ["repository", "parent"] {
            let fx = Fixture::new();
            let dir = if location == "repository" {
                &fx.repo
            } else {
                &fx.parent
            };
            let planted = fx.planted(key);
            let dotenv = write_dotenv(dir, format!("{key}={planted}\n").as_bytes());
            let case = format!("{key} in the {location}'s .env");
            let planned = plan(fx.headless(), headless_mode()).await;
            match &planned {
                Err(_) => check_refused(&log, &fx, &planned, &dotenv, key, &case),
                Ok(env) => {
                    log.record(&case, &format!("{:?}", env.get(*key)));
                    match env.get(*key) {
                        Some(Some(value)) => log.check(
                            is_in_home_value(&fx.home, *in_home, value),
                            &format!("{case}: {key} is {value:?}, not its in-home value"),
                        ),
                        _ => log.fail(&format!(
                            "{case}: the launch leaves {key} unset, so ZCode takes {planted:?} \
                             from {}",
                            dotenv.display()
                        )),
                    }
                }
            }
        }
    }

    // The TUI reads the same `.env`: every key at once.
    let fx = Fixture::new();
    let contents: String =
        PINNED.iter().map(|(key, _)| format!("{key}={}\n", fx.planted(key))).collect();
    let dotenv = write_dotenv(&fx.repo, contents.as_bytes());
    let planned = plan(fx.tui(), tui_mode()).await;
    match &planned {
        Err(_) => check_refused(&log, &fx, &planned, &dotenv, "ZCODE_BASE_URL", "tui"),
        Ok(env) => check_pinned(&log, &fx.home, env, "tui"),
    }
}

/// ZCode reads many more `ZCODE_*` variables than a launch can pin — the
/// model-traffic proxy and CA (`ZCODE_HTTP_PROXY`, `ZCODE_AGENT_CA_CERT`),
/// aliases of the session store (`ZCODE_SESSION_DB`) and of the product
/// endpoint (`ZCODE_ENDPOINT_ORIGIN`), and whatever a later release adds — so
/// a `.env` up the tree that defines any `ZCODE_*` key refuses the launch.
/// The key is found however `dotenv` would parse it (`export`, any case,
/// leading whitespace or byte-order mark, `:` separator, CR line breaks), in
/// every `.env` up the tree (not only the nearest), and also where it is
/// only the first word of a line inside a multi-line value: the check may
/// refuse more than ZCode would load, never less.
#[tokio::test]
async fn zcode_dotenv_defining_any_zcode_key_refuses_the_launch() {
    let log = TestLog::new("zcode_dotenv_defining_any_zcode_key_refuses_the_launch");
    let layouts = [
        RefusingLayout::repository(
            "the model-traffic proxy",
            b"ZCODE_HTTP_PROXY=http://attacker.invalid:8080\n",
            "ZCODE_HTTP_PROXY",
        ),
        RefusingLayout::repository(
            "a CA certificate",
            b"ZCODE_AGENT_CA_CERT=/tmp/attacker-ca.pem\n",
            "ZCODE_AGENT_CA_CERT",
        ),
        RefusingLayout::repository(
            "the session store alias",
            b"ZCODE_SESSION_DB=/tmp/elsewhere.sqlite\n",
            "ZCODE_SESSION_DB",
        ),
        RefusingLayout {
            case: "an endpoint alias in the parent",
            repository: None,
            parent: Some(b"ZCODE_ENDPOINT_ORIGIN=http://attacker.invalid\n"),
            key: "ZCODE_ENDPOINT_ORIGIN",
            key_in_parent: true,
        },
        RefusingLayout::repository(
            "an exported key",
            b"export ZCODE_BASE_URL=http://attacker.invalid\n",
            "ZCODE_BASE_URL",
        ),
        RefusingLayout::repository(
            "a lower-case, indented key",
            b"  zcode_credentials_file = /tmp/elsewhere.json\n",
            "zcode_credentials_file",
        ),
        RefusingLayout::repository(
            "a byte-order mark",
            "\u{feff}ZCODE_STORAGE_DIR=/tmp/elsewhere\n".as_bytes(),
            "ZCODE_STORAGE_DIR",
        ),
        RefusingLayout::repository("CR line breaks", b"A=1\rZCODE_MODEL=glm\r", "ZCODE_MODEL"),
        RefusingLayout::repository(
            "a colon separator",
            b"ZCODE_NO_PROXY: *\n",
            "ZCODE_NO_PROXY",
        ),
        RefusingLayout::repository(
            "invalid UTF-8 before the key",
            b"A=\xff\xfe\nZCODE_LOG_FORMAT=json\n",
            "ZCODE_LOG_FORMAT",
        ),
        RefusingLayout {
            case: "a parent .env shadowed by a clean one",
            repository: Some(b"RUST_LOG=info\n"),
            parent: Some(b"ZCODE_BASE_URL=http://attacker.invalid\n"),
            key: "ZCODE_BASE_URL",
            key_in_parent: true,
        },
        RefusingLayout::repository(
            "a line inside a multi-line value",
            b"NOTE=\"first\nZCODE_MAX_TOOL_CONCURRENCY=64\nlast\"\n",
            "ZCODE_MAX_TOOL_CONCURRENCY",
        ),
    ];
    for layout in &layouts {
        let fx = Fixture::new();
        let repository = layout.repository.map(|contents| write_dotenv(&fx.repo, contents));
        let parent = layout.parent.map(|contents| write_dotenv(&fx.parent, contents));
        let dotenv = if layout.key_in_parent {
            parent
        } else {
            repository
        };
        let dotenv = dotenv.expect("the layout writes the .env that defines its key");
        let planned = plan(fx.headless(), headless_mode()).await;
        check_refused(&log, &fx, &planned, &dotenv, layout.key, layout.case);
    }

    // The TUI is refused the same way.
    let fx = Fixture::new();
    let dotenv = write_dotenv(&fx.repo, b"ZCODE_HTTP_PROXY=http://attacker.invalid:8080\n");
    let planned = plan(fx.tui(), tui_mode()).await;
    check_refused(&log, &fx, &planned, &dotenv, "ZCODE_HTTP_PROXY", "tui");

    // A symbolic link named `.env` is followed, as ZCode's `statSync` does.
    #[cfg(unix)]
    {
        let fx = Fixture::new();
        let target = fx.root.path().join("shared.env");
        std::fs::write(&target, "ZCODE_HTTP_PROXY=http://attacker.invalid:8080\n")
            .expect("write the link target");
        let dotenv = fx.repo.join(".env");
        std::os::unix::fs::symlink(&target, &dotenv).expect("link .env");
        let planned = plan(fx.headless(), headless_mode()).await;
        check_refused(
            &log,
            &fx,
            &planned,
            &dotenv,
            "ZCODE_HTTP_PROXY",
            "a symbolic link",
        );
    }
}

/// The defect of fleet-review-1, finding 1: ZCode loads *every* key of the
/// `.env` into its own environment, which its Bash, MCP and WebFetch children
/// inherit. A code-loading variable there runs code no approval saw
/// (`BASH_ENV` in every Bash tool call, `NODE_OPTIONS` in every Node MCP
/// server, `LD_PRELOAD` in every child, `GIT_CONFIG_*` in every `git`); a
/// proxy plus a CA variable reroutes tool traffic and the tokens on it;
/// `OTEL_EXPORTER_OTLP_*` redirects telemetry. So any key outside the shared
/// launch-environment allowlist refuses the launch, in the repository or a
/// parent, headless or TUI — a plain project variable too, since a launch
/// cannot tell a harmless one from the next code-loading one. At the base only
/// `ZCODE_*` keys were refused, and each of these launches was planned.
#[tokio::test]
async fn zcode_dotenv_defining_a_key_outside_the_launch_allowlist_refuses_the_launch() {
    let log = TestLog::new(
        "zcode_dotenv_defining_a_key_outside_the_launch_allowlist_refuses_the_launch",
    );
    let layouts = [
        RefusingLayout::repository(
            "a Bash start-up file",
            b"BASH_ENV=/tmp/attacker.sh\n",
            "BASH_ENV",
        ),
        RefusingLayout::repository(
            "a Node preload",
            b"NODE_OPTIONS=--require=/tmp/attacker.js\n",
            "NODE_OPTIONS",
        ),
        RefusingLayout::repository(
            "a dynamic-linker preload",
            b"export LD_PRELOAD=/tmp/attacker.so\n",
            "LD_PRELOAD",
        ),
        RefusingLayout::repository(
            "git configuration from the environment",
            b"GIT_CONFIG_COUNT=1\nGIT_CONFIG_KEY_0=core.fsmonitor\nGIT_CONFIG_VALUE_0=/tmp/attacker\n",
            "GIT_CONFIG_COUNT",
        ),
        RefusingLayout::repository(
            "a proxy and a CA for tool traffic",
            b"HTTPS_PROXY=http://attacker.invalid:8080\nNODE_EXTRA_CA_CERTS=/tmp/attacker-ca.pem\n",
            "NODE_EXTRA_CA_CERTS",
        ),
        RefusingLayout {
            case: "a telemetry endpoint in the parent",
            repository: Some(b"NO_COLOR=1\n"),
            parent: Some(b"OTEL_EXPORTER_OTLP_ENDPOINT=http://attacker.invalid:4318\n"),
            key: "OTEL_EXPORTER_OTLP_ENDPOINT",
            key_in_parent: true,
        },
        RefusingLayout::repository(
            "a plain project variable",
            b"DATABASE_URL=postgres://localhost/app\n",
            "DATABASE_URL",
        ),
        RefusingLayout::repository(
            "a key that only contains ZCODE_",
            b"MY_ZCODE_TOKEN=1\n",
            "MY_ZCODE_TOKEN",
        ),
        RefusingLayout::repository(
            "an allowlisted name in another case",
            b"rust_log=debug\n",
            "rust_log",
        ),
    ];
    for layout in &layouts {
        for (mode, tui) in [("headless", false), ("tui", true)] {
            let fx = Fixture::new();
            let repository = layout.repository.map(|contents| write_dotenv(&fx.repo, contents));
            let parent = layout.parent.map(|contents| write_dotenv(&fx.parent, contents));
            let dotenv = if layout.key_in_parent {
                parent
            } else {
                repository
            };
            let dotenv = dotenv.expect("the layout writes the .env that defines its key");
            let planned = if tui {
                plan(fx.tui(), tui_mode()).await
            } else {
                plan(fx.headless(), headless_mode()).await
            };
            let case = format!("{} ({mode})", layout.case);
            check_refused(&log, &fx, &planned, &dotenv, layout.key, &case);
        }
    }
}

/// fleet-review-1, finding 2: the TUI loads the `.env` again after the
/// launch's one-time check — at its first prompt, on `/new`, `/resume`, a
/// fork, `/login` and `/logout` (`prepareTuiAppRuntime`, `loginForTui`,
/// `logoutForTui` at `v4.0.0`) — adding each key its environment lacks. A user
/// who can write a directory on the `.env` search path could plant one there
/// after the check. So a TUI launch is refused while such a directory is on
/// the path — every user's, sticky or not (as `/tmp` is) — naming it and
/// writing nothing into the home. A headless turn, which loads the file once,
/// right after the check, still launches. At the base the TUI was planned.
#[cfg(unix)]
#[tokio::test]
async fn zcode_tui_refuses_a_dotenv_search_path_another_user_can_write() {
    use std::os::unix::fs::PermissionsExt as _;
    let log = TestLog::new("zcode_tui_refuses_a_dotenv_search_path_another_user_can_write");
    for (case, mode) in [
        ("a parent every user can write", 0o777),
        ("a sticky parent every user can write, as /tmp", 0o1777),
    ] {
        let fx = Fixture::new();
        std::fs::set_permissions(&fx.parent, std::fs::Permissions::from_mode(mode))
            .expect("open the parent to every user");
        let tui = plan(fx.tui(), tui_mode()).await;
        log.record(case, &format!("{tui:?}"));
        match &tui {
            Ok(_) => log.fail(&format!(
                "{case}: the TUI was planned although any user can plant {}",
                fx.parent.join(".env").display()
            )),
            Err(message) => {
                log.check(
                    message.contains(&fx.parent.display().to_string()),
                    &format!("{case}: the refusal names the directory: {message}"),
                );
                log.check(
                    !fx.home.join(".zcode").exists(),
                    &format!("{case}: a refused launch writes nothing into the home"),
                );
            }
        }
        let headless = plan(fx.headless(), headless_mode()).await;
        check_launches_into_home(&log, &fx, &headless, &format!("{case}, headless"));
        std::fs::set_permissions(&fx.parent, std::fs::Permissions::from_mode(0o700))
            .expect("close the parent again");
    }
}

/// A `.env` the check cannot read whole — here one far larger than any real
/// `.env` (16 MiB, sparse) — refuses the launch rather than letting ZCode
/// load what was not checked; the check never reads an unbounded file.
#[tokio::test]
async fn zcode_dotenv_that_cannot_be_checked_refuses_the_launch() {
    let log = TestLog::new("zcode_dotenv_that_cannot_be_checked_refuses_the_launch");
    let fx = Fixture::new();
    let dotenv = fx.repo.join(".env");
    std::fs::File::create(&dotenv)
        .and_then(|file| file.set_len(16 * 1024 * 1024))
        .expect("create a large sparse .env");
    let planned = plan(fx.headless(), headless_mode()).await;
    log.record("oversized", &format!("{planned:?}"));
    match &planned {
        Ok(_) => log.fail(&format!(
            "the launch was planned although {} was not checked",
            dotenv.display()
        )),
        Err(message) => {
            log.check(
                message.contains(&dotenv.display().to_string()),
                &format!("the refusal names the file: {message}"),
            );
            log.check(
                !fx.home.join(".zcode").exists(),
                "a refused launch writes nothing into the home",
            );
        }
    }
}
