// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Library entry points for cloud-worker to keep the binary thin.

use ah_logging::{CliLogLevel, CliLoggingArgs};
use cloud_automation_core::{
    AutomationEvent, BackendKind, DriverEvent, LaunchRequest, LoginSelector, PlaywrightConfig,
    SessionOutcome, launch_playwright, load_named_profile,
};
use cloud_providers::{ProviderEvent, ProviderParams, ProviderRegistry};
use serde::Serialize;
use serde_json::{Value, json};
use std::env;
use std::io::{self, Write};
use std::path::PathBuf;
use tracing::error;

#[derive(Debug, Clone)]
pub struct WorkerConfig {
    pub origin: String,
    pub provider: Option<String>,
    pub profile: Option<String>,
    pub workspace: Option<String>,
    pub instructions: Option<String>,
    pub task_id: Option<String>,
    pub headless: bool,
    pub mock_driver: bool,
}

impl Default for WorkerConfig {
    fn default() -> Self {
        Self {
            origin: "https://chatgpt.com".into(),
            provider: None,
            profile: None,
            workspace: None,
            instructions: None,
            task_id: None,
            headless: true,
            mock_driver: false,
        }
    }
}

#[derive(Debug, Serialize)]
struct Envelope {
    ts: i64,
    #[serde(flatten)]
    event: EventPayload,
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
enum EventPayload {
    Automation(Value),
    Provider(ProviderEvent),
}

/// Runs the worker with the process's command line.
///
/// Logging is set up first, through `ah_logging`, so that every record passes
/// its credential-scrubbing writer (specs/Logging-Guidelines.md §
/// "Implementation Requirements"). The worker's own flags are read by hand, so
/// the `--log-*` flags are split off before [`parse_args`] sees the rest.
// Allow eprintln! for the one error that has no logger to go to.
#[allow(clippy::disallowed_methods)]
pub fn run_cli() {
    let (logging, args) = match CliLoggingArgs::split_from(env::args()) {
        Ok(split) => split,
        Err(err) => err.exit(),
    };
    let _logging_guard =
        match logging.init_with_default_level("cloud-worker", false, CliLogLevel::Info) {
            Ok(guard) => guard,
            Err(err) => {
                eprintln!("cloud-worker: cannot initialise logging: {err:#}");
                std::process::exit(1);
            }
        };
    let cfg = parse_args(args);
    if let Err(err) = run_and_stream(cfg, io::stdout()) {
        error!("worker failed: {err}");
        // `exit` skips the guard's drop, which would flush a file log.
        ah_logging::flush_before_exit();
        std::process::exit(1);
    }
}

pub fn parse_args<I>(args: I) -> WorkerConfig
where
    I: IntoIterator<Item = String>,
{
    let mut cfg = WorkerConfig::default();
    let mut args = args.into_iter().skip(1).peekable();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--origin" => cfg.origin = args.next().unwrap_or(cfg.origin),
            "--provider" => cfg.provider = args.next(),
            "--profile" => cfg.profile = args.next(),
            "--workspace" => cfg.workspace = args.next(),
            "--instructions" => cfg.instructions = args.next(),
            "--task-id" | "--taskId" => cfg.task_id = args.next(),
            "--headful" | "--headed" => cfg.headless = false,
            "--headless" => cfg.headless = true,
            "--mock-driver" => cfg.mock_driver = true,
            _ => {}
        }
    }
    cfg
}

