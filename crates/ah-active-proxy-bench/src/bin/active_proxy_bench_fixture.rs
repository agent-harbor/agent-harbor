// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Purpose-built no-op child for the Active Proxy M0 cost harness.
//!
//! This executable is a measurement fixture, not the Active Proxy protocol or
//! a production plugin. The production contract is intentionally deferred to
//! M4 and will run through the shared PluginHost transport from X10.

use std::{
    collections::BTreeSet,
    env, fs,
    io::{self, BufRead, BufReader, BufWriter, Read, Write},
    path::PathBuf,
    thread,
    time::Duration,
};

use serde_json::{Value, json};

const MAX_FIXTURE_LINE_BYTES: usize = 20 * 1024 * 1024;
const DEFAULT_STALL_MILLIS: u64 = 60_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FixtureMode {
    Normal,
    OversizedInitializeResponse,
    HangInitialize,
    StopReadingAfterInitialize,
    HangEvaluate,
    HangCancel,
    HangShutdown,
    HangShutdownExit,
    HangCrashExit,
    RespondImmediatelyToSleep,
    WrongEvaluationDecision,
    WrongEvaluationPayloadBytes,
}

struct FixtureConfig {
    mode: FixtureMode,
    stall: Duration,
    pid_directory: Option<PathBuf>,
}

