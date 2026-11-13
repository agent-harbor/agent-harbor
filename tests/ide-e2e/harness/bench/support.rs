// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![allow(dead_code)]

use ah_process_output::ReliableOutput;
use std::env;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use ide_e2e_harness::ScenarioHarness;
use serde::Serialize;
use serde_json::{Value, json};
use tokio::process::Command;

pub const JSON_BEGIN: &str = "AH_JSON_BEGIN\n";
pub const JSON_END: &str = "\nAH_JSON_END";

#[derive(Debug, Clone, Serialize)]
pub struct BenchConfig {
    pub mode: String,
    pub samples: usize,
    pub warning_budget_ms: Option<f64>,
    pub output_dir: PathBuf,
}

#[derive(Debug, Clone, Serialize)]
pub struct StressConfig {
    pub mode: String,
    pub tasks: usize,
    pub event_rate_per_second: usize,
    pub duration_seconds: u64,
    pub target_frame_rate: usize,
    pub output_dir: PathBuf,
}

#[derive(Debug, Clone, Serialize)]
pub struct BenchPaths {
    pub summary_json: PathBuf,
    pub samples_jsonl: PathBuf,
    pub log_file: PathBuf,
}

#[derive(Debug, Clone, Serialize)]
pub struct EnvMetadata {
    pub os: String,
    pub arch: String,
    pub ci: bool,
    pub rust_profile: Option<String>,
    pub git_sha: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Distribution {
    pub count: usize,
    pub min_ms: f64,
    pub median_ms: f64,
    pub p95_ms: f64,
    pub max_ms: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct WarningOnlyBudget {
    pub metric: String,
    pub budget_ms: Option<f64>,
    pub observed_ms: f64,
    pub status: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct IdleCpuSample {
    pub status: String,
    pub platform: String,
    pub pid: u32,
    pub duration_ms: u64,
    pub process_cpu_percent: Option<f64>,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct EditorBenchSample {
    pub editor: String,
    pub sample_index: usize,
    pub load_to_first_paint_ms: f64,
    pub details: Value,
}

pub fn cold_start_config(editor: &str) -> BenchConfig {
    let full = is_full_bench();
    let samples = env_usize("AH_IDE_BENCH_RUNS")
        .or_else(|| env_usize(&format!("AH_IDE_BENCH_{}_RUNS", editor_env_name(editor))))
        .unwrap_or(if full { 30 } else { 3 });
    BenchConfig {
        mode: if full { "ci".into() } else { "smoke".into() },
        samples: samples.max(1),
        warning_budget_ms: env_f64("AH_IDE_BENCH_WARN_COLD_START_MS"),
        output_dir: bench_output_dir(),
    }
}

pub fn stress_config() -> StressConfig {
    let full = is_full_bench();
    StressConfig {
        mode: if full { "ci".into() } else { "smoke".into() },
        tasks: env_usize("AH_IDE_BENCH_STRESS_TASKS")
            .unwrap_or(if full { 50 } else { 5 })
            .max(1),
        event_rate_per_second: env_usize("AH_IDE_BENCH_STRESS_EVENTS_PER_SECOND")
            .unwrap_or(if full { 100 } else { 10 })
            .max(1),
        duration_seconds: env_u64("AH_IDE_BENCH_STRESS_DURATION_SECS")
            .unwrap_or(if full { 300 } else { 5 })
            .max(1),
        target_frame_rate: env_usize("AH_IDE_BENCH_STRESS_FRAME_RATE").unwrap_or(10).max(1),
        output_dir: bench_output_dir(),
    }
}

pub fn make_paths(output_dir: &Path, name: &str) -> Result<BenchPaths> {
    std::fs::create_dir_all(output_dir)
        .with_context(|| format!("creating benchmark output dir {}", output_dir.display()))?;
    let stamp = unix_millis();
    let pid = std::process::id();
    Ok(BenchPaths {
        summary_json: output_dir.join(format!("{name}-{pid}-{stamp}.json")),
        samples_jsonl: output_dir.join(format!("{name}-{pid}-{stamp}.samples.jsonl")),
        log_file: output_dir.join(format!("{name}-{pid}-{stamp}.log")),
    })
}

pub fn repo_root() -> Result<PathBuf> {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .map(Path::to_path_buf)
        .context("resolving repository root")
}

pub fn fixture_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join(name)
}

pub fn environment_metadata() -> EnvMetadata {
    EnvMetadata {
        os: env::consts::OS.to_string(),
        arch: env::consts::ARCH.to_string(),
        ci: is_ci(),
        rust_profile: env::var("NEXTEST_PROFILE").ok(),
        git_sha: git_sha(),
    }
}

pub fn distribution(values: &[f64]) -> Result<Distribution> {
    if values.is_empty() {
        bail!("cannot summarize an empty benchmark sample set");
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    Ok(Distribution {
        count: sorted.len(),
        min_ms: sorted[0],
        median_ms: percentile_sorted(&sorted, 50.0),
        p95_ms: percentile_sorted(&sorted, 95.0),
        max_ms: *sorted.last().expect("non-empty sample set"),
    })
}

pub fn warning_only_budget(
    metric: &str,
    budget_ms: Option<f64>,
    observed_ms: f64,
) -> WarningOnlyBudget {
    let status = match budget_ms {
        Some(budget) if observed_ms > budget => "warning",
        Some(_) => "ok",
        None => "unconfigured",
    };
    WarningOnlyBudget {
        metric: metric.to_string(),
        budget_ms,
        observed_ms,
        status: status.to_string(),
    }
}

pub fn write_summary<T: Serialize>(path: &Path, summary: &T) -> Result<()> {
    std::fs::write(
        path,
        format!("{}\n", serde_json::to_string_pretty(summary)?),
    )
    .with_context(|| format!("writing benchmark summary {}", path.display()))
}

pub fn append_jsonl<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .with_context(|| format!("opening benchmark sample log {}", path.display()))?;
    writeln!(file, "{}", serde_json::to_string(value)?)
        .with_context(|| format!("writing benchmark sample {}", path.display()))
}

pub fn extract_marked_json(output: &str) -> Result<Value> {
    let normalized = output.replace("\r\n", "\n").replace('\r', "\n");
    let start =
        normalized.find(JSON_BEGIN).context("missing AH_JSON_BEGIN marker")? + JSON_BEGIN.len();
    let end = normalized[start..].find(JSON_END).context("missing AH_JSON_END marker")? + start;
    serde_json::from_str(&normalized[start..end]).context("parsing marked JSON payload")
}

pub async fn run_logged_command(
    mut command: Command,
    timeout_duration: Duration,
    log_path: &Path,
    label: &str,
) -> Result<String> {
    let command_id = unix_millis();
    let stdout_path = command_stream_path(log_path, label, command_id, "stdout");
    let stderr_path = command_stream_path(log_path, label, command_id, "stderr");
    let stdout_file = File::create(&stdout_path)
        .with_context(|| format!("creating command stdout log {}", stdout_path.display()))?;
    let stderr_file = File::create(&stderr_path)
        .with_context(|| format!("creating command stderr log {}", stderr_path.display()))?;
    command.stdout(Stdio::from(stdout_file)).stderr(Stdio::from(stderr_file));

    let mut child = command.spawn().with_context(|| format!("spawning {label}"))?;
    let status = match tokio::time::timeout(timeout_duration, child.wait()).await {
        Ok(status) => status.with_context(|| format!("waiting for {label}"))?,
        Err(_) => {
            let _ = child.start_kill();
            let _ = child.wait().await;
            let stdout = std::fs::read_to_string(&stdout_path).unwrap_or_default();
            let stderr = std::fs::read_to_string(&stderr_path).unwrap_or_default();
            append_command_log(
                log_path,
                label,
                &format!("timed out after {timeout_duration:?}"),
                &stdout,
                &stderr,
                &stdout_path,
                &stderr_path,
            )?;
            bail!(
                "{label} timed out after {timeout_duration:?}; log: {} ({} bytes)",
                log_path.display(),
                std::fs::metadata(log_path).map(|meta| meta.len()).unwrap_or(0)
            );
        }
    };
    let stdout = std::fs::read_to_string(&stdout_path).unwrap_or_default();
    let stderr = std::fs::read_to_string(&stderr_path).unwrap_or_default();
    append_command_log(
        log_path,
        label,
        &status.to_string(),
        &stdout,
        &stderr,
        &stdout_path,
        &stderr_path,
    )?;
    if !status.success() {
        bail!(
            "{label} exited with status {}; log: {} ({} bytes)",
            status,
            log_path.display(),
            std::fs::metadata(log_path).map(|meta| meta.len()).unwrap_or(0)
        );
    }
    Ok(format!("{stdout}{stderr}"))
}

fn command_stream_path(log_path: &Path, label: &str, command_id: u128, stream: &str) -> PathBuf {
    let file_name = log_path.file_name().and_then(|name| name.to_str()).unwrap_or("command.log");
    let label = label
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' })
        .collect::<String>();
    log_path.with_file_name(format!("{file_name}.{command_id}.{label}.{stream}"))
}

fn append_command_log(
    log_path: &Path,
    label: &str,
    status: &str,
    stdout: &str,
    stderr: &str,
    stdout_path: &Path,
    stderr_path: &Path,
) -> Result<()> {
    let mut log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)
        .with_context(|| format!("opening command log {}", log_path.display()))?;
    writeln!(
        log,
        "\n--- {label} ---\nstatus: {status}\nstdout_log: {}\nstderr_log: {}\nstdout:\n{}\nstderr:\n{}",
        stdout_path.display(),
        stderr_path.display(),
        stdout,
        stderr
    )
    .with_context(|| format!("writing command log {}", log_path.display()))?;
    Ok(())
}

pub async fn measure_idle_cpu(pid: u32, duration: Duration) -> IdleCpuSample {
    #[cfg(target_os = "linux")]
    {
        let before_process = read_linux_process_ticks(pid);
        let before_total = read_linux_total_ticks();
        tokio::time::sleep(duration).await;
        let after_process = read_linux_process_ticks(pid);
        let after_total = read_linux_total_ticks();
        match (before_process, before_total, after_process, after_total) {
            (Ok(process_before), Ok(total_before), Ok(process_after), Ok(total_after)) => {
                let process_delta = process_after.saturating_sub(process_before) as f64;
                let total_delta = total_after.saturating_sub(total_before) as f64;
                let cpu_count = std::thread::available_parallelism()
                    .map(|count| count.get() as f64)
                    .unwrap_or(1.0);
                let process_cpu_percent = if total_delta > 0.0 {
                    Some((process_delta / total_delta) * cpu_count * 100.0)
                } else {
                    None
                };
                IdleCpuSample {
                    status: "measured".into(),
                    platform: "linux".into(),
                    pid,
                    duration_ms: duration.as_millis() as u64,
                    process_cpu_percent,
                    note: None,
                }
            }
            _ => IdleCpuSample {
                status: "unavailable".into(),
                platform: "linux".into(),
                pid,
                duration_ms: duration.as_millis() as u64,
                process_cpu_percent: None,
                note: Some("could not read /proc CPU accounting".into()),
            },
        }
    }

    #[cfg(not(target_os = "linux"))]
    {
        tokio::time::sleep(duration).await;
        IdleCpuSample {
            status: "unsupported".into(),
            platform: env::consts::OS.to_string(),
            pid,
            duration_ms: duration.as_millis() as u64,
            process_cpu_percent: None,
            note: Some("idle CPU sampling currently uses Linux /proc accounting".into()),
        }
    }
}

pub fn print_bench_result(name: &str, summary: &Path, samples: &Path, log: &Path) {
    tracing::info!(
        benchmark = name,
        summary = %summary.display(),
        samples = %samples.display(),
        log = %log.display(),
        "editor benchmark artifacts written"
    );
}

pub fn sample_timeout(config: &BenchConfig) -> Duration {
    let seconds = env_u64("AH_IDE_BENCH_SAMPLE_TIMEOUT_SECS").unwrap_or_else(|| {
        let per_sample = 30;
        (config.samples as u64).saturating_mul(per_sample).max(90)
    });
    Duration::from_secs(seconds)
}

pub fn stress_timeout(config: &StressConfig) -> Duration {
    Duration::from_secs(config.duration_seconds.saturating_add(45))
}

pub fn editor_tmp_dir() -> Result<PathBuf> {
    let root = repo_root()?.join(".tmp").join("t");
    std::fs::create_dir_all(&root).with_context(|| format!("creating {}", root.display()))?;
    Ok(root)
}

pub fn command_with_editor_env(program: &str, harness: &ScenarioHarness) -> Result<Command> {
    let mut command = Command::new(program);
    command
        .env("AH_WEBUI_PID_FILE", harness.webui_pid_file())
        .env("TMPDIR", editor_tmp_dir()?)
        .env_remove("AH_DAEMON_URL");
    Ok(command)
}

fn bench_output_dir() -> PathBuf {
    env::var_os("AH_IDE_BENCH_OUTPUT_DIR").map(PathBuf::from).unwrap_or_else(|| {
        repo_root()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join("target")
            .join("ide-e2e-bench")
    })
}

fn is_ci() -> bool {
    matches!(
        env::var("CI").as_deref(),
        Ok("1" | "true" | "TRUE" | "yes" | "YES")
    )
}

fn is_full_bench() -> bool {
    matches!(
        env::var("AH_IDE_BENCH_FULL").as_deref(),
        Ok("1" | "true" | "TRUE" | "yes" | "YES")
    )
}

fn editor_env_name(editor: &str) -> String {
    editor.replace('-', "_").to_ascii_uppercase()
}

fn env_usize(name: &str) -> Option<usize> {
    env::var(name).ok()?.parse().ok()
}

fn env_u64(name: &str) -> Option<u64> {
    env::var(name).ok()?.parse().ok()
}

fn env_f64(name: &str) -> Option<f64> {
    env::var(name).ok()?.parse().ok()
}

fn unix_millis() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis()
}

fn percentile_sorted(sorted: &[f64], percentile: f64) -> f64 {
    if sorted.len() == 1 {
        return sorted[0];
    }
    let rank = (percentile.clamp(0.0, 100.0) / 100.0) * ((sorted.len() - 1) as f64);
    let lower_index = rank.floor() as usize;
    let upper_index = rank.ceil() as usize;
    if lower_index == upper_index {
        sorted[lower_index]
    } else {
        let lower = sorted[lower_index];
        let upper = sorted[upper_index.min(sorted.len() - 1)];
        lower + ((upper - lower) * (rank - lower_index as f64))
    }
}

fn git_sha() -> Option<String> {
    let output = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(repo_root().ok()?)
        .reliable_output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let sha = String::from_utf8(output.stdout).ok()?.trim().to_string();
    (!sha.is_empty()).then_some(sha)
}

#[cfg(target_os = "linux")]
fn read_linux_total_ticks() -> Result<u64> {
    let stat = std::fs::read_to_string("/proc/stat").context("reading /proc/stat")?;
    let cpu_line = stat.lines().next().context("/proc/stat did not contain a cpu line")?;
    cpu_line
        .split_whitespace()
        .skip(1)
        .map(|part| part.parse::<u64>().context("parsing /proc/stat cpu tick"))
        .try_fold(0_u64, |total, part| {
            part.map(|ticks| total.saturating_add(ticks))
        })
}

#[cfg(target_os = "linux")]
fn read_linux_process_ticks(pid: u32) -> Result<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .with_context(|| format!("reading /proc/{pid}/stat"))?;
    let close_paren = stat.rfind(')').context("malformed /proc pid stat")?;
    let fields: Vec<&str> = stat[close_paren + 2..].split_whitespace().collect();
    let utime = fields
        .get(11)
        .context("missing utime field")?
        .parse::<u64>()
        .context("parsing utime field")?;
    let stime = fields
        .get(12)
        .context("missing stime field")?
        .parse::<u64>()
        .context("parsing stime field")?;
    Ok(utime.saturating_add(stime))
}

pub fn append_log_line(path: &Path, line: &str) -> Result<()> {
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .with_context(|| format!("opening {}", path.display()))?;
    writeln!(file, "{line}").with_context(|| format!("writing {}", path.display()))
}

pub fn create_log(path: &Path) -> Result<File> {
    File::create(path).with_context(|| format!("creating {}", path.display()))
}

pub fn json_task(id: &str, prompt: &str) -> Value {
    json!({
        "id": id,
        "prompt": prompt,
        "status": "running",
    })
}

#[cfg(test)]
mod tests {
    use super::distribution;

    #[test]
    fn distribution_interpolates_percentiles_for_small_samples() {
        let summary = distribution(&[10.0, 20.0]).expect("distribution");

        assert_eq!(summary.count, 2);
        assert_eq!(summary.min_ms, 10.0);
        assert_eq!(summary.median_ms, 15.0);
        assert_eq!(summary.p95_ms, 19.5);
        assert_eq!(summary.max_ms, 20.0);
    }
}