pub fn run_and_stream<W: Write>(
    cfg: WorkerConfig,
    mut writer: W,
) -> Result<(), Box<dyn std::error::Error>> {
    let selector = LoginSelector::new(&cfg.origin, None)?;
    let registry = ProviderRegistry::with_defaults();

    let adapter = match &cfg.provider {
        Some(id) => registry
            .get(id)
            .or_else(|| registry.detect_one(&selector))
            .ok_or_else(|| format!("no adapter found for provider {}", id))?,
        None => registry
            .detect_one(&selector)
            .ok_or_else(|| format!("no adapter matched origin {}", cfg.origin))?,
    };

    let profile = load_named_profile(cfg.profile.as_deref())?;

    let params = ProviderParams {
        workspace: cfg.workspace.clone(),
        instructions: cfg.instructions.clone(),
        task_id: cfg.task_id.clone(),
        extra: None,
    };
    let provider_cfg = adapter.driver_config(&params);

    let pw_config = if cfg.mock_driver {
        mock_playwright_config(provider_cfg.payload.clone(), cfg.headless)
    } else {
        let mut config = PlaywrightConfig::bundled_driver();
        config.headless = cfg.headless;
        config.driver_payload = Some(provider_cfg.payload.clone());
        config.parse_driver_events = true;
        config
    };

    let request = LaunchRequest {
        selector,
        profile,
        start_url: provider_cfg.start_url,
        headless: cfg.headless,
    };

    let session = launch_playwright(pw_config, request)?;
    while let Ok(event) = session.events().recv() {
        if let Some(pev) = maybe_provider_event(&adapter, &event) {
            write_envelope(&mut writer, EventPayload::Provider(pev))?;
        }

        let automation_json = automation_event_to_json(&event);
        write_envelope(&mut writer, EventPayload::Automation(automation_json))?;

        if matches!(event, AutomationEvent::Completed { .. }) {
            break;
        }
    }

    match session.wait()? {
        SessionOutcome::Success { .. } => Ok(()),
        SessionOutcome::Failure { exit_code, message } => {
            Err(format!("session failed (exit={exit_code:?}, message={message:?})").into())
        }
    }
}

fn maybe_provider_event(
    adapter: &std::sync::Arc<dyn cloud_providers::CloudProviderAdapter>,
    event: &AutomationEvent,
) -> Option<ProviderEvent> {
    match event {
        AutomationEvent::DriverEvent(driver_evt) => adapter.map_driver_event(driver_evt),
        AutomationEvent::Console { line, .. } => {
            line.strip_prefix(adapter.id()).map(|stripped| ProviderEvent::Stream {
                provider: adapter.id().to_string(),
                task_id: None,
                token: stripped.trim().to_string(),
            })
        }
        _ => None,
    }
}

fn write_envelope<W: Write>(mut writer: W, event: EventPayload) -> Result<(), io::Error> {
    let envelope = Envelope {
        ts: chrono::Utc::now().timestamp_millis(),
        event,
    };
    let line = serde_json::to_string(&envelope).expect("serialize envelope");
    writer.write_all(line.as_bytes())?;
    writer.write_all(b"\n")?;
    writer.flush()?;
    Ok(())
}

fn automation_event_to_json(event: &AutomationEvent) -> Value {
    match event {
        AutomationEvent::Started {
            backend,
            profile,
            headless,
        } => json!({
            "kind": "started",
            "backend": match backend { BackendKind::Playwright => "playwright" },
            "profile": profile,
            "headless": headless,
        }),
        AutomationEvent::AuthStateLoaded(state) => json!({
            "kind": "auth-state-loaded",
            "state": state,
        }),
        AutomationEvent::AuthStatePersisted { path } => json!({
            "kind": "auth-state-persisted",
            "path": path,
        }),
        AutomationEvent::Navigation { url } => json!({
            "kind": "navigation",
            "url": url,
        }),
        AutomationEvent::Console { stream, line } => json!({
            "kind": "console",
            "stream": match stream {
                cloud_automation_core::ConsoleStream::Stdout => "stdout",
                cloud_automation_core::ConsoleStream::Stderr => "stderr",
            },
            "line": line,
        }),
        AutomationEvent::DriverEvent(driver_evt) => driver_event_to_json(driver_evt),
        AutomationEvent::Completed { outcome } => json!({
            "kind": "completed",
            "outcome": match outcome {
                SessionOutcome::Success { exit_code } => json!({"status":"success","exitCode": exit_code}),
                SessionOutcome::Failure { exit_code, message } => json!({"status":"failure","exitCode": exit_code, "message": message}),
            },
        }),
    }
}

fn driver_event_to_json(evt: &DriverEvent) -> Value {
    match evt {
        DriverEvent::Started { browser, headless } => json!({
            "kind": "driver-started",
            "browser": browser,
            "headless": headless,
        }),
        DriverEvent::Navigation { url } => json!({
            "kind": "driver-nav",
            "url": url,
        }),
        DriverEvent::Console { stream, line } => json!({
            "kind": "driver-console",
            "stream": stream,
            "line": line,
        }),
        DriverEvent::Done { ok, exit_code } => json!({
            "kind": "driver-done",
            "ok": ok,
            "exitCode": exit_code,
        }),
        DriverEvent::Custom(value) => {
            let mut obj = serde_json::Map::new();
            obj.insert("kind".into(), Value::String("driver-custom".into()));
            obj.insert("value".into(), value.clone());
            Value::Object(obj)
        }
    }
}