fn main() {
    if let Err(error) = run() {
        // Standard error is the fixture's bounded diagnostic channel. Keep
        // protocol stdout machine-only even when setup or request parsing
        // fails; there is no useful recovery if the diagnostic write fails.
        let _ = writeln!(
            io::stderr().lock(),
            "active-proxy benchmark fixture failed: {error}"
        );
        std::process::exit(2);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let config = parse_config()?;
    if let Some(directory) = &config.pid_directory {
        fs::create_dir_all(directory)?;
        fs::write(
            directory.join(format!("{}.pid", std::process::id())),
            std::process::id().to_string(),
        )?;
    }
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = BufReader::new(stdin.lock());
    let mut writer = BufWriter::new(stdout.lock());
    let mut initialized = false;
    let mut deferred = BTreeSet::new();

    loop {
        if initialized && config.mode == FixtureMode::StopReadingAfterInitialize {
            stall(&config)?;
        }
        let Some(line) = read_bounded_request_line(&mut reader, MAX_FIXTURE_LINE_BYTES)? else {
            return Ok(());
        };

        let request: Value = serde_json::from_str(&line)?;
        let id = request
            .get("id")
            .and_then(Value::as_u64)
            .ok_or("fixture request omitted its numeric id")?;
        let method = request
            .get("method")
            .and_then(Value::as_str)
            .ok_or("fixture request omitted its method")?;
        let params = request.get("params").cloned().unwrap_or_else(|| json!({}));

        match method {
            "initialize" => {
                initialized = true;
                if config.mode == FixtureMode::HangInitialize {
                    stall(&config)?;
                }
                if config.mode == FixtureMode::OversizedInitializeResponse {
                    // Used only by the harness's defensive-read regression.
                    // Exceed its response cap without depending on a shell or
                    // another platform-specific helper executable.
                    writer.write_all(&vec![b'x'; 1024 * 1024 + 1])?;
                    writer.write_all(b"\n")?;
                    writer.flush()?;
                    continue;
                }
                respond(&mut writer, id, json!({ "protocol": 1 }))?;
            }
            "item/evaluate" if initialized => {
                if config.mode == FixtureMode::HangEvaluate {
                    stall(&config)?;
                }
                if params["defer"].as_bool() == Some(true) {
                    deferred.insert(id);
                    continue;
                }
                let payload =
                    params["payload"].as_str().ok_or("item/evaluate requires a string payload")?;
                let decision = if config.mode == FixtureMode::WrongEvaluationDecision {
                    "modified"
                } else {
                    "unchanged"
                };
                let payload_bytes = if config.mode == FixtureMode::WrongEvaluationPayloadBytes {
                    payload.len().saturating_add(1)
                } else {
                    payload.len()
                };
                respond(
                    &mut writer,
                    id,
                    json!({ "decision": decision, "payloadBytes": payload_bytes }),
                )?;
            }
            "item/cancel" if initialized => {
                if config.mode == FixtureMode::HangCancel {
                    stall(&config)?;
                }
                let request_id =
                    params["requestId"].as_u64().ok_or("item/cancel requires requestId")?;
                if !deferred.remove(&request_id) {
                    respond_error(&mut writer, id, -32_002, "request is not pending")?;
                    continue;
                }
                respond(&mut writer, id, json!({ "cancelledRequestId": request_id }))?;
            }
            "test/sleep" if initialized => {
                let millis = params["millis"].as_u64().ok_or("test/sleep requires millis")?;
                if config.mode != FixtureMode::RespondImmediatelyToSleep {
                    thread::sleep(Duration::from_millis(millis));
                }
                respond(&mut writer, id, json!({ "slept": true }))?;
            }
            "test/crash" if initialized => {
                if config.mode == FixtureMode::HangCrashExit {
                    stall(&config)?;
                }
                writer.flush()?;
                std::process::exit(86);
            }
            "shutdown" if initialized => {
                if config.mode == FixtureMode::HangShutdown {
                    stall(&config)?;
                }
                respond(&mut writer, id, json!({ "accepted": true }))?;
                if config.mode == FixtureMode::HangShutdownExit {
                    stall(&config)?;
                }
                return Ok(());
            }
            _ => respond_error(
                &mut writer,
                id,
                -32_601,
                "method unavailable in current state",
            )?,
        }
    }
}

/// Blocks for the configured stall, then records that this process resumed.
///
/// A harness that enforces its fixture deadlines kills the process while it
/// is still stalled, so no marker is ever written. The acceptance suite
/// asserts that ordering instead of a wall-clock latency: a present marker
/// proves the harness waited out the stall rather than abandoning the stalled
/// operation at its deadline.
fn stall(config: &FixtureConfig) -> io::Result<()> {
    thread::sleep(config.stall);
    if let Some(directory) = &config.pid_directory {
        fs::write(
            directory.join(format!("{}.resumed", std::process::id())),
            std::process::id().to_string(),
        )?;
    }
    Ok(())
}

fn parse_config() -> Result<FixtureConfig, Box<dyn std::error::Error>> {
    parse_config_from(env::args().skip(1))
}

fn parse_config_from(
    arguments: impl IntoIterator<Item = String>,
) -> Result<FixtureConfig, Box<dyn std::error::Error>> {
    let arguments = arguments.into_iter().collect::<Vec<_>>();
    let mut mode = FixtureMode::Normal;
    let mut stall_millis = DEFAULT_STALL_MILLIS;
    let mut pid_directory = None;
    let mut index = 0;
    while index < arguments.len() {
        match arguments[index].as_str() {
            "--oversized-initialize-response" => {
                set_mode(&mut mode, FixtureMode::OversizedInitializeResponse)?;
            }
            "--hang-on-initialize" => set_mode(&mut mode, FixtureMode::HangInitialize)?,
            "--stop-reading-after-initialize" => {
                set_mode(&mut mode, FixtureMode::StopReadingAfterInitialize)?;
            }
            "--hang-on-evaluate" => set_mode(&mut mode, FixtureMode::HangEvaluate)?,
            "--hang-on-cancel" => set_mode(&mut mode, FixtureMode::HangCancel)?,
            "--hang-on-shutdown" => set_mode(&mut mode, FixtureMode::HangShutdown)?,
            "--hang-after-shutdown-response" => {
                set_mode(&mut mode, FixtureMode::HangShutdownExit)?;
            }
            "--hang-on-crash-exit" => set_mode(&mut mode, FixtureMode::HangCrashExit)?,
            "--respond-immediately-to-sleep" => {
                set_mode(&mut mode, FixtureMode::RespondImmediatelyToSleep)?;
            }
            "--wrong-evaluation-decision" => {
                set_mode(&mut mode, FixtureMode::WrongEvaluationDecision)?;
            }
            "--wrong-evaluation-payload-bytes" => {
                set_mode(&mut mode, FixtureMode::WrongEvaluationPayloadBytes)?;
            }
            "--stall-millis" => {
                index = index.checked_add(1).ok_or("fixture argument index overflow")?;
                stall_millis = arguments
                    .get(index)
                    .ok_or("--stall-millis requires a value")?
                    .parse()
                    .map_err(|_| "--stall-millis must be an integer")?;
                if stall_millis == 0 || stall_millis > 120_000 {
                    return Err("--stall-millis must be within 1 and 120000".into());
                }
            }
            "--pid-directory" => {
                index = index.checked_add(1).ok_or("fixture argument index overflow")?;
                pid_directory = Some(PathBuf::from(
                    arguments.get(index).ok_or("--pid-directory requires a value")?,
                ));
            }
            argument => return Err(format!("unknown fixture argument: {argument}").into()),
        }
        index = index.checked_add(1).ok_or("fixture argument index overflow")?;
    }
    Ok(FixtureConfig {
        mode,
        stall: Duration::from_millis(stall_millis),
        pid_directory,
    })
}

fn read_bounded_request_line(
    reader: &mut impl BufRead,
    maximum_bytes: usize,
) -> Result<Option<String>, Box<dyn std::error::Error>> {
    let mut line = String::new();
    // Limit the read itself, not only the post-read validation, so an invalid
    // peer cannot force unbounded line allocation before the size check.
    let read_limit = maximum_bytes.checked_add(1).ok_or("fixture request line limit overflow")?;
    let bytes = reader
        .by_ref()
        .take(u64::try_from(read_limit).map_err(|_| "fixture request limit exceeds u64")?)
        .read_line(&mut line)?;
    if bytes == 0 {
        return Ok(None);
    }
    if bytes > maximum_bytes {
        return Err("fixture request exceeded the 20-MiB line limit".into());
    }
    Ok(Some(line))
}

fn set_mode(
    current: &mut FixtureMode,
    requested: FixtureMode,
) -> Result<(), Box<dyn std::error::Error>> {
    if *current != FixtureMode::Normal {
        return Err("only one fixture failure mode may be selected".into());
    }
    *current = requested;
    Ok(())
}

fn respond(
    writer: &mut impl Write,
    id: u64,
    result: Value,
) -> Result<(), Box<dyn std::error::Error>> {
    serde_json::to_writer(
        &mut *writer,
        &json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result,
        }),
    )?;
    writer.write_all(b"\n")?;
    writer.flush()?;
    Ok(())
}

