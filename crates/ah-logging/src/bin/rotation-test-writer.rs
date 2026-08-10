// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Process fixture for file-logging security and rotation integration tests.

use ah_logging::{FileLoggingConfig, Level, LogFormat, init_to_file_with_config};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

fn required_arg(args: &mut impl Iterator<Item = OsString>, name: &str) -> anyhow::Result<OsString> {
    args.next().ok_or_else(|| anyhow::anyhow!("missing {name}"))
}

fn required_string_arg(
    args: &mut impl Iterator<Item = OsString>,
    name: &str,
) -> anyhow::Result<String> {
    required_arg(args, name)?
        .into_string()
        .map_err(|_| anyhow::anyhow!("{name} is not valid Unicode"))
}

fn wait_for(path: &Path) {
    while !path.exists() {
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args_os().skip(1);
    let log_path = PathBuf::from(required_arg(&mut args, "log path")?);
    let max_file_size_bytes = required_string_arg(&mut args, "max file size")?.parse()?;
    let retained_files = required_string_arg(&mut args, "retained file count")?.parse()?;
    let writer_id = required_string_arg(&mut args, "writer id")?;
    let record_count: usize = required_string_arg(&mut args, "record count")?.parse()?;
    let payload_len: usize = required_string_arg(&mut args, "payload length")?.parse()?;
    let format = match std::env::var("AH_LOG_TEST_FORMAT").as_deref() {
        Ok("json") => LogFormat::Json,
        Ok("plaintext") | Err(_) => LogFormat::Plaintext,
        Ok(value) => anyhow::bail!("unsupported AH_LOG_TEST_FORMAT {value}"),
    };

    let logging_guard = init_to_file_with_config(
        "rotation-test-writer",
        Level::INFO,
        format,
        &log_path,
        FileLoggingConfig {
            max_file_size_bytes,
            retained_files,
        },
    )?;

    if let Some(ready_path) = std::env::var_os("AH_LOG_TEST_READY_FILE") {
        std::fs::write(ready_path, b"ready")?;
    }
    if let Some(start_path) = std::env::var_os("AH_LOG_TEST_START_FILE") {
        wait_for(Path::new(&start_path));
    }

    let payload = "x".repeat(payload_len);
    for sequence in 0..record_count {
        tracing::info!("AH_LOG_TEST:{writer_id}:{sequence}:{payload}");
        if sequence == 0 {
            if let Some(paused_path) = std::env::var_os("AH_LOG_TEST_PAUSED_FILE") {
                std::fs::write(paused_path, b"paused")?;
            }
            if let Some(continue_path) = std::env::var_os("AH_LOG_TEST_CONTINUE_FILE") {
                wait_for(Path::new(&continue_path));
            }
        }
    }

    drop(logging_guard);
    Ok(())
}