/// Returns the platform-appropriate Python command name.
/// On Windows the `python3` alias is not available; use `python` instead.
fn python_cmd() -> PathBuf {
    if cfg!(windows) {
        PathBuf::from("python")
    } else {
        PathBuf::from("python3")
    }
}

fn mock_playwright_config(payload: Value, headless: bool) -> PlaywrightConfig {
    let script = r#"
import json, sys
payload = json.loads(sys.stdin.read() or "{}")
provider = payload.get("provider", "mock")
task_id = payload.get("taskId", "mock-task")
workspace = payload.get("workspace")
print(json.dumps({"type":"started","browser":"mock","headless":True,"payloadPresent":True}))
print(json.dumps({"type":"nav","url": payload.get("startUrl", "about:blank")}))
print(json.dumps({"type":"provider","provider":provider,"stage":"received","taskId":task_id,"workspace":workspace,"message":"task payload accepted (python mock)"}))
print(json.dumps({"type":"stream","provider":provider,"taskId":task_id,"token":"processing"}))
print(json.dumps({"type":"result","provider":provider,"taskId":task_id,"ok":True,"workspace":workspace,"result":{"message": payload.get("instructions","completed")}}))
print(json.dumps({"type":"done","ok":True,"exitCode":0}))
"#;

    PlaywrightConfig {
        command: python_cmd(),
        override_args: Some(vec!["-c".into(), script.into()]),
        driver_payload: Some(payload),
        headless,
        parse_driver_events: true,
        ..PlaywrightConfig::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_browser_profiles::{
        ENV_BASE_DIR, ENV_DEFAULT_PROFILE, LoginExpectation, METADATA_FILE_NAME, ProfileMetadata,
    };
    use chrono::Utc;
    use std::fs::File;
    use std::io::Write;
    use std::path::PathBuf;
    use tempfile::TempDir;

    fn write_log(test_name: &str) -> PathBuf {
        let timestamp = Utc::now().timestamp_nanos_opt().expect("timestamp within range");
        let path = std::env::temp_dir().join(format!("cloud-worker-{test_name}-{timestamp}.log"));
        let mut file = File::create(&path).expect("log file");
        writeln!(file, "test:{test_name} timestamp:{timestamp}").expect("write log");
        path
    }

    #[test]
    fn worker_emits_provider_events_in_mock_mode() {
        let _log_path = write_log("worker_emits_provider_events_in_mock_mode");
        let temp = TempDir::new().expect("temp dir");

        let profiles_dir = temp.path().join("profiles");
        let default_dir = profiles_dir.join("default");
        std::fs::create_dir_all(&default_dir).expect("profile dir");
        let metadata = ProfileMetadata {
            schema_version: 1,
            profile_name: "default".into(),
            description: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            created_by: vec!["cloud-worker-tests".into()],
            login_expectations: vec![LoginExpectation {
                origins: vec!["https://chatgpt.com".into()],
                username: Some("alice@example.com".into()),
            }],
            ..ProfileMetadata::default()
        };
        let metadata_path = default_dir.join(METADATA_FILE_NAME);
        std::fs::write(
            &metadata_path,
            serde_json::to_vec_pretty(&metadata).unwrap(),
        )
        .expect("write metadata");

        std::env::set_var(ENV_BASE_DIR, profiles_dir.as_os_str());
        std::env::set_var(ENV_DEFAULT_PROFILE, "default");

        let cfg = WorkerConfig {
            origin: "https://chatgpt.com".into(),
            provider: Some("cloud-codex".into()),
            workspace: Some("ws".into()),
            instructions: Some("write code".into()),
            mock_driver: true,
            ..WorkerConfig::default()
        };

        let mut buffer: Vec<u8> = Vec::new();
        run_and_stream(cfg, &mut buffer).expect("worker runs");

        let lines: Vec<Value> = buffer
            .split(|b| *b == b'\n')
            .filter(|line| !line.is_empty())
            .map(|line| serde_json::from_slice(line).expect("json line"))
            .collect();

        let provider_events: Vec<&Value> = lines
            .iter()
            .filter(|v| v.get("type").and_then(|t| t.as_str()) == Some("provider"))
            .collect();
        assert!(!provider_events.is_empty(), "provider events should stream");

        let saw_result = provider_events.iter().any(|v| {
            v.get("event").and_then(|e| e.as_str()).map(|t| t == "result").unwrap_or(false)
        });
        assert!(saw_result, "provider result should stream");
    }
}
