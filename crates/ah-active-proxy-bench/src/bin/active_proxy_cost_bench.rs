// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CLI entrypoint for platform-tagged Active Proxy subprocess cost reports.

use std::{
    env,
    ffi::{OsStr, OsString},
    fs::OpenOptions,
    io::{self, Write},
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

use ah_active_proxy_bench::benchmark::{display_os, sibling_fixture_path};
use ah_active_proxy_bench::{BenchmarkPlan, CostHarness, FixtureCommand};

fn main() {
    if let Err(error) = run() {
        // Keep diagnostics on stderr. If stderr itself is unavailable there is
        // no recovery path beyond preserving the non-zero exit status.
        let _ = writeln!(io::stderr().lock(), "active-proxy-cost-bench: {error}");
        std::process::exit(2);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let arguments = env::args_os().skip(1).collect::<Vec<_>>();
    let mut plan = BenchmarkPlan::baseline();
    let mut fixture = None;
    let mut output = None;
    let mut index = 0;

    while index < arguments.len() {
        match arguments[index].to_string_lossy().as_ref() {
            "--quick" => plan = BenchmarkPlan::smoke(),
            "--samples" => {
                let value = take_value(&arguments, &mut index, "--samples")?;
                plan.samples = value
                    .to_string_lossy()
                    .parse()
                    .map_err(|_| "--samples must be a positive integer")?;
            }
            "--fixture" => {
                fixture = Some(PathBuf::from(take_value(
                    &arguments,
                    &mut index,
                    "--fixture",
                )?));
            }
            "--output" => {
                output = Some(PathBuf::from(take_value(
                    &arguments, &mut index, "--output",
                )?));
            }
            "--help" | "-h" => {
                writeln!(
                    io::stdout().lock(),
                    "Usage: active-proxy-cost-bench [--quick] [--samples N] [--fixture PATH] [--output PATH]"
                )?;
                return Ok(());
            }
            unknown => return Err(format!("unknown argument: {unknown}").into()),
        }
        index = index.checked_add(1).ok_or("argument index overflow")?;
    }

    plan.validate()?;
    let current_executable = env::current_exe()?;
    let fixture = fixture.unwrap_or(sibling_fixture_path(&current_executable)?);
    if !fixture.is_file() {
        return Err(format!(
            "benchmark fixture {} does not exist; build both package binaries or pass --fixture",
            fixture.display()
        )
        .into());
    }

    let report = CostHarness::new(FixtureCommand::new(&fixture), plan)?.run()?;
    let output = output.unwrap_or_else(default_output_path);
    if let Some(parent) = output.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut file =
        OpenOptions::new().write(true).create_new(true).open(&output).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!(
                    "refusing to overwrite benchmark evidence {}: {error}",
                    output.display()
                ),
            )
        })?;
    serde_json::to_writer_pretty(&mut file, &report)?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    writeln!(io::stdout().lock(), "{}", output.display())?;
    Ok(())
}

fn take_value(
    arguments: &[OsString],
    index: &mut usize,
    option: &str,
) -> Result<OsString, Box<dyn std::error::Error>> {
    *index = index.checked_add(1).ok_or("argument index overflow")?;
    arguments
        .get(*index)
        .cloned()
        .ok_or_else(|| format!("{option} requires a value").into())
}

fn default_output_path() -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    PathBuf::from("target").join("active-proxy-bench").join(format!(
        "baseline-{}-{}-{nanos}.json",
        std::process::id(),
        display_os(OsStr::new(env::consts::ARCH))
    ))
}

#[cfg(test)]
mod tests {
    use std::{
        ffi::OsStr,
        fs::File,
        io::Write,
        path::PathBuf,
        time::{SystemTime, UNIX_EPOCH},
    };

    use ah_active_proxy_bench::benchmark::display_os;

    use super::default_output_path;

    #[test]
    fn default_evidence_path_is_unique_and_platform_tagged() {
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-active-proxy-bench");
        std::fs::create_dir_all(&directory).expect("create cost CLI unit-test log directory");
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let log_path = directory.join(format!(
            "cost-cli-default-path-{}-{nanos}.log",
            std::process::id()
        ));
        let mut log = File::options()
            .write(true)
            .create_new(true)
            .open(&log_path)
            .expect("create unique cost CLI unit-test log");

        let path = default_output_path();
        let expected_parent = PathBuf::from("target").join("active-proxy-bench");
        let file_name = path.file_name().and_then(OsStr::to_str).unwrap_or_default();
        let expected_tag = format!(
            "baseline-{}-{}-",
            std::process::id(),
            display_os(OsStr::new(std::env::consts::ARCH))
        );
        writeln!(log, "path={} expected_tag={expected_tag}", path.display())
            .expect("write cost CLI unit-test log");
        if path.parent() != Some(expected_parent.as_path())
            || !file_name.starts_with(&expected_tag)
            || !file_name.ends_with(".json")
        {
            let _ = writeln!(log, "FAILURE: default output path contract changed");
            let _ = log.flush();
            let bytes = std::fs::metadata(&log_path).map_or(0, |metadata| metadata.len());
            panic!(
                "Active Proxy cost CLI unit test failed; full output: {} ({bytes} bytes)",
                log_path.display()
            );
        }
    }
}
