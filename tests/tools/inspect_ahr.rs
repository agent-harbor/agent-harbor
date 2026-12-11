// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_logging::{CliLogLevel, CliLoggingArgs};
use ah_recorder::AhrEvent;
use ah_recorder::reader::AhrReader;
use serde::{Deserialize, Serialize};
use std::env;
use tracing::{error, info};

#[derive(Serialize, Deserialize)]
#[serde(tag = "type")]
enum EventJson {
    #[serde(rename = "data")]
    Data {
        index: usize,
        timestamp_ns: u64,
        byte_offset: u64,
        data: String,
    },
    #[serde(rename = "snapshot")]
    Snapshot {
        index: usize,
        timestamp_ns: u64,
        label: Option<String>,
    },
    #[serde(rename = "resize")]
    Resize {
        index: usize,
        timestamp_ns: u64,
        cols: u16,
        rows: u16,
    },
    #[serde(rename = "agent_event")]
    AgentEvent {
        index: usize,
        timestamp_ns: u64,
        event_idx: u32,
        event_kind_tag: u8,
        payload: String,
    },
}

fn main() -> std::io::Result<()> {
    // Through ah_logging, so that every record, with the terminal output a
    // recording holds, passes its credential-scrubbing writer
    // (specs/Logging-Guidelines.md § "Implementation Requirements"). The one
    // argument is read by hand, so the `--log-*` flags are split off first.
    // The events are INFO records, so INFO is the default.
    let (logging, args) = match CliLoggingArgs::split_from(env::args()) {
        Ok(split) => split,
        Err(err) => err.exit(),
    };
    let _logging_guard = logging
        .init_with_default_level("inspect_ahr", false, CliLogLevel::Info)
        .map_err(std::io::Error::other)?;
    if args.len() != 2 {
        let program = args.first().map_or("inspect_ahr", String::as_str);
        error!(usage = %format!("{program} [--log-*] <ahr_file>"), "invalid arguments");
        // `exit` skips the guard's drop, which would flush a file log.
        ah_logging::flush_before_exit();
        std::process::exit(1);
    }

    let mut reader = AhrReader::new(&args[1])?;
    let events = reader.read_all_events()?;

    // Output each event as a separate JSON line (JSONL format)
    for (i, event) in events.iter().enumerate() {
        let json_event = match event {
            AhrEvent::Data {
                ts_ns,
                start_byte_off,
                data,
            } => {
                let text = String::from_utf8_lossy(data).to_string();
                EventJson::Data {
                    index: i,
                    timestamp_ns: *ts_ns,
                    byte_offset: *start_byte_off,
                    data: text,
                }
            }
            AhrEvent::Snapshot(snapshot) => EventJson::Snapshot {
                index: i,
                timestamp_ns: snapshot.ts_ns,
                label: snapshot.label.clone(),
            },
            AhrEvent::Resize { ts_ns, cols, rows } => EventJson::Resize {
                index: i,
                timestamp_ns: *ts_ns,
                cols: *cols,
                rows: *rows,
            },
            AhrEvent::AgentEvent {
                ts_ns,
                event_idx,
                event_kind_tag,
                payload,
            } => EventJson::AgentEvent {
                index: i,
                timestamp_ns: *ts_ns,
                event_idx: *event_idx,
                event_kind_tag: *event_kind_tag,
                payload: String::from_utf8_lossy(payload).to_string(),
            },
        };

        // Output each event as a separate JSON line
        info!(
            event = serde_json::to_string(&json_event)?,
            "ahr event json"
        );
    }

    Ok(())
}
