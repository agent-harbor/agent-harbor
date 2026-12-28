// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah-voice-board`: pair a small board with the hub, run it in VAD-forward
//! mode, or print the segments a WAV fixture gives.

use std::io::Write as _;
use std::path::PathBuf;
use std::time::Duration;

use ah_voice_board::capture::{ArecordCapture, Capture, FileCapture};
use ah_voice_board::device::DeviceProbe;
use ah_voice_board::duplex::HalfDuplex;
use ah_voice_board::link::{HttpHub, HubUrl, pair};
use ah_voice_board::segmenter::spans;
use ah_voice_board::service::{Service, beat_interval};
use ah_voice_board::vad::EnergyVad;
use ah_voice_endpoint::segment::samples_to_ms;
use anyhow::{Context as _, bail};
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "ah-voice-board",
    version,
    about = "A voice endpoint for small Linux boards"
)]
struct Cli {
    /// The board's folder: its key and pairing record
    #[arg(long, global = true, value_name = "DIR")]
    state_dir: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Pair with the hub; prints the code to type on a trusted device
    Pair {
        /// The hub link from "Add a device": `https://<host>[:<port>]`
        /// followed by `#fp=<fingerprint>` or `#public`.
        #[arg(long)]
        hub: String,
        #[arg(long)]
        name: String,
        /// The surface's `shared` flag: the board is in a shared room
        #[arg(long)]
        shared: bool,
        #[arg(long, default_value = "2")]
        poll_secs: u64,
    },
    /// Listen in VAD-forward mode
    Run {
        /// `arecord:<ALSA device>` or `file:<WAV fixture>`
        #[arg(long)]
        capture: String,
        /// With a fixture: deliver it at the rate it would be heard
        #[arg(long)]
        paced: bool,
        /// Seconds between heartbeats (30 by the spec; less only for tests)
        #[arg(long, hide = true)]
        beat_secs: Option<u64>,
    },
    /// Install the board's one folder and one user unit (the board must be
    /// paired first); nothing else is installed
    Install {
        /// `arecord:<ALSA device>`, as for `run`
        #[arg(long)]
        capture: String,
        #[arg(long, default_value_t = ah_voice_board::install::DEFAULT_CPU_QUOTA_PCT)]
        cpu_quota_pct: u32,
        #[arg(long, default_value_t = ah_voice_board::install::DEFAULT_MEMORY_MAX_MIB)]
        memory_max_mib: u32,
        /// Write the files without enabling or starting the unit
        #[arg(long)]
        no_start: bool,
    },
    /// Disable and remove the unit and remove the folder
    Uninstall,
    /// Print the segments a WAV fixture gives, one JSON line each
    Segments {
        /// The WAV fixture (16-bit, 16 kHz, mono)
        fixture: PathBuf,
    },
}

fn state_dir(cli: &Cli) -> anyhow::Result<PathBuf> {
    match &cli.state_dir {
        Some(d) => Ok(d.clone()),
        None => {
            let home = std::env::var_os("HOME").context("no HOME; pass --state-dir")?;
            Ok(ah_voice_board::default_state_dir(std::path::Path::new(
                &home,
            )))
        }
    }
}

fn home() -> anyhow::Result<PathBuf> {
    Ok(PathBuf::from(std::env::var_os("HOME").context("no HOME")?))
}

fn print_report(r: &ah_voice_board::install::Report) -> anyhow::Result<()> {
    let mut out = std::io::stdout().lock();
    for d in &r.done {
        writeln!(out, "{d}")?;
    }
    for w in &r.warnings {
        writeln!(out, "warning: {w}")?;
    }
    Ok(())
}

