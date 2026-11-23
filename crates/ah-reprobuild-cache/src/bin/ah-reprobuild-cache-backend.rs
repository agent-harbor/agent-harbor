// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah-reprobuild-cache-backend` — the Reprobuild cache backend as a backend
//! process speaking the cache algebra wire form (one request on stdin, one
//! response on stdout), and the declaration check that decides whether a
//! project may be composable.
//!
//! ```text
//! ah-reprobuild-cache-backend serve --store <DIR> [--mode whole-workspace|composable]
//!     [--repro <PROGRAM>] [--repro-store-root <DIR>] [--tool-provisioning <MODE>]
//! ah-reprobuild-cache-backend declare --mode composable --scratch <DIR>
//!     --project <ID=DIR>... [--repro <PROGRAM>] [--repro-store-root <DIR>]
//!     [--tool-provisioning <MODE>]
//! ```
//!
//! `serve` exits 0 on success, 1 on a protocol error and 2 on a usage error or
//! when the request could not be read. `declare` prints the declared mode and
//! exits 0, or prints the refusal, naming the failing law, and exits 1.

#![allow(clippy::disallowed_methods)] // a command-line tool prints its answer

use ah_cache_algebra::adapter::serve;
use ah_cache_algebra::protocol::CacheMode;
use ah_reprobuild_cache::declaration::{DeclarationWork, declare_cache_mode};
use ah_reprobuild_cache::repro::ReproCli;
use ah_reprobuild_cache::{BackendConfig, open};
use clap::{Args, Parser, Subcommand, ValueEnum};
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Clone, Copy, ValueEnum)]
enum Mode {
    WholeWorkspace,
    Composable,
}

impl From<Mode> for CacheMode {
    fn from(mode: Mode) -> Self {
        match mode {
            Mode::WholeWorkspace => CacheMode::WholeWorkspace,
            Mode::Composable => CacheMode::Composable,
        }
    }
}

#[derive(Args)]
struct ReproArgs {
    /// The repro program (an absolute path, or a name looked up on PATH).
    #[arg(long, default_value = "repro")]
    repro: String,
    /// Where repro realizes tools (default: inside the store).
    #[arg(long)]
    repro_store_root: Option<PathBuf>,
    /// `--tool-provisioning` for every graph command.
    #[arg(long)]
    tool_provisioning: Option<String>,
    /// A directory with static `nix` and `zstd` that delivery bundles carry
    /// for targets without Nix.
    #[arg(long)]
    bootstrap_tools: Option<PathBuf>,
    /// The zstd store path a delivery's restore realizes when the target has
    /// none (`repro bundle create --zstd`).
    #[arg(long)]
    delivery_zstd: Option<String>,
}

#[derive(Subcommand)]
enum Command {
    /// Answer one wire request.
    Serve {
        /// The store directory: all of the backend's state.
        #[arg(long)]
        store: PathBuf,
        /// The declared mode.
        #[arg(long, value_enum, default_value = "whole-workspace")]
        mode: Mode,
        #[command(flatten)]
        repro: ReproArgs,
    },
    /// Check a declaration: whether the projects may declare `--mode`.
    Declare {
        /// The mode the projects ask to declare.
        #[arg(long, value_enum)]
        mode: Mode,
        /// A directory the check may create copies and an action cache in.
        #[arg(long)]
        scratch: PathBuf,
        /// A repository and its project directory, `ID=DIR` (repeatable).
        #[arg(long = "project", value_parser = parse_project, required = true)]
        projects: Vec<(String, PathBuf)>,
        #[command(flatten)]
        repro: ReproArgs,
    },
}

fn parse_project(text: &str) -> Result<(String, PathBuf), String> {
    let (id, dir) = text.split_once('=').ok_or("expected ID=DIR")?;
    if id.is_empty() || dir.is_empty() {
        return Err("expected ID=DIR".to_string());
    }
    Ok((id.to_string(), PathBuf::from(dir)))
}

#[derive(Parser)]
#[command(about = "The Reprobuild cache backend")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

fn usage_error(message: String) -> ! {
    eprintln!("{message}");
    std::process::exit(2);
}

fn main() {
    match Cli::parse().command {
        Command::Serve { store, mode, repro } => {
            let config = BackendConfig {
                repro: repro.repro,
                repro_store_root: repro.repro_store_root,
                tool_provisioning: repro.tool_provisioning,
                delivery: ah_reprobuild_cache::delivery::DeliveryConfig {
                    bootstrap_tools: repro.bootstrap_tools,
                    zstd: repro.delivery_zstd,
                    ..Default::default()
                },
            };
            let backend = open(&config, &store, mode.into()).unwrap_or_else(|error| {
                usage_error(format!(
                    "cannot open the store {}: {error}",
                    store.display()
                ))
            });
            std::process::exit(serve(
                &backend,
                std::io::stdin().lock(),
                std::io::stdout().lock(),
            ));
        }
        Command::Declare {
            mode,
            scratch,
            projects,
            repro,
        } => {
            let store_root = repro.repro_store_root.unwrap_or_else(|| scratch.join("repro-store"));
            let cli = ReproCli::new(&repro.repro, &store_root)
                .map(|cli| cli.with_tool_provisioning(repro.tool_provisioning))
                .unwrap_or_else(|error| usage_error(error));
            let projects: BTreeMap<String, PathBuf> = projects.into_iter().collect();
            match declare_cache_mode(
                &cli,
                mode.into(),
                &projects,
                &DeclarationWork { scratch: &scratch },
            ) {
                Ok(declared) => println!("{declared}"),
                Err(refusal) => {
                    println!("{refusal}");
                    std::process::exit(1);
                }
            }
        }
    }
}
