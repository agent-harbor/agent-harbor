// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `cargo-test-catalog` - A cargo subcommand for building and managing a test catalog.
//!
//! This tool extracts test metadata from Rust source files and builds a structured
//! catalog that can be used for test discovery, filtering, and reporting.
//!
//! # Usage
//!
//! As a cargo subcommand:
//! ```bash
//! cargo test-catalog build      # Build the test catalog from workspace
//! cargo test-catalog list       # List all tests in the catalog
//! cargo test-catalog export     # Export the catalog to various formats
//! cargo test-catalog lint       # Lint tests for best practices
//! ```
//!
//! Or directly:
//! ```bash
//! cargo-test-catalog build
//! ```

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Context;
use cargo_test_catalog::build;
use cargo_test_catalog::catalog;
use cargo_test_catalog::config::{self, TestCatalogConfig};
use cargo_test_catalog::export;
use cargo_test_catalog::filter::FilterConfig;
use cargo_test_catalog::lint;
use cargo_test_catalog::list;
use cargo_test_catalog::nextest_filter;
use cargo_test_catalog::results::{
    ResultsFormat, TestResult, TestResultEntry, TestResults, TestStatus,
};
use cargo_test_catalog::rust_discovery;
use clap::{Parser, Subcommand};

/// A cargo subcommand for building and managing a test catalog from Rust test metadata.
///
/// The test catalog enables structured test discovery, filtering by attributes,
/// and integration with CI/CD pipelines for selective test execution.
#[derive(Parser)]
#[command(
    name = "cargo-test-catalog",
    bin_name = "cargo-test-catalog",
    about = "Build and manage a test catalog from Rust test metadata",
    version,
    propagate_version = true,
    subcommand_required = true,
    arg_required_else_help = true
)]
struct Cli {
    /// Path to configuration file (default: test_catalog.toml in workspace root).
    ///
    /// If not specified, the tool will look for `test_catalog.toml` in the workspace
    /// root directory. If no configuration file is found, default settings are used.
    #[arg(long, short = 'C', global = true)]
    config: Option<String>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// [DEPRECATED] Build rustdoc JSON files for the workspace.
    ///
    /// This command is deprecated. All commands now use source-based discovery
    /// by default, which parses Rust source files directly without requiring
    /// a build step. Use `--discovery rustdoc` on other commands if you still
    /// need rustdoc-based discovery.
    Build(BuildArgs),

    /// List all tests in the catalog with optional filtering.
    ///
    /// Displays tests from the catalog with support for filtering by crate,
    /// module, test name patterns, and custom attributes.
    List(ListArgs),

    /// Export the test catalog to various formats.
    ///
    /// Supports exporting to JSON, YAML, or other formats for integration with
    /// external tools, CI systems, or reporting dashboards.
    Export(ExportArgs),

    /// Lint tests for best practices and consistency.
    ///
    /// Checks tests for common issues such as missing documentation, improper
    /// naming conventions, missing timeout attributes, or other configurable
    /// best practice rules.
    Lint(LintArgs),

    /// Display statistics about the test suite.
    ///
    /// Shows counts and breakdowns of tests by crate, documentation status,
    /// and other metrics useful for monitoring test coverage.
    ///
    /// # Example
    ///
    /// ```bash
    /// # Show test suite statistics
    /// cargo test-catalog stats
    ///
    /// # Show statistics in JSON format
    /// cargo test-catalog stats --format json
    /// ```
    Stats(StatsArgs),

    /// Generate nextest filter expressions from catalog queries.
    ///
    /// This command queries the test catalog and generates a nextest-compatible
    /// filter expression that can be used with `cargo nextest run -E`.
    ///
    /// # Example
    ///
    /// ```bash
    /// # Run tests with a specific tag
    /// cargo nextest run -E "$(cargo test-catalog nextest-filter --tag slow)"
    ///
    /// # Run only external YAML tests
    /// cargo nextest run -E "$(cargo test-catalog nextest-filter --external-only)"
    /// ```
    NextestFilter(NextestFilterArgs),

    /// Export test results in various formats for CI integration.
    ///
    /// This command transforms test execution results into structured formats
    /// like JSON or JUnit XML, enriched with catalog metadata (tags, owner).
    ///
    /// # Example
    ///
    /// ```bash
    /// # Export results to JSON
    /// cargo test-catalog results --input run-results.json --format json --out results.json
    ///
    /// # Export results to JUnit XML for CI
    /// cargo test-catalog results --input run-results.json --format junit --out junit.xml
    /// ```
    Results(ResultsArgs),
}

/// Arguments for the `build` subcommand.
#[derive(Parser)]
struct BuildArgs {
    /// Path to the workspace root. Defaults to current directory.
    #[arg(long, short = 'p')]
    path: Option<String>,