fn open_capture(spec: &str, paced: bool) -> anyhow::Result<Box<dyn Capture>> {
    if let Some(device) = spec.strip_prefix("arecord:") {
        Ok(Box::new(ArecordCapture::start(device)?))
    } else if let Some(path) = spec.strip_prefix("file:") {
        Ok(Box::new(FileCapture::open(
            std::path::Path::new(path),
            paced,
        )?))
    } else {
        bail!("--capture is arecord:<device> or file:<path>")
    }
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    match &cli.command {
        Command::Pair {
            hub,
            name,
            shared,
            poll_secs,
        } => {
            let url = HubUrl::parse(hub).map_err(anyhow::Error::msg)?;
            let dir = state_dir(&cli)?;
            let surface = serde_json::json!({
                "kind": "endpoint", "mic": true, "speaker": true, "screen": "none",
                "shared": shared,
            });
            let endpoint_id = pair(
                &url,
                name,
                surface,
                &dir,
                Duration::from_secs((*poll_secs).max(1)),
                |code, started| {
                    // The one line a screenless board reads out.
                    let mut out = std::io::stdout().lock();
                    let _ = writeln!(out, "Pairing code: {code}");
                    let _ = writeln!(
                        out,
                        "Type it on a trusted device to pair \"{name}\" (pairing {}, until {}).",
                        started.pairing_id, started.expires_at
                    );
                    let _ = out.flush();
                },
            )?;
            writeln!(std::io::stdout(), "Paired as {endpoint_id}.")?;
            Ok(())
        }
        Command::Run {
            capture,
            paced,
            beat_secs,
        } => {
            let dir = state_dir(&cli)?;
            let hub = HttpHub::from_state_dir(&dir)?;
            let allows = hub.url().allows_vad_forward();
            let mut service = Service::new(
                hub,
                Box::<EnergyVad>::default(),
                HalfDuplex::default(),
                DeviceProbe::linux(),
                allows,
            )
            .with_capabilities(ah_voice_board::capability::Capabilities::probe(
                &ah_voice_board::capability::linux_root(),
            ));
            let first = open_capture(capture, *paced)?;
            let is_fixture = capture.starts_with("file:");
            let spec = capture.clone();
            service.run(
                first,
                beat_secs.map(Duration::from_secs).unwrap_or_else(beat_interval),
                Duration::from_secs(30),
                move || {
                    if is_fixture {
                        None
                    } else {
                        Some(open_capture(&spec, false).map_err(|e| e.to_string()))
                    }
                },
            );
            writeln!(std::io::stderr(), "{:?}", service.counters)?;
            Ok(())
        }
        Command::Install {
            capture,
            cpu_quota_pct,
            memory_max_mib,
            no_start,
        } => {
            use ah_voice_board::install::{
                InstallOptions, Layout, UserSystemctl, install, limit_warnings,
            };
            if cli.state_dir.is_some() {
                bail!("install uses the board's own folder under HOME; --state-dir does not apply");
            }
            if !capture.starts_with("arecord:") {
                bail!("install listens to the microphone: --capture arecord:<device>");
            }
            let layout = Layout::for_home(&home()?);
            let opts = InstallOptions {
                binary: std::env::current_exe()?,
                capture: capture.clone(),
                cpu_quota_pct: *cpu_quota_pct,
                memory_max_mib: *memory_max_mib,
                start: !no_start,
            };
            let mut report = install(&layout, &opts, &mut UserSystemctl)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt as _;
                let uid = std::fs::metadata("/proc/self")?.uid();
                report
                    .warnings
                    .extend(limit_warnings(std::path::Path::new("/sys/fs/cgroup"), uid));
            }
            print_report(&report)
        }
        Command::Uninstall => {
            use ah_voice_board::install::{Layout, UserSystemctl, uninstall};
            if cli.state_dir.is_some() {
                bail!(
                    "uninstall removes the board's own folder under HOME; --state-dir does not apply"
                );
            }
            print_report(&uninstall(&Layout::for_home(&home()?), &mut UserSystemctl)?)
        }
        Command::Segments { fixture } => {
            let mut capture = FileCapture::open(fixture, false)?;
            let chunks = ah_voice_board::fixture_chunks(&mut capture, &mut EnergyVad::default())?;
            let mut out = std::io::stdout().lock();
            for (segment, start, end) in spans(&chunks) {
                writeln!(
                    out,
                    "{}",
                    serde_json::json!({
                        "segment": segment,
                        "startMs": samples_to_ms(start),
                        "endMs": samples_to_ms(end),
                    })
                )?;
            }
            Ok(())
        }
    }
}
