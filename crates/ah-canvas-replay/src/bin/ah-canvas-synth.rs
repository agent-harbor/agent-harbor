// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Helper binary for generating deterministic synthetic multi-session fleet
//! `.ahrc` or static directory replay bundles (default: 250 sessions) for
//! downstream M1–M5 development and benchmarks.

use std::io::{self, Write as _};
use std::path::PathBuf;

use ah_canvas_replay::{
    CompressionKind, ContainerMode, CurationConfig, SyntheticFleetConfig, VtIndexConfig,
    generate_synthetic_bundle, validate_bundle,
};
use clap::{Parser, ValueEnum};

#[derive(Debug, Clone, Copy, ValueEnum)]
enum ModeArg {
    Ahrc,
    Dir,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CompressionArg {
    Zstd,
    Gzip,
    None,
}

#[derive(Debug, Parser)]
#[command(
    name = "ah-canvas-synth",
    about = "Generate a deterministic synthetic multi-session replay bundle (.ahrc or static directory)"
)]
struct Args {
    /// Output path (directory for --mode dir, file path for --mode ahrc).
    #[arg(long, short)]
    out: PathBuf,

    /// Container format (`ahrc` single-file or `dir` unpacked static directory).
    #[arg(long, value_enum, default_value_t = ModeArg::Ahrc)]
    mode: ModeArg,

    /// Compression codec for emitted `AHCF` frame chunks (`zstd`, `gzip`, `none`).
    #[arg(long, value_enum, default_value_t = CompressionArg::Zstd)]
    compression: CompressionArg,

    /// Number of synthetic fleet sessions to generate.
    #[arg(long, default_value_t = 250)]
    sessions: usize,

    /// Deterministic PRNG seed.
    #[arg(long, default_value_t = 0xA4_1C52_2026)]
    seed: u64,

    /// Validate the generated bundle after writing.
    #[arg(long, default_value_t = true)]
    validate: bool,
}

fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let cfg = SyntheticFleetConfig {
        seed: args.seed,
        session_count: args.sessions,
        ..SyntheticFleetConfig::default()
    };
    let mode = match args.mode {
        ModeArg::Ahrc => ContainerMode::SingleFile,
        ModeArg::Dir => ContainerMode::Directory,
    };
    let compression = match args.compression {
        CompressionArg::Zstd => CompressionKind::Zstd,
        CompressionArg::Gzip => CompressionKind::Gzip,
        CompressionArg::None => CompressionKind::None,
    };
    let index_cfg = VtIndexConfig {
        compression,
        ..VtIndexConfig::default()
    };

    let manifest =
        generate_synthetic_bundle(&cfg, &args.out, mode, index_cfg, CurationConfig::default())?;

    let mut stderr = io::stderr().lock();
    writeln!(
        stderr,
        "Generated {} ({} sessions, {} hosts, {} milestones, {} bookmarks)",
        args.out.display(),
        manifest.sessions.len(),
        manifest.hosts.len(),
        manifest.milestones.len(),
        manifest.bookmarks.len()
    )?;

    if args.validate {
        let report = validate_bundle(&args.out)?;
        writeln!(
            stderr,
            "Validated OK: {} chunks, {} keyframes, {} deltas (manifest sha256={})",
            report.frame_chunk_count,
            report.total_keyframes,
            report.total_deltas,
            &report.manifest_sha256[..16]
        )?;
    }

    Ok(())
}