fn respond_error(
    writer: &mut impl Write,
    id: u64,
    code: i64,
    message: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    serde_json::to_writer(
        &mut *writer,
        &json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": code, "message": message },
        }),
    )?;
    writer.write_all(b"\n")?;
    writer.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{
        fs::File,
        io::{BufReader, Cursor, Write},
        path::PathBuf,
        time::{SystemTime, UNIX_EPOCH},
    };

    use super::{FixtureMode, parse_config_from, read_bounded_request_line};

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn bounded_request_reader_and_configuration_boundaries_are_exact() {
        run_logged("fixture-bounds", |log| {
            let exact = vec![b'x'; 8];
            let line = read_bounded_request_line(
                &mut BufReader::new(Cursor::new(exact.clone())),
                exact.len(),
            )?
            .ok_or("exact-boundary fixture line was treated as EOF")?;
            ensure(line.as_bytes() == exact, "exact request boundary changed")?;

            let oversized = read_bounded_request_line(
                &mut BufReader::new(Cursor::new(vec![b'x'; exact.len() + 1])),
                exact.len(),
            )
            .expect_err("oversized request line was accepted");
            ensure(
                oversized.to_string().contains("exceeded the 20-MiB line limit"),
                "oversized request returned the wrong diagnostic",
            )?;
            ensure(
                read_bounded_request_line(&mut BufReader::new(Cursor::new(Vec::new())), 8)?
                    .is_none(),
                "empty input was not reported as EOF",
            )?;

            for invalid in ["0", "120001"] {
                ensure(
                    parse_config_from(["--stall-millis".to_owned(), invalid.to_owned()]).is_err(),
                    "invalid stall boundary was accepted",
                )?;
            }
            for valid in ["1", "120000"] {
                let config = parse_config_from(["--stall-millis".to_owned(), valid.to_owned()])?;
                ensure(
                    config.stall.as_millis() == valid.parse::<u128>()?,
                    "valid stall boundary changed",
                )?;
            }
            let immediate = parse_config_from(["--respond-immediately-to-sleep".to_owned()])?;
            ensure(
                immediate.mode == FixtureMode::RespondImmediatelyToSleep,
                "immediate sleep-response mode was not selected",
            )?;
            writeln!(log, "exact={} oversized={oversized}", exact.len())?;
            Ok(())
        });
    }

    fn run_logged(name: &str, test: impl FnOnce(&mut File) -> TestResult) {
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-active-proxy-bench");
        std::fs::create_dir_all(&directory).expect("create fixture unit-test log directory");
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let path = directory.join(format!("{name}-{}-{nanos}.log", std::process::id()));
        let mut log = File::options()
            .write(true)
            .create_new(true)
            .open(&path)
            .expect("create unique fixture unit-test log");
        if let Err(error) = test(&mut log) {
            let _ = writeln!(log, "FAILURE: {error:#}");
            let _ = log.flush();
            let bytes = std::fs::metadata(&path).map_or(0, |metadata| metadata.len());
            panic!(
                "Active Proxy fixture unit test failed; full output: {} ({bytes} bytes)",
                path.display()
            );
        }
    }

    fn ensure(condition: bool, message: &'static str) -> TestResult {
        if condition {
            Ok(())
        } else {
            Err(message.into())
        }
    }
}