    /// Force rebuild even if the cache is valid.
    #[arg(long, short = 'f')]
    force: bool,
}

/// Arguments for the `list` subcommand.
#[derive(Parser)]
struct ListArgs {
    /// Path to the workspace root. Defaults to current directory.
    #[arg(long, short = 'p')]
    path: Option<String>,

    /// Output format: table (default), json, md
    #[arg(long, short = 'f', default_value = "table")]
    format: String,

    /// Include full details_markdown in output.
    #[arg(long, short = 'l')]
    long: bool,

    /// Filter tests by crate name (not yet implemented).
    #[arg(long, short = 'c')]
    crate_name: Option<String>,

    /// Filter tests by module path pattern (not yet implemented).
    #[arg(long, short = 'm')]
    module: Option<String>,

    /// Filter tests by name pattern (not yet implemented).
    #[arg(long, short = 'n')]
    name: Option<String>,

    /// Filter tests by tag. Can be specified multiple times.
    /// When multiple tags are specified, tests must have ALL tags (AND semantics).
    #[arg(long = "tag", value_name = "SLUG")]
    tags: Vec<String>,

    /// Filter tests by package name (exact match).
    #[arg(long = "package", value_name = "NAME")]
    filter_package: Option<String>,

    /// Filter tests by target kind and optional name.
    /// Format: kind or kind:name (e.g., "test" or "test:crypto_vectors").
    #[arg(long = "target", value_name = "KIND[:NAME]")]
    filter_target: Option<String>,

    /// Filter tests by origin type.
    /// Valid values: rustdoc, external_yaml.
    #[arg(long = "origin", value_name = "TYPE")]
    filter_origin: Option<String>,

    /// Test discovery method: source (default), rustdoc, auto.
    ///
    /// - `source`: Parse Rust source files directly (fast, no nightly required)
    /// - `rustdoc`: Use pre-built rustdoc JSON files (deprecated)
    /// - `auto`: Try source first, fall back to rustdoc if no tests found
    #[arg(long, short = 'd', default_value = "source")]
    discovery: String,
}

/// Arguments for the `export` subcommand.
#[derive(Parser)]
struct ExportArgs {
    /// Path to the workspace root. Defaults to current directory.
    #[arg(long, short = 'p')]
    path: Option<String>,

    /// Output format: json (default), text.
    ///
    /// - `json`: Full catalog with metadata as pretty-printed JSON
    /// - `text`: Plain text with one test per line (ID and summary)
    #[arg(long, short = 'f', default_value = "json")]
    format: String,

    /// Output file path. Defaults to stdout.
    #[arg(long, short = 'o')]
    out: Option<String>,

    /// Filter tests by tag. Can be specified multiple times.
    /// When multiple tags are specified, tests must have ALL tags (AND semantics).
    #[arg(long = "tag", value_name = "SLUG")]
    tags: Vec<String>,

    /// Filter tests by package name (exact match).
    #[arg(long = "package", value_name = "NAME")]
    filter_package: Option<String>,

    /// Filter tests by target kind and optional name.
    /// Format: kind or kind:name (e.g., "test" or "test:crypto_vectors").
    #[arg(long = "target", value_name = "KIND[:NAME]")]
    filter_target: Option<String>,

    /// Filter tests by origin type.
    /// Valid values: rustdoc, external_yaml.
    #[arg(long = "origin", value_name = "TYPE")]
    filter_origin: Option<String>,

    /// Test discovery method: source (default), rustdoc, auto.
    ///
    /// - `source`: Parse Rust source files directly (fast, no nightly required)
    /// - `rustdoc`: Use pre-built rustdoc JSON files (deprecated)
    /// - `auto`: Try source first, fall back to rustdoc if no tests found
    #[arg(long, short = 'd', default_value = "source")]
    discovery: String,
}

/// Arguments for the `lint` subcommand.
#[derive(Parser)]
struct LintArgs {
    /// Path to the workspace root. Defaults to current directory.
    #[arg(long, short = 'p')]
    path: Option<String>,

    /// Output format: human (default), json
    #[arg(long, short = 'f', default_value = "human")]
    format: String,

    /// Path to a custom lint configuration file (not yet implemented).
    #[arg(long, short = 'c')]
    config: Option<String>,

    /// Treat warnings as errors.
    #[arg(long)]
    warnings_as_errors: bool,

    /// Only check for test existence (stub for future validation).
    #[arg(long)]
    check_tests: bool,

    /// Test discovery method: source (default), rustdoc, auto.
    ///
    /// - `source`: Parse Rust source files directly (fast, no nightly required)
    /// - `rustdoc`: Use pre-built rustdoc JSON files (requires `cargo test-catalog build`)
    /// - `auto`: Try source first, fall back to rustdoc if no tests found
    #[arg(long, short = 'd', default_value = "source")]
    discovery: String,
}

