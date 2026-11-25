// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah-cache-reference-backend` — the reference cache backends as a backend
//! process speaking the wire form (one request on stdin, one response on
//! stdout).
//!
//! ```text
//! ah-cache-reference-backend --store <DIR> [--mode whole-workspace|composable]
//!     [--builder synthetic|recipe] [--fault <NAME>]
//! ```
//!
//! `--mode` defaults to whole-workspace and `--builder` to the recipe for it
//! (the default backend) and to the synthetic builder for composable.
//! `--fault` selects one of the deliberately broken backends the conformance
//! suite must reject (`order-dependent-combine`, `contract-keeps-excluded`,
//! `identity-omits-configuration`, `export-includes-unrequested`,
//! `paths-cut-keeps-everything`, `inspect-skips-digest`,
//! `delivery-answers-plain-bundle`).
//! Exits 0 on success, 1 on a protocol error and 2 on a usage error or when
//! the request could not be read.

#![allow(clippy::disallowed_methods)] // a command-line tool reports usage errors

use ah_cache_algebra::adapter::serve;
use ah_cache_algebra::reference::{Builder, Fault, RecipeBuilder, StoreBackend, SyntheticBuilder};
use clap::{Parser, ValueEnum};
use std::path::PathBuf;

#[derive(Clone, Copy, ValueEnum)]
enum Mode {
    WholeWorkspace,
    Composable,
}

#[derive(Clone, Copy, ValueEnum)]
enum BuilderKind {
    Synthetic,
    Recipe,
}

#[derive(Parser)]
#[command(about = "The reference cache backends, as a backend process")]
struct Args {
    /// The store directory: all of the backend's state.
    #[arg(long)]
    store: PathBuf,
    /// The declared mode.
    #[arg(long, value_enum, default_value = "whole-workspace")]
    mode: Mode,
    /// The builder.
    #[arg(long, value_enum)]
    builder: Option<BuilderKind>,
    /// A deliberate fault (conformance negative controls only).
    #[arg(long)]
    fault: Option<String>,
}

fn main() {
    let args = Args::parse();
    let fault = match args.fault.as_deref().map(|name| (name, Fault::parse(name))) {
        None => None,
        Some((_, Some(fault))) => Some(fault),
        Some((name, None)) => {
            eprintln!("unknown fault {name:?}");
            std::process::exit(2);
        }
    };
    let builder: Box<dyn Builder> = match (args.builder, args.mode) {
        (Some(BuilderKind::Synthetic), _) | (None, Mode::Composable) => Box::new(SyntheticBuilder),
        (Some(BuilderKind::Recipe), _) | (None, Mode::WholeWorkspace) => Box::new(RecipeBuilder),
    };
    let backend = match args.mode {
        Mode::WholeWorkspace => StoreBackend::whole_workspace(&args.store, builder),
        Mode::Composable => StoreBackend::composable(&args.store, builder),
    };
    let backend = match backend {
        Ok(backend) => backend.with_fault(fault),
        Err(error) => {
            eprintln!("cannot open the store {}: {error}", args.store.display());
            std::process::exit(2);
        }
    };
    let code = serve(&backend, std::io::stdin().lock(), std::io::stdout().lock());
    std::process::exit(code);
}