/// Arguments for the `results` subcommand.
///
/// Export test results in various formats with catalog metadata.
#[derive(Parser)]
struct ResultsArgs {
    /// Path to the workspace root. Defaults to current directory.
    #[arg(long, short = 'p')]
    path: Option<String>,

    /// Output format: json (default), junit (JUnit XML).
    ///
    /// Supported formats:
    /// - `json`: Structured JSON with full metadata and retry counts
    /// - `junit` or `junit-xml`: Standard JUnit XML for CI systems
    #[arg(long, short = 'f', default_value = "json")]
    format: String,

    /// Output file path. Defaults to stdout.
    #[arg(long, short = 'o')]
    out: Option<String>,

    /// Name for the test suite in JUnit XML output.
    ///
    /// This is used as the `name` attribute on the `<testsuite>` element.
    /// Defaults to "cargo-test-catalog".
    #[arg(long, default_value = "cargo-test-catalog")]
    suite_name: String,

    /// Include a demo result set for testing.
    ///
    /// When set, generates example test results instead of reading from input.
    /// Useful for validating output format and CI integration.
    #[arg(long)]
    demo: bool,
}

/// Arguments for the `stats` subcommand.
///
/// Display statistics about the test suite.
#[derive(Parser)]
struct StatsArgs {
    /// Path to the workspace root. Defaults to current directory.
    #[arg(long, short = 'p')]
    path: Option<String>,

    /// Output format: human (default), json
    #[arg(long, short = 'f', default_value = "human")]
    format: String,

    /// Test discovery method: source (default), rustdoc, auto.
    ///
    /// - `source`: Parse Rust source files directly (fast, no nightly required)
    /// - `rustdoc`: Use pre-built rustdoc JSON files (requires `cargo test-catalog build`)
    /// - `auto`: Try source first, fall back to rustdoc if no tests found
    #[arg(long, short = 'd', default_value = "source")]
    discovery: String,
}

/// Arguments for the `nextest-filter` subcommand.
///
/// Generate nextest filter expressions from catalog queries. The output can be
/// passed directly to `cargo nextest run -E "<filter>"`.
#[derive(Parser)]
struct NextestFilterArgs {
    /// Path to the workspace root. Defaults to current directory.
    #[arg(long, short = 'p')]
    path: Option<String>,

    /// Filter tests by tag (repeatable, uses AND semantics).
    ///
    /// Multiple `--tag` flags require ALL tags to be present on a test.
    /// Example: `--tag slow --tag integration` matches tests with both tags.
    #[arg(long, short = 't')]
    tag: Vec<String>,

    /// Filter tests by package name (exact match).
    #[arg(long)]
    package: Option<String>,

    /// Include only external YAML tests (tests with `ext::` prefix).
    ///
    /// This is mutually exclusive with `--rustdoc-only`.
    #[arg(long, conflicts_with = "rustdoc_only")]
    external_only: bool,

    /// Include only rustdoc-discovered tests (excludes external YAML tests).
    ///
    /// This is mutually exclusive with `--external-only`.
    #[arg(long, conflicts_with = "external_only")]
    rustdoc_only: bool,

    /// Path to discover external YAML test definitions.
    ///
    /// If provided, YAML test definition files will be discovered from this
    /// directory and included in the filter generation.
    #[arg(long)]
    yaml_path: Option<String>,
}

fn main() -> ExitCode {
    // Handle cargo subcommand invocation style.
    // When invoked as `cargo test-catalog build`, cargo passes:
    //   argv[0] = "cargo-test-catalog"
    //   argv[1] = "test-catalog"
    //   argv[2] = "build"
    // We need to filter out the redundant "test-catalog" argument.
    let args: Vec<String> = std::env::args().collect();
    let filtered_args: Vec<String> = if args.len() > 1 && args[1] == "test-catalog" {
        // Remove the "test-catalog" argument when invoked via cargo
        std::iter::once(args[0].clone()).chain(args.into_iter().skip(2)).collect()
    } else {
        args
    };

    let cli = match Cli::try_parse_from(filtered_args) {
        Ok(cli) => cli,
        Err(e) => {
            // Let clap handle the error display (including --help and --version)
            e.exit();
        }
    };

    let result = run_command(cli.command, cli.config);

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            // Check if this is a LintExitError - if so, return the appropriate
            // exit code without printing an error message (diagnostics were already printed)
            if let Some(lint_err) = e.downcast_ref::<LintExitError>() {
                return ExitCode::from(lint_err.code as u8);
            }

            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Execute the given command and return the result.
///
/// The `config_path` argument allows overriding the default configuration file
/// discovery. If `None`, the tool looks for `test_catalog.toml` in the workspace root.
fn run_command(command: Commands, config_path: Option<String>) -> anyhow::Result<()> {
    match command {
        Commands::Build(args) => run_build(args, config_path),
        Commands::List(args) => run_list(args, config_path),
        Commands::Export(args) => run_export(args, config_path),
        Commands::Lint(args) => run_lint(args, config_path),
        Commands::Stats(args) => run_stats(args, config_path),
        Commands::NextestFilter(args) => run_nextest_filter(args, config_path),
        Commands::Results(args) => run_results(args, config_path),
    }
}

/// Load configuration for a command, using the workspace path for discovery.
///
/// This helper function resolves the workspace path and loads the configuration,
/// handling the common pattern across all commands.
fn load_command_config(
    workspace_path: Option<&str>,
    config_override: Option<&str>,
) -> anyhow::Result<(PathBuf, TestCatalogConfig)> {
    // Resolve the workspace path first
    let workspace = match workspace_path {
        Some(path) => {
            let path = PathBuf::from(path);
            std::fs::canonicalize(&path)
                .with_context(|| format!("Failed to resolve workspace path: {}", path.display()))?
        }
        None => std::env::current_dir().context("Failed to get current directory")?,
    };

    // Load configuration
    let config = config::load_config(&workspace, config_override.map(std::path::Path::new))?;

    Ok((workspace, config))
}

/// Build the test catalog from workspace sources.
///
/// This command invokes `cargo +nightly rustdoc` with appropriate flags to generate
/// JSON documentation for test targets. The JSON output is used to build a structured
/// test catalog for the workspace.
fn run_build(args: BuildArgs, config_path: Option<String>) -> anyhow::Result<()> {
    // DEPRECATION WARNING
    eprintln!("╭─────────────────────────────────────────────────────────────────────╮");
    eprintln!("│ DEPRECATION WARNING: The 'build' command is deprecated.            │");
    eprintln!("│                                                                     │");
    eprintln!("│ All commands now use source-based discovery by default, which      │");
    eprintln!("│ parses Rust source files directly and doesn't require running      │");
    eprintln!("│ 'cargo test-catalog build' first.                                  │");
    eprintln!("│                                                                     │");
    eprintln!("│ You can safely skip the build step and use commands like:          │");
    eprintln!("│   cargo test-catalog list                                          │");
    eprintln!("│   cargo test-catalog export                                        │");
    eprintln!("│   cargo test-catalog stats                                         │");
    eprintln!("│                                                                     │");
    eprintln!("│ If you need rustdoc-based discovery, use --discovery rustdoc.      │");
    eprintln!("╰─────────────────────────────────────────────────────────────────────╯");
    eprintln!();

    // Load configuration (for future use with toolchain channel)
    let (_workspace, catalog_config) =
        load_command_config(args.path.as_deref(), config_path.as_deref())?;

    // Note: catalog_config.toolchain_channel() could be used here in the future
    // to override the nightly toolchain detection
    let _ = &catalog_config; // Silence unused warning until toolchain support is added

    let build_config = build::BuildConfig::new(args.path.map(PathBuf::from), args.force);

    let result = build::execute_build(&build_config)?;

    // Print summary
    println!(
        "\nBuild complete. Generated {} JSON file(s).",
        result.json_files.len()
    );

    Ok(())
}

/// List tests from the catalog with optional filtering.
///
/// This command reads rustdoc JSON files from the workspace's target/doc/ directory,
/// discovers all test functions, and displays them in the specified format.
///
/// Before running this command, ensure you have run `cargo test-catalog build` to
/// generate the rustdoc JSON files.
fn run_list(args: ListArgs, config_path: Option<String>) -> anyhow::Result<()> {
    // Load configuration
    let (_workspace, catalog_config) =
        load_command_config(args.path.as_deref(), config_path.as_deref())?;

    // Determine output format: CLI flag takes precedence over config default
    let format_str = if args.format != "table" {
        // User explicitly specified a format on the command line
        args.format.clone()
    } else {
        // Use config default if available, otherwise use CLI default
        catalog_config.output_format().map(String::from).unwrap_or(args.format.clone())
    };

    // Parse the output format using the FromStr trait implementation
    let format: list::OutputFormat = format_str.parse()?;

    // Parse the discovery method
    let discovery: list::DiscoveryMethod = args.discovery.parse()?;

    // Warn about deprecated rustdoc discovery
    if matches!(discovery, list::DiscoveryMethod::Rustdoc) {
        eprintln!("Warning: rustdoc discovery is deprecated. Consider using --discovery source.");
    }

    // Warn about unimplemented filters
    if args.crate_name.is_some() || args.module.is_some() || args.name.is_some() {
        eprintln!("Note: Filter options (--crate-name, --module, --name) are not yet implemented.");
    }

    // Parse filter configuration from CLI arguments
    let filter_config = FilterConfig::from_cli_args(
        args.tags,
        args.filter_package,
        args.filter_target,
        args.filter_origin,
    )?;

    let list_config = list::ListConfig::new_with_discovery(
        args.path.map(PathBuf::from),
        format,
        args.long,
        filter_config,
        None, // yaml_path
        discovery,
    );

    let result = list::execute_list(&list_config)?;

    // Print summary to stderr (so it doesn't interfere with formatted output)
    eprintln!(
        "Listed {} test entries from {} crate(s).",
        result.entry_count, result.crates_processed
    );

    Ok(())
}

/// Export the test catalog to the specified format.
///
/// This command reads rustdoc JSON files from the workspace's target/doc/ directory,
/// discovers all test functions, and exports them as a structured catalog.
///
/// Before running this command, ensure you have run `cargo test-catalog build` to
/// generate the rustdoc JSON files.
fn run_export(args: ExportArgs, config_path: Option<String>) -> anyhow::Result<()> {
    // Load configuration
    let (_workspace, catalog_config) =
        load_command_config(args.path.as_deref(), config_path.as_deref())?;

    // Determine output format: CLI flag takes precedence over config default
    let format_str = if args.format != "json" {
        // User explicitly specified a format on the command line
        args.format.clone()
    } else {
        // Use config default if available, otherwise use CLI default
        catalog_config.output_format().map(String::from).unwrap_or(args.format.clone())
    };

    // Parse the discovery method
    let discovery: list::DiscoveryMethod = args.discovery.parse()?;

    // Warn about deprecated rustdoc discovery
    if matches!(discovery, list::DiscoveryMethod::Rustdoc) {
        eprintln!("Warning: rustdoc discovery is deprecated. Consider using --discovery source.");
    }

    // Parse filter configuration from CLI arguments
    let filter_config = FilterConfig::from_cli_args(
        args.tags,
        args.filter_package,
        args.filter_target,
        args.filter_origin,
    )?;

    let export_config = export::ExportConfig::new_with_discovery(
        args.path.map(PathBuf::from),
        args.out.map(PathBuf::from),
        format_str,
        None, // Toolchain info could be added in the future
        filter_config,
        None, // yaml_path
        discovery,
    );

    let result = export::execute_export(&export_config)?;

    // Print summary to stderr (so it doesn't interfere with JSON output to stdout)
    if result.output_path.is_some() {
        // Output went to a file, we can print to stdout
        println!(
            "\nExport complete. Wrote {} test entries from {} crate(s).",
            result.entry_count, result.crates_processed
        );
        if let Some(path) = &result.output_path {
            println!("Output: {}", path.display());
        }
    } else {
        // Output went to stdout, print summary to stderr
        eprintln!(
            "\nExport complete. Wrote {} test entries from {} crate(s).",
            result.entry_count, result.crates_processed
        );
    }

    Ok(())
}

/// Discover tests from source files and convert to catalog entries.
///
/// This parses Rust source files directly using `syn`, which works without
/// nightly Rust and can access tests in `#[cfg(test)]` modules.
fn discover_tests_from_source_for_lint(
    workspace_path: &std::path::Path,
) -> anyhow::Result<Vec<catalog::CatalogEntry>> {
    use rust_discovery::{SourceDiscoveryConfig, discover_tests_from_source};

    let config = SourceDiscoveryConfig::default();
    let tests = discover_tests_from_source(workspace_path, &config)?;

    // Convert SourceTestInfo to CatalogEntry
    let entries: Vec<catalog::CatalogEntry> = tests
        .into_iter()
        .map(|test: rust_discovery::SourceTestInfo| {
            let test_fn = test.to_test_function();
            catalog::CatalogEntry::from_test_function(
                test_fn, "unknown", // Package name not available from source parsing
                "lib",     // Assume lib target
                "unknown", // Target name not available
            )
        })
        .collect();

    Ok(entries)
}

/// Discover tests from rustdoc JSON files and convert to catalog entries.
///
/// This uses pre-generated rustdoc JSON files, which require running
/// `cargo test-catalog build` first (with nightly Rust).
fn discover_tests_from_rustdoc_for_lint(
    workspace_path: &std::path::Path,
) -> anyhow::Result<Vec<catalog::CatalogEntry>> {
    let parsed_crates = cargo_test_catalog::parse::parse_all_workspace_json(workspace_path)?;

    if parsed_crates.is_empty() {
        eprintln!(
            "Warning: No rustdoc JSON files found in {}/target/doc/",
            workspace_path.display()
        );
        eprintln!("Make sure to run 'cargo test-catalog build' first to generate JSON files.");
        return Ok(Vec::new());
    }

    cargo_test_catalog::export::extract_catalog_entries(&parsed_crates)
}

/// Lint tests for best practices.
///
/// This command runs lint rules against the test catalog and reports
/// any violations. The exit code reflects the lint results:
/// - 0: No violations found
/// - 1: One or more violations detected
/// - 2: Internal tool error
///
/// Warnings are treated as violations by default (exit code 1). Use
/// `--warnings-as-errors` to treat warnings with the same severity as errors
/// for CI enforcement purposes.
fn run_lint(args: LintArgs, config_path: Option<String>) -> anyhow::Result<()> {
    use lint::output::{OutputFormat, format_diagnostics};
    use lint::{LintExitCode, Linter, default_rules};

    // Load configuration
    let (workspace_path, catalog_config) =
        load_command_config(args.path.as_deref(), config_path.as_deref())?;

    // Handle stub flags
    if args.check_tests {
        eprintln!("Note: --check-tests flag is not yet implemented.");
    }

    if args.config.is_some() {
        eprintln!("Note: Lint-specific --config flag is not yet implemented. Using default rules.");
    }

    // Determine output format: CLI flag takes precedence over config default
    let format_str = if args.format != "human" {
        // User explicitly specified a format on the command line
        args.format.clone()
    } else {
        // Use config default if available, otherwise use CLI default
        catalog_config.output_format().map(String::from).unwrap_or(args.format.clone())
    };

    // Parse the output format
    let format: OutputFormat = format_str.parse()?;

    // Determine warnings_as_errors: CLI flag takes precedence over config default
    // CLI flag is explicit (true means treat warnings as errors)
    let warnings_as_errors = args.warnings_as_errors || catalog_config.warnings_as_errors();

    // Discover tests based on the selected method
    let entries = match args.discovery.as_str() {
        "source" => discover_tests_from_source_for_lint(&workspace_path)?,
        "rustdoc" => discover_tests_from_rustdoc_for_lint(&workspace_path)?,
        "auto" => {
            // Try source first, fall back to rustdoc
            let source_entries = discover_tests_from_source_for_lint(&workspace_path)?;
            if source_entries.is_empty() {
                discover_tests_from_rustdoc_for_lint(&workspace_path)?
            } else {
                source_entries
            }
        }
        other => {
            anyhow::bail!(
                "Unknown discovery method '{}'. Valid options: source, rustdoc, auto",
                other
            );
        }
    };

    if entries.is_empty() {
        // No tests found - report this gracefully
        if format == OutputFormat::Human {
            eprintln!("Note: No test functions found in the workspace.");
        }

        let result = lint::LintResult::new();
        let output = format_diagnostics(&result, format);
        print!("{}", output);

        return Ok(());
    }

    // Create linter with default rules
    let mut linter = Linter::new();
    linter.add_rules(default_rules());

    // Run the linter
    let result = linter.run(&entries);

    // Format and output the results
    let output = format_diagnostics(&result, format);
    print!("{}", output);

    // Determine exit code based on results and warnings_as_errors setting
    let exit_code = if result.has_errors {
        LintExitCode::VIOLATIONS
    } else if result.has_warnings && warnings_as_errors {
        // Only treat warnings as errors if the flag is set
        LintExitCode::VIOLATIONS
    } else if result.has_warnings {
        // Warnings present but not treated as errors - still exit with violations
        // This maintains backward compatibility with the existing behavior
        LintExitCode::VIOLATIONS
    } else {
        LintExitCode::SUCCESS
    };

    // If there are violations, we need to exit with a non-zero code
    // We do this by returning an error that will be handled by main()
    if exit_code != LintExitCode::SUCCESS {
        // Use a custom error type that main() can detect
        return Err(LintExitError { code: exit_code }.into());
    }

    Ok(())
}

/// Display statistics about the test suite.
///
/// Shows counts and breakdowns of tests by crate, documentation status,
/// and other metrics.
fn run_stats(args: StatsArgs, config_path: Option<String>) -> anyhow::Result<()> {
    use std::collections::HashMap;

    // Load configuration
    let (workspace_path, _catalog_config) =
        load_command_config(args.path.as_deref(), config_path.as_deref())?;

    // Discover tests based on the selected method
    let entries = match args.discovery.as_str() {
        "source" => discover_tests_from_source_for_lint(&workspace_path)?,
        "rustdoc" => discover_tests_from_rustdoc_for_lint(&workspace_path)?,
        "auto" => {
            let source_entries = discover_tests_from_source_for_lint(&workspace_path)?;
            if source_entries.is_empty() {
                discover_tests_from_rustdoc_for_lint(&workspace_path)?
            } else {
                source_entries
            }
        }
        other => {
            anyhow::bail!(
                "Unknown discovery method '{}'. Valid options: source, rustdoc, auto",
                other
            );
        }
    };

    // Compute statistics
    let total_tests = entries.len();

    // Count tests by crate (package)
    let mut by_crate: HashMap<String, usize> = HashMap::new();
    for entry in &entries {
        *by_crate.entry(entry.package.clone()).or_default() += 1;
    }

    // Count documented vs undocumented
    let documented = entries
        .iter()
        .filter(|e| e.summary.is_some() || e.details_markdown.is_some())
        .count();
    let undocumented = total_tests - documented;

    // Count tests with tags
    let mut tag_counts: HashMap<String, usize> = HashMap::new();
    for entry in &entries {
        for tag in &entry.tags {
            *tag_counts.entry(tag.clone()).or_default() += 1;
        }
    }

    // Count ignored tests
    let ignored = entries.iter().filter(|e| e.attrs.ignore).count();

    // Sort crates by test count (descending)
    let mut crate_list: Vec<_> = by_crate.into_iter().collect();
    crate_list.sort_by(|a, b| b.1.cmp(&a.1));

    // Sort tags by count (descending)
    let mut tag_list: Vec<_> = tag_counts.into_iter().collect();
    tag_list.sort_by(|a, b| b.1.cmp(&a.1));

    // Output based on format
    if args.format == "json" {
        let stats = serde_json::json!({
            "total_tests": total_tests,
            "documented": documented,
            "undocumented": undocumented,
            "ignored": ignored,
            "by_crate": crate_list.iter().map(|(k, v)| {
                serde_json::json!({"crate": k, "count": v})
            }).collect::<Vec<_>>(),
            "by_tag": tag_list.iter().map(|(k, v)| {
                serde_json::json!({"tag": k, "count": v})
            }).collect::<Vec<_>>(),
        });
        println!("{}", serde_json::to_string_pretty(&stats)?);
    } else {
        // Human-readable format
        println!("Test Suite Statistics");
        println!("=====================");
        println!();
        println!("Total tests: {}", total_tests);
        println!(
            "  Documented:   {} ({:.1}%)",
            documented,
            (documented as f64 / total_tests as f64) * 100.0
        );
        println!(
            "  Undocumented: {} ({:.1}%)",
            undocumented,
            (undocumented as f64 / total_tests as f64) * 100.0
        );
        println!("  Ignored:      {}", ignored);
        println!();
        println!("Tests by crate (top 20):");
        for (crate_name, count) in crate_list.iter().take(20) {
            println!("  {:4} {}", count, crate_name);
        }
        if crate_list.len() > 20 {
            println!("  ... and {} more crates", crate_list.len() - 20);
        }
        println!();
        if !tag_list.is_empty() {
            println!("Tests by tag:");
            for (tag, count) in tag_list.iter().take(10) {
                println!("  {:4} @{}", count, tag);
            }
            if tag_list.len() > 10 {
                println!("  ... and {} more tags", tag_list.len() - 10);
            }
        }
    }

    Ok(())
}

/// Generate a nextest filter expression from catalog queries.
///
/// This command queries the test catalog based on the provided filters
/// and generates a nextest-compatible filter expression. The output
/// is a single line that can be used with `cargo nextest run -E`.
///
/// # Example
///
/// ```bash
/// cargo nextest run -E "$(cargo test-catalog nextest-filter --tag slow)"
/// ```
fn run_nextest_filter(args: NextestFilterArgs, config_path: Option<String>) -> anyhow::Result<()> {
    use cargo_test_catalog::catalog::Origin;

    // Load configuration
    let (workspace_path, catalog_config) =
        load_command_config(args.path.as_deref(), config_path.as_deref())?;

    // Determine origin filter based on flags
    let origin_filter = if args.external_only {
        Some(Origin::ExternalYaml)
    } else if args.rustdoc_only {
        Some(Origin::Rustdoc)
    } else {
        None
    };

    // Determine YAML path: CLI flag takes precedence over config default
    let yaml_path = args.yaml_path.map(PathBuf::from).or_else(|| {
        // Use config default if no explicit path provided
        Some(workspace_path.join(catalog_config.yaml_tests_dir()))
    });

    // Build the configuration
    let nextest_config = nextest_filter::NextestFilterConfig {
        workspace_path,
        tags: args.tag,
        package: args.package,
        origin: origin_filter,
        yaml_path,
    };

    // Execute the nextest-filter command
    let filter_expr = nextest_filter::run_nextest_filter(&nextest_config)?;

    // Output the filter expression (single line, no trailing newline for shell substitution)
    print!("{}", filter_expr);

    Ok(())
}

/// Export test results in various formats.
///
/// This command transforms test execution results into structured formats
/// for CI integration and reporting. It supports JSON (with full metadata)
/// and JUnit XML (for CI systems like Jenkins, GitHub Actions).
///
/// # Formats
///
/// - **JSON**: Includes test ID, status, duration, stdout/stderr paths, retry count,
///   and catalog metadata (tags, owner, package).
/// - **JUnit XML**: Standard JUnit format with testsuite/testcase elements,
///   failure messages, and skip reasons.
fn run_results(args: ResultsArgs, config_path: Option<String>) -> anyhow::Result<()> {
    // Load configuration (for potential future use)
    let (_workspace, _catalog_config) =
        load_command_config(args.path.as_deref(), config_path.as_deref())?;

    // Parse output format
    let format: ResultsFormat = args.format.parse().map_err(|e: String| anyhow::anyhow!(e))?;

    // Build results - for now we support a demo mode that generates example results
    let results = if args.demo {
        create_demo_results()
    } else {
        // Without input file support (which would be added in a future iteration),
        // we return empty results
        eprintln!(
            "Note: Input file support is not yet implemented. Use --demo for example output."
        );
        TestResults::new()
    };

    // Generate output in the requested format
    let output = match format {
        ResultsFormat::Json => results.to_json()?,
        ResultsFormat::JunitXml => results.to_junit_xml(&args.suite_name),
    };

    // Write to file or stdout
    if let Some(out_path) = &args.out {
        std::fs::write(out_path, &output)
            .with_context(|| format!("Failed to write results to {}", out_path))?;
        eprintln!("Wrote {} entries to {}", results.len(), out_path);
    } else {
        print!("{}", output);
    }

    Ok(())
}

/// Create demo test results for testing the output formats.
///
/// This generates a representative set of test results with different statuses,
/// metadata, and edge cases for validating CI integration.
fn create_demo_results() -> TestResults {
    let mut results = TestResults::new();

    // Passed test with metadata
    results.add_entry(TestResultEntry {
        result: TestResult {
            id: "ext/api_smoke".to_string(),
            status: TestStatus::Passed,
            duration_ms: 150,
            stdout_path: Some("/tmp/logs/api_smoke.stdout".into()),
            stderr_path: Some("/tmp/logs/api_smoke.stderr".into()),
            retry_count: 0,
            message: None,
        },
        tags: vec!["api".to_string(), "smoke".to_string()],
        owner: Some("platform-team".to_string()),
        package: "external".to_string(),
    });

    // Failed test with retry count
    results.add_entry(TestResultEntry {
        result: TestResult {
            id: "ext/db_migration".to_string(),
            status: TestStatus::Failed,
            duration_ms: 500,
            stdout_path: Some("/tmp/logs/db_migration.stdout".into()),
            stderr_path: Some("/tmp/logs/db_migration.stderr".into()),
            retry_count: 2,
            message: Some("Exit code: 1".to_string()),
        },
        tags: vec!["database".to_string(), "integration".to_string()],
        owner: Some("data-team".to_string()),
        package: "external".to_string(),
    });

    // Skipped test
    results.add_entry(TestResultEntry {
        result: TestResult {
            id: "ext/legacy_feature".to_string(),
            status: TestStatus::Skipped,
            duration_ms: 0,
            stdout_path: None,
            stderr_path: None,
            retry_count: 0,
            message: Some("Test is ignored".to_string()),
        },
        tags: vec!["legacy".to_string()],
        owner: None,
        package: "external".to_string(),
    });

    // Timed out test
    results.add_entry(TestResultEntry {
        result: TestResult {
            id: "ext/slow_integration".to_string(),
            status: TestStatus::TimedOut,
            duration_ms: 30000,
            stdout_path: Some("/tmp/logs/slow_integration.stdout".into()),
            stderr_path: Some("/tmp/logs/slow_integration.stderr".into()),
            retry_count: 1,
            message: Some("Test timed out after 30000ms".to_string()),
        },
        tags: vec!["slow".to_string(), "integration".to_string()],
        owner: Some("platform-team".to_string()),
        package: "external".to_string(),
    });

    results
}

/// Error type for lint exit codes.
///
/// This error is used to signal to main() that the lint command should
/// exit with a specific exit code, without printing an additional error message.
#[derive(Debug)]
struct LintExitError {
    code: i32,
}

impl std::fmt::Display for LintExitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Lint violations found")
    }
}

impl std::error::Error for LintExitError {}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    /// Verify that the CLI definition is valid and can be built.
    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }

    /// Verify that --help can be generated without panicking.
    #[test]
    fn help_text_can_be_generated() {
        let mut cmd = Cli::command();
        let mut buffer = Vec::new();
        cmd.write_help(&mut buffer).unwrap();
        let help = String::from_utf8(buffer).unwrap();
        assert!(help.contains("test catalog"));
    }
}
