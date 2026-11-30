// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CLI surface for browser profile management commands.
#![allow(clippy::disallowed_methods)] // CLI is allowed to print to stdout/stderr

use agent_browser_profiles::{
    AuthMethod, AuthenticatedOrigin, LoginExpectation, ProfileMetadata, SourceBrowserProfile,
    load_profile, resolve_base_dir, resolve_profile_dir, validate_profile_name,
};
use agent_browser_profiles_utils::cookie_check::{self, CookieVerification};
use anyhow::{Context, Result};
use browser_credentials_migration::{
    BrowserFamily, Cookie, CookieReader, chromium::ChromiumCookieStore, discover_browsers,
    firefox::FirefoxCookieStore, migrate_cookies, migrate_cookies_decrypted,
};
use chrono::Utc;
use clap::{Args, Subcommand};
use crossterm::style::Stylize;
use serde_json::json;
use std::path::{Path, PathBuf};

/// AI and webmail service domains used for cookie discovery and migration.
const AI_SERVICE_DOMAINS: &[(&str, &[&str])] = &[
    ("ChatGPT", &[".chatgpt.com", ".openai.com"]),
    ("Claude", &[".claude.ai"]),
    ("Gemini", &[".google.com"]),
    ("Grok", &[".x.com", ".twitter.com", ".grok.com"]),
    ("Gmail", &[".google.com", "mail.google.com"]),
    (
        "Yahoo",
        &[
            ".yahoo.com",
            "mail.yahoo.com",
            "login.yahoo.com",
            ".yahoo.net",
        ],
    ),
    (
        "Outlook",
        &[
            ".live.com",
            "outlook.live.com",
            "login.live.com",
            ".account.live.com",
            "account.live.com",
            ".microsoft.com",
            "account.microsoft.com",
            ".microsoftonline.com",
            "login.microsoftonline.com",
            ".office.com",
            "outlook.office.com",
        ],
    ),
];

/// Known services for cookie verification (display name to verification key).
const KNOWN_SERVICES: &[&str] = &[
    "ChatGPT", "Claude", "Gemini", "Grok", "Gmail", "Yahoo", "Outlook",
];

#[derive(Debug, Clone, Args)]
#[command(name = "browser-profiles")]
pub struct BrowserProfilesArgs {
    /// Emit JSON instead of human output
    #[arg(long)]
    pub json: bool,

    #[command(subcommand)]
    pub command: BrowserProfileCommands,
}

#[derive(Debug, Clone, Subcommand)]
pub enum BrowserProfileCommands {
    /// List all agent browser profiles
    List,

    /// Show detailed info about a profile
    Show {
        /// Profile name (default: "default")
        #[arg(default_value = "default")]
        name: String,
    },

    /// Create a new browser profile
    Create {
        /// Profile name (lowercase slug)
        name: String,

        /// Import cookies from an installed browser (format: "Browser:Profile", e.g. "Chrome:Default")
        #[arg(long = "import-from")]
        import_from: Option<String>,
    },

    /// Delete a browser profile and all its data
    Delete {
        /// Profile name
        name: String,

        /// Skip confirmation prompt
        #[arg(long, short)]
        force: bool,
    },

    /// Open a browser window to log in to AI services directly
    Login {
        /// Profile name (default: "default")
        #[arg(long, default_value = "default")]
        profile: String,

        /// Open a specific URL
        #[arg(long)]
        url: Option<String>,

        /// Open login pages for specific services (comma-separated: chatgpt,claude,gemini,grok)
        #[arg(long, value_delimiter = ',')]
        services: Option<Vec<String>>,
    },

    /// Import cookies from an installed browser into an agent profile
    #[command(name = "import-cookies")]
    ImportCookies {
        /// Target agent profile (default: "default")
        #[arg(long, default_value = "default")]
        profile: String,

        /// Source browser and profile (format: "Browser:Profile", e.g. "Chrome:Default")
        #[arg(long = "from")]
        from: Option<String>,

        /// Only import cookies for specific services (comma-separated)
        #[arg(long, value_delimiter = ',')]
        services: Option<Vec<String>>,

        /// Show what would be imported without writing
        #[arg(long)]
        dry_run: bool,
    },

    /// Copy cookies between two agent profiles (or explicit Chromium
    /// cookie-store directories)
    #[command(name = "copy-cookies")]
    CopyCookies {
        /// Source agent profile name (mutually exclusive with --from-path)
        #[arg(long, conflicts_with = "from_path")]
        from: Option<String>,

        /// Target agent profile name (mutually exclusive with --to-path)
        #[arg(long, conflicts_with = "to_path")]
        to: Option<String>,

        /// Explicit source Chromium cookie-store directory (the directory that
        /// contains `Cookies` / `Network/Cookies`). Bypasses profile-name
        /// resolution — useful for migrating a standalone-chromium login into an
        /// Electron automation session, and for integration tests.
        #[arg(long = "from-path")]
        from_path: Option<PathBuf>,

        /// Explicit target Chromium cookie-store directory.
        #[arg(long = "to-path")]
        to_path: Option<PathBuf>,

        /// Only copy cookies for specific services (comma-separated)
        #[arg(long, value_delimiter = ',')]
        services: Option<Vec<String>>,

        /// Decrypt Chromium v10 (Linux basic/"peanuts") cookie values and write
        /// them as plaintext. Needed when the target browser runs OSCrypt in
        /// plaintext mode (e.g. Electron with `--password-store=basic`) and so
        /// cannot decrypt the source's v10 blobs.
        #[arg(long)]
        decrypt: bool,

        /// Show what would be copied without writing
        #[arg(long)]
        dry_run: bool,
    },

    /// Discover installed browsers and their AI service cookies
    Discover,
}

impl BrowserProfilesArgs {
    pub async fn run(self) -> Result<()> {
        match self.command {
            BrowserProfileCommands::List => cmd_list(self.json),
            BrowserProfileCommands::Show { name } => cmd_show(&name, self.json),
            BrowserProfileCommands::Create { name, import_from } => {
                cmd_create(&name, import_from.as_deref(), self.json)
            }
            BrowserProfileCommands::Delete { name, force } => cmd_delete(&name, force, self.json),
            BrowserProfileCommands::Login {
                profile,
                url,
                services,
            } => cmd_login(&profile, url.as_deref(), services.as_deref()).await,
            BrowserProfileCommands::ImportCookies {
                profile,
                from,
                services,
                dry_run,
            } => cmd_import_cookies(
                &profile,
                from.as_deref(),
                services.as_deref(),
                dry_run,
                self.json,
            ),
            BrowserProfileCommands::CopyCookies {
                from,
                to,
                from_path,
                to_path,
                services,
                decrypt,
                dry_run,
            } => cmd_copy_cookies(
                from.as_deref(),
                to.as_deref(),
                from_path.as_deref(),
                to_path.as_deref(),
                services.as_deref(),
                decrypt,
                dry_run,
                self.json,
            ),
            BrowserProfileCommands::Discover => cmd_discover(self.json),
        }
    }
}

// ---------------------------------------------------------------------------
// list
// ---------------------------------------------------------------------------

fn cmd_list(json_output: bool) -> Result<()> {
    let base_dir = resolve_base_dir()?;
    let mut profiles = Vec::new();

    if base_dir.exists() {
        for entry in std::fs::read_dir(&base_dir)? {
            let entry = entry?;
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            match load_profile(&path) {
                Ok(profile) => profiles.push(profile),
                Err(e) => {
                    let name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_else(|| "unknown".to_string());
                    eprintln!("Warning: skipping profile '{}': {}", name, e);
                }
            }
        }
    }

    profiles.sort_by(|a, b| a.name.cmp(&b.name));

    if json_output {
        let payload: Vec<_> = profiles
            .iter()
            .map(|p| {
                let cookie_results = cookie_check::verify_profile_cookies(&p.path, KNOWN_SERVICES);
                let active_services: Vec<&str> = cookie_results
                    .iter()
                    .filter(|(_, status)| status.is_authenticated())
                    .map(|(name, _)| name.as_str())
                    .collect();
                json!({
                    "name": p.name,
                    "path": p.path.display().to_string(),
                    "services": active_services,
                    "created_at": p.metadata.created_at.to_rfc3339(),
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "profiles": payload }))?
        );
        return Ok(());
    }

    if profiles.is_empty() {
        println!("No browser profiles found.");
        println!(
            "  Create one with: {}",
            "ah browser-profiles create <name>".green()
        );
        return Ok(());
    }

    println!("{:<16} {:<28} CREATED", "NAME", "SERVICES");
    for p in &profiles {
        let cookie_results = cookie_check::verify_profile_cookies(&p.path, KNOWN_SERVICES);
        let active_services: Vec<&str> = cookie_results
            .iter()
            .filter(|(_, status)| status.is_authenticated())
            .map(|(name, _)| name.as_str())
            .collect();
        let services_str = if active_services.is_empty() {
            "(none)".to_string()
        } else {
            active_services.join(", ")
        };
        let created = p.metadata.created_at.format("%Y-%m-%d").to_string();
        println!("{:<16} {:<28} {}", p.name, services_str, created);
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// show
// ---------------------------------------------------------------------------

fn cmd_show(name: &str, json_output: bool) -> Result<()> {
    let profile_dir = resolve_profile_dir(Some(name))?;
    let profile =
        load_profile(&profile_dir).with_context(|| format!("Failed to load profile '{name}'"))?;

    let cookie_results = cookie_check::verify_profile_cookies(&profile.path, KNOWN_SERVICES);

    if json_output {
        let services: Vec<_> = cookie_results
            .iter()
            .map(|(svc, status)| {
                json!({
                    "service": svc,
                    "authenticated": status.is_authenticated(),
                    "status": format!("{:?}", status),
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "name": profile.name,
                "path": profile.path.display().to_string(),
                "schema_version": profile.metadata.schema_version,
                "created_at": profile.metadata.created_at.to_rfc3339(),
                "updated_at": profile.metadata.updated_at.to_rfc3339(),
                "description": profile.metadata.description,
                "created_by": profile.metadata.created_by,
                "login_expectations": profile.metadata.login_expectations,
                "authenticated_origins": profile.metadata.authenticated_origins,
                "platform_bindings": profile.metadata.platform_bindings,
                "fingerprint": profile.metadata.fingerprint,
                "human_cadence_defaults": profile.metadata.human_cadence_defaults,
                // Normalized, as `ah browser` enforces them; a malformed
                // block is reported rather than hidden.
                "site_modes": match profile.metadata.site_policy() {
                    Ok(policy) => policy.to_wire_json(),
                    Err(err) => json!({ "error": err.to_string() }),
                },
                "services": services,
            }))?
        );
        return Ok(());
    }

    println!("Profile: {}", profile.name.as_str().green());
    println!("Path:    {}", profile.path.display());
    println!("Schema:  v{}", profile.metadata.schema_version);
    println!(
        "Created: {}",
        profile.metadata.created_at.format("%Y-%m-%dT%H:%M:%SZ")
    );
    if let Some(desc) = &profile.metadata.description {
        println!("Desc:    {}", desc);
    }

    if !profile.metadata.platform_bindings.is_empty() {
        println!();
        println!("Platform bindings:");
        for binding in &profile.metadata.platform_bindings {
            let instance = binding.instance.as_deref().unwrap_or("-");
            let display = binding.display_name.as_deref().unwrap_or("");
            println!(
                "  {:<12} {:<24} {} {}",
                binding.platform, instance, binding.account_identifier, display
            );
        }
    }

    if !profile.metadata.authenticated_origins.is_empty() {
        println!();
        println!("Authenticated origins:");
        for (origin, info) in &profile.metadata.authenticated_origins {
            println!(
                "  {:<40} {:?} at {}",
                origin,
                info.method,
                info.last_authenticated_at.format("%Y-%m-%dT%H:%M:%SZ")
            );
        }
    }

    if let Some(fp) = &profile.metadata.fingerprint {
        println!();
        println!("Fingerprint:");
        println!("  user-agent: {}", fp.user_agent);
        println!("  viewport:   {}x{}", fp.viewport.width, fp.viewport.height);
        println!("  locale:     {}", fp.locale);
        println!("  timezone:   {}", fp.timezone);
        println!("  platform:   {}", fp.platform);
    }

    if let Some(hc) = &profile.metadata.human_cadence_defaults {
        println!();
        println!("Human cadence defaults:");
        if let Some(typing) = &hc.typing {
            let preset = typing.preset.as_deref().unwrap_or("-");
            println!(
                "  typing: preset={} target_wpm={:?} jitter={:?}",
                preset, typing.target_wpm, typing.jitter
            );
        }
        if let Some(mouse) = &hc.mouse {
            let curve = mouse.curve.as_deref().unwrap_or("-");
            println!(
                "  mouse:  curve={} overshoot_rate={:?}",
                curve, mouse.overshoot_rate
            );
        }
    }

    if profile.metadata.extra.contains_key(agent_browser_profiles::SITE_MODES_KEY) {
        println!();
        match profile.metadata.site_policy() {
            Ok(policy) => {
                println!("Site modes (default: {}):", policy.default_mode());
                for rule in policy.rules() {
                    println!("  {:<40} {}", rule.site, rule.mode);
                }
            }
            Err(err) => {
                println!("Site modes: {} {}", "invalid:".red(), err);
                println!("  `ah browser` refuses this profile until siteModes is fixed.");
            }
        }
    }

    println!();
    println!("Service cookies:");
    for (service, status) in &cookie_results {
        let (icon, label) = match status {
            CookieVerification::Verified => ("✓".to_string().green().to_string(), "authenticated"),
            CookieVerification::NoSessionCookies => {
                ("✗".to_string().red().to_string(), "no session cookies")
            }
            CookieVerification::NoCookieDb => {
                ("✗".to_string().red().to_string(), "no cookie database")
            }
            CookieVerification::CookieDbError(_) => {
                ("✗".to_string().red().to_string(), "cookie db error")
            }
        };
        println!("  {:<10} {} {}", service, icon, label);
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// create
// ---------------------------------------------------------------------------

fn cmd_create(name: &str, import_from: Option<&str>, json_output: bool) -> Result<()> {
    validate_profile_name(name)?;

    let profile_dir = resolve_profile_dir(Some(name))?;
    if profile_dir.join("metadata.json").exists() {
        anyhow::bail!(
            "Profile '{}' already exists at {}",
            name,
            profile_dir.display()
        );
    }

    // Create directory structure
    let chromium_dir = profile_dir.join("browsers").join("chromium").join("Default");
    std::fs::create_dir_all(&chromium_dir)?;

    // Write metadata (v2 schema for new profiles).
    let now = Utc::now();
    let metadata = ProfileMetadata {
        schema_version: agent_browser_profiles::CURRENT_SCHEMA_VERSION,
        profile_name: name.to_string(),
        description: None,
        created_at: now,
        updated_at: now,
        created_by: vec!["ah-cli".to_string(), env!("CARGO_PKG_VERSION").to_string()],
        login_expectations: Vec::new(),
        ..ProfileMetadata::default()
    };
    let metadata_path = profile_dir.join("metadata.json");
    metadata.write_to(&metadata_path).with_context(|| {
        format!(
            "Failed to write profile metadata at {}",
            metadata_path.display()
        )
    })?;
    // A profile created after a site pack was enabled gets its rules.
    crate::browser_site_pack::apply_enabled_pack_rules(&profile_dir)?;

    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "action": "created",
                "name": name,
                "path": profile_dir.display().to_string(),
            }))?
        );
    } else {
        println!(
            "Created profile {} at {}",
            name.green(),
            profile_dir.display()
        );
    }

    // Optionally import cookies
    if let Some(source_spec) = import_from {
        import_from_browser_spec(source_spec, &profile_dir, name, None, false, json_output)?;
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// delete
// ---------------------------------------------------------------------------

fn cmd_delete(name: &str, force: bool, json_output: bool) -> Result<()> {
    let profile_dir = resolve_profile_dir(Some(name))?;
    if !profile_dir.exists() {
        anyhow::bail!("Profile '{}' not found", name);
    }

    if !force {
        eprint!("Delete profile '{}' and all browser data? [y/N] ", name);
        std::io::Write::flush(&mut std::io::stderr())?;
        let mut buf = String::new();
        std::io::stdin().read_line(&mut buf)?;
        if !buf.trim().eq_ignore_ascii_case("y") {
            println!("Cancelled.");
            return Ok(());
        }
    }

    std::fs::remove_dir_all(&profile_dir)?;

    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "action": "deleted",
                "name": name,
            }))?
        );
    } else {
        println!("Deleted profile '{}'.", name);
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// login
// ---------------------------------------------------------------------------

async fn cmd_login(profile: &str, url: Option<&str>, services: Option<&[String]>) -> Result<()> {
    let profile_dir = resolve_profile_dir(Some(profile))?;
    if !profile_dir.exists() {
        anyhow::bail!(
            "Profile '{}' not found. Create it first with: ah browser-profiles create {}",
            profile,
            profile
        );
    }

    let chromium_dir = profile_dir.join("browsers").join("chromium").join("Default");
    std::fs::create_dir_all(&chromium_dir)?;

    // Determine URLs to open
    let urls: Vec<String> = if let Some(explicit_url) = url {
        vec![explicit_url.to_string()]
    } else if let Some(svc_list) = services {
        svc_list.iter().filter_map(|s| service_login_url(s)).collect()
    } else {
        // Default: open a blank page
        vec!["about:blank".to_string()]
    };

    // Build Chromium launch args using the profile's user data dir
    let user_data_dir = profile_dir.join("browsers").join("chromium");

    // Ensure a display is available. On a headless host (no DISPLAY /
    // WAYLAND_DISPLAY) this launches a nested Wayland compositor so the login
    // browser can render; it is held alive for the browser's lifetime.
    let display_session = crate::display_session::DisplaySession::ensure()
        .context("Failed to ensure a display session for the login browser")?;

    println!("Opening browser for profile \"{}\"...", profile.green());
    println!("Log in to any AI services you need, then close the browser window.");
    if display_session.is_nested() {
        println!(
            "Headless host detected: the browser runs inside a nested compositor. \
             View and drive it through the WebUI Inbox login card (the request-scoped \
             remote-view surface)."
        );
    }
    println!();

    let browser_binary = find_chromium_binary();
    let mut cmd = tokio::process::Command::new(&browser_binary);
    cmd.arg(format!("--user-data-dir={}", user_data_dir.display()));
    cmd.arg("--no-first-run");
    cmd.arg("--no-default-browser-check");

    // Point the browser at the (possibly nested) display and, on headless /
    // GPU-less hosts, force software rendering so Chromium starts instead of
    // failing with "Missing X server" or hanging on GPU/zygote init.
    for (key, val) in display_session.env_overrides() {
        match val {
            Some(v) => {
                cmd.env(key, v);
            }
            None => {
                cmd.env_remove(key);
            }
        }
    }
    for flag in display_session.chromium_flags() {
        cmd.arg(flag);
    }

    for u in &urls {
        cmd.arg(u);
    }

    let status = cmd.status().await.with_context(|| {
        format!(
            "Failed to launch browser (tried '{}'). \
             Ensure Chromium or Chrome is installed.",
            browser_binary
        )
    })?;

    println!();
    if status.success() {
        println!("Browser closed. Checking cookies...");
    } else {
        println!("Browser exited with status: {}", status);
    }

    // Show cookie status after login
    let cookie_results = cookie_check::verify_profile_cookies(&profile_dir, KNOWN_SERVICES);
    println!();
    println!("Service cookies after login:");
    for (service, status) in &cookie_results {
        let (icon, label) = match status {
            CookieVerification::Verified => ("✓".to_string().green().to_string(), "authenticated"),
            _ => ("✗".to_string().red().to_string(), "no cookies"),
        };
        println!("  {:<10} {} {}", service, icon, label);
    }

    Ok(())
}

/// Find a Chromium-family browser binary on the system.
pub(crate) fn find_chromium_binary() -> String {
    let candidates = [
        "google-chrome",
        "google-chrome-stable",
        "chromium-browser",
        "chromium",
        "brave-browser",
        // macOS
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
        "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
    ];

    for candidate in candidates {
        if which::which(candidate).is_ok() {
            return candidate.to_string();
        }
    }

    // Default fallback
    "google-chrome".to_string()
}

/// Map service name to its login URL.
fn service_login_url(service: &str) -> Option<String> {
    match service.to_lowercase().as_str() {
        "chatgpt" => Some("https://chatgpt.com".to_string()),
        "claude" => Some("https://claude.ai".to_string()),
        "gemini" => Some("https://gemini.google.com".to_string()),
        "grok" => Some("https://grok.com".to_string()),
        "gmail" => Some("https://mail.google.com".to_string()),
        "yahoo" => Some("https://mail.yahoo.com".to_string()),
        "outlook" => Some("https://outlook.live.com".to_string()),
        _ => {
            eprintln!("Unknown service: {}", service);
            None
        }
    }
}

// ---------------------------------------------------------------------------
// import-cookies
// ---------------------------------------------------------------------------

fn cmd_import_cookies(
    profile: &str,
    from: Option<&str>,
    services: Option<&[String]>,
    dry_run: bool,
    json_output: bool,
) -> Result<()> {
    let profile_dir = resolve_profile_dir(Some(profile))?;
    if !profile_dir.exists() {
        anyhow::bail!(
            "Profile '{}' not found. Create it first with: ah browser-profiles create {}",
            profile,
            profile
        );
    }

    if let Some(source_spec) = from {
        // Non-interactive: import from specified source
        import_from_browser_spec(
            source_spec,
            &profile_dir,
            profile,
            services,
            dry_run,
            json_output,
        )
    } else {
        // Interactive: discover browsers and let user choose
        import_interactive(&profile_dir, profile, services, dry_run, json_output)
    }
}

/// Parse a "Browser:Profile" spec and perform the import.
fn import_from_browser_spec(
    spec: &str,
    target_profile_dir: &std::path::Path,
    target_name: &str,
    services: Option<&[String]>,
    dry_run: bool,
    json_output: bool,
) -> Result<()> {
    let (browser_name, profile_name) = parse_browser_spec(spec)?;
    let browsers = discover_browsers();

    let installation = browsers
        .iter()
        .find(|b| b.name.to_lowercase().contains(&browser_name.to_lowercase()))
        .with_context(|| format!("Browser '{}' not found on this system", browser_name))?;

    let source_profile = installation
        .profiles
        .iter()
        .find(|p| p.name.to_lowercase() == profile_name.to_lowercase())
        .with_context(|| {
            let available: Vec<&str> =
                installation.profiles.iter().map(|p| p.name.as_str()).collect();
            format!(
                "Profile '{}' not found in {}. Available: {}",
                profile_name,
                installation.name,
                available.join(", ")
            )
        })?;

    perform_import(&ImportParams {
        source_path: &source_profile.path,
        source_family: installation.family,
        source_label: &format!("{}/{}", installation.name, source_profile.name),
        source_browser: &installation.name,
        source_profile_name: &source_profile.name,
        target_profile_dir,
        target_name,
        services,
        dry_run,
        json_output,
    })
}

/// Interactive browser selection for import.
fn import_interactive(
    target_profile_dir: &std::path::Path,
    target_name: &str,
    services: Option<&[String]>,
    dry_run: bool,
    json_output: bool,
) -> Result<()> {
    println!("Discovering browsers...");
    println!();

    let browsers = discover_browsers();
    let domains = build_domain_filter(services);
    let domain_refs: Vec<&str> = domains.iter().map(|s| s.as_str()).collect();

    // Collect browser profiles that have AI service cookies
    let mut candidates: Vec<ImportCandidate> = Vec::new();

    for install in &browsers {
        for profile_info in &install.profiles {
            let reader: Box<dyn CookieReader> = match install.family {
                BrowserFamily::Chromium => Box::new(ChromiumCookieStore::new(&profile_info.path)),
                BrowserFamily::Firefox => Box::new(FirefoxCookieStore::new(&profile_info.path)),
                BrowserFamily::Safari => continue,
            };

            if let Ok(cookies) = reader.read_cookies(&domain_refs) {
                if !cookies.is_empty() {
                    candidates.push(ImportCandidate {
                        label: format!("{} / {}", install.name, profile_info.name),
                        browser: install.name.clone(),
                        profile_name: profile_info.name.clone(),
                        path: profile_info.path.clone(),
                        family: install.family,
                        services: detect_services_from_cookies(&cookies),
                    });
                }
            }
        }
    }

    if candidates.is_empty() {
        println!("No browsers found with AI service cookies.");
        println!(
            "  Use {} to log in directly.",
            "ah browser-profiles login".green()
        );
        return Ok(());
    }

    println!("SOURCE BROWSERS WITH AI SERVICE COOKIES:");
    for (i, candidate) in candidates.iter().enumerate() {
        println!(
            "  [{}] {:<30} — {}",
            i + 1,
            candidate.label,
            candidate.services.join(", ")
        );
    }
    println!();

    eprint!("Select source [1]: ");
    std::io::Write::flush(&mut std::io::stderr())?;
    let mut buf = String::new();
    std::io::stdin().read_line(&mut buf)?;
    let selection: usize = buf.trim().parse().unwrap_or(1);

    if selection < 1 || selection > candidates.len() {
        anyhow::bail!("Invalid selection");
    }

    let candidate = &candidates[selection - 1];

    perform_import(&ImportParams {
        source_path: &candidate.path,
        source_family: candidate.family,
        source_label: &candidate.label,
        source_browser: &candidate.browser,
        source_profile_name: &candidate.profile_name,
        target_profile_dir,
        target_name,
        services,
        dry_run,
        json_output,
    })
}

/// A browser profile the interactive import offers.
struct ImportCandidate {
    label: String,
    /// The installation's display name (`Google Chrome`).
    browser: String,
    /// The profile's name within the browser (`Default`).
    profile_name: String,
    path: PathBuf,
    family: BrowserFamily,
    services: Vec<String>,
}

/// Parameters for a cookie import operation.
struct ImportParams<'a> {
    source_path: &'a std::path::Path,
    source_family: BrowserFamily,
    source_label: &'a str,
    /// The source installation's display name, recorded as `browserId`.
    source_browser: &'a str,
    /// The source profile's name, recorded as `displayName`.
    source_profile_name: &'a str,
    target_profile_dir: &'a std::path::Path,
    target_name: &'a str,
    services: Option<&'a [String]>,
    dry_run: bool,
    json_output: bool,
}

/// Perform the actual cookie import from a browser profile to an agent profile.
fn perform_import(params: &ImportParams<'_>) -> Result<()> {
    let domains = build_domain_filter(params.services);
    let domain_refs: Vec<&str> = domains.iter().map(|s| s.as_str()).collect();

    let reader: Box<dyn CookieReader> = match params.source_family {
        BrowserFamily::Chromium => Box::new(ChromiumCookieStore::new(params.source_path)),
        BrowserFamily::Firefox => Box::new(FirefoxCookieStore::new(params.source_path)),
        BrowserFamily::Safari => anyhow::bail!("Safari cookie import is not yet supported"),
    };

    let cookies = reader.read_cookies(&domain_refs)?;

    if params.dry_run {
        if params.json_output {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "dry_run": true,
                    "source": params.source_label,
                    "target": params.target_name,
                    "cookies_found": cookies.len(),
                }))?
            );
        } else {
            println!(
                "Dry run: would import {} cookies from {} → {}",
                cookies.len(),
                params.source_label,
                params.target_name
            );
        }
        return Ok(());
    }

    // Ensure target Chromium directories exist
    let target_chromium_root = params.target_profile_dir.join("browsers").join("chromium");
    let target_chromium_dir = target_chromium_root.join("Default");
    std::fs::create_dir_all(&target_chromium_dir)?;

    let target = ChromiumCookieStore::new(&target_chromium_dir);
    let report = match params.source_family {
        BrowserFamily::Chromium => {
            migrate_cookies_decrypted(reader.as_ref(), &target, &domain_refs)?
        }
        _ => migrate_cookies(reader.as_ref(), &target, &domain_refs)?,
    };
    let root_target = ChromiumCookieStore::new(&target_chromium_root);
    let _ = migrate_cookies(&target, &root_target, &domain_refs);
    sync_profile_metadata_from_cookies(
        params.target_profile_dir,
        params.target_name,
        Some(format!("Imported from {}", params.source_label)),
    );
    record_source_browser_profile(params);
    clear_replaced_session_emails(params.target_profile_dir, &cookies);

    if params.json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "action": "imported",
                "source": params.source_label,
                "target": params.target_name,
                "cookies_written": report.cookies_written,
                "cookies_skipped": report.cookies_skipped,
                "warnings": report.warnings,
            }))?
        );
    } else {
        println!(
            "Imported {} cookies ({} skipped) from {} → {}.",
            report.cookies_written,
            report.cookies_skipped,
            params.source_label,
            params.target_name.green()
        );
        for warning in &report.warnings {
            eprintln!("  Warning: {}", warning);
        }
    }

    Ok(())
}

/// Record where the cookies came from as `sourceBrowserProfile` in the target
/// profile's `metadata.json`, so `ah chat-history backfill` can tell a stale copy
/// from a signed-out account and name the import that refreshes it
/// (`specs/Agent-Browsers/Agent-Browser-Profiles.md`). Best effort, like the
/// metadata sync it follows: a profile whose metadata cannot be read keeps its
/// cookies and gets a warning.
fn record_source_browser_profile(params: &ImportParams<'_>) {
    let metadata_path = params.target_profile_dir.join("metadata.json");
    let mut metadata = match load_profile(params.target_profile_dir) {
        Ok(profile) => profile.metadata,
        Err(e) => {
            eprintln!("  Warning: cannot record the import source in metadata.json: {e}");
            return;
        }
    };
    let family = match params.source_family {
        BrowserFamily::Chromium => "chromium",
        BrowserFamily::Firefox => "firefox",
        BrowserFamily::Safari => "safari",
    };
    let device = gethostname::gethostname().to_string_lossy().trim().to_string();
    metadata.set_source_browser_profile(&SourceBrowserProfile {
        browser_id: params.source_browser.to_string(),
        display_name: params.source_profile_name.to_string(),
        profile_dir: params.source_path.to_string_lossy().into_owned(),
        browser_family: Some(family.to_string()),
        device: (!device.is_empty()).then_some(device),
        imported_at: Some(Utc::now()),
    });
    if let Err(e) = metadata.write_to(&metadata_path) {
        eprintln!("  Warning: cannot record the import source in metadata.json: {e}");
    }
}

/// Update `<profile>/metadata.json` (`login_expectations` and `authenticated_origins`)
/// to reflect services whose session cookies are currently present in the profile.
pub(crate) fn sync_profile_metadata_from_cookies(
    profile_dir: &Path,
    profile_name: &str,
    description_if_new: Option<String>,
) {
    let metadata_path = profile_dir.join("metadata.json");
    let now = Utc::now();
    let mut metadata =
        load_profile(profile_dir)
            .map(|p| p.metadata)
            .unwrap_or_else(|_| ProfileMetadata {
                schema_version: agent_browser_profiles::CURRENT_SCHEMA_VERSION,
                profile_name: profile_name.to_string(),
                description: description_if_new,
                created_at: now,
                updated_at: now,
                created_by: vec!["ah-cli".to_string(), env!("CARGO_PKG_VERSION").to_string()],
                login_expectations: Vec::new(),
                ..ProfileMetadata::default()
            });

    let cookie_results = cookie_check::verify_profile_cookies(profile_dir, KNOWN_SERVICES);
    for (service, status) in cookie_results {
        if !status.is_authenticated() {
            continue;
        }
        let Some(origin) = service_login_url(&service) else {
            continue;
        };
        let already_expected = metadata
            .login_expectations
            .iter()
            .any(|exp| exp.origins.iter().any(|o| o == &origin));
        if !already_expected {
            metadata.login_expectations.push(LoginExpectation {
                origins: vec![origin.clone()],
                username: None,
            });
        }
        metadata.authenticated_origins.insert(
            origin,
            AuthenticatedOrigin {
                last_authenticated_at: now,
                method: AuthMethod::CookieSession,
                expires_hint: None,
            },
        );
    }
    metadata.updated_at = now;
    let _ = metadata.write_to(&metadata_path);
}

// ---------------------------------------------------------------------------
// copy-cookies
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn cmd_copy_cookies(
    from: Option<&str>,
    to: Option<&str>,
    from_path: Option<&Path>,
    to_path: Option<&Path>,
    services: Option<&[String]>,
    decrypt: bool,
    dry_run: bool,
    json_output: bool,
) -> Result<()> {
    let from_chromium = resolve_cookie_store_dir(from, from_path, "Source", "--from")?;
    let to_chromium = resolve_cookie_store_dir(to, to_path, "Target", "--to")?;
    std::fs::create_dir_all(&to_chromium)?;

    let from_label = from.map(str::to_owned).unwrap_or_else(|| from_chromium.display().to_string());
    let to_label = to.map(str::to_owned).unwrap_or_else(|| to_chromium.display().to_string());

    let domains = build_domain_filter(services);
    let domain_refs: Vec<&str> = domains.iter().map(|s| s.as_str()).collect();

    let source = ChromiumCookieStore::new(&from_chromium);
    let cookies = source.read_cookies(&domain_refs)?;

    if dry_run {
        if json_output {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "dry_run": true,
                    "from": from_label,
                    "to": to_label,
                    "cookies_found": cookies.len(),
                }))?
            );
        } else {
            println!(
                "Dry run: would copy {} cookies from \"{}\" → \"{}\"",
                cookies.len(),
                from_label,
                to_label
            );
        }
        return Ok(());
    }

    let target = ChromiumCookieStore::new(&to_chromium);
    let report = if decrypt {
        migrate_cookies_decrypted(&source, &target, &domain_refs)?
    } else {
        migrate_cookies(&source, &target, &domain_refs)?
    };
    // A managed target profile: its replaced sessions' recorded emails go
    // (a raw `--to-path` directory has no `metadata.json` of its own).
    if let (Some(name), None) = (to, to_path) {
        if let Ok(dir) = resolve_profile_dir(Some(name)) {
            clear_replaced_session_emails(&dir, &cookies);
        }
    }

    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "action": "copied",
                "from": from_label,
                "to": to_label,
                "cookies_written": report.cookies_written,
                "cookies_skipped": report.cookies_skipped,
            }))?
        );
    } else {
        println!(
            "Copied {} cookies ({} skipped) from \"{}\" → \"{}\".",
            report.cookies_written,
            report.cookies_skipped,
            from_label,
            to_label.green()
        );
    }

    Ok(())
}

/// Resolve a Chromium cookie-store directory from either an explicit
/// `--from-path`/`--to-path` (used verbatim — it already points at the store
/// dir, e.g. `<profile>/browsers/chromium/Default`) or an agent profile name
/// (resolved to `<profile-dir>/browsers/chromium/Default`). Exactly one must be
/// supplied.
fn resolve_cookie_store_dir(
    profile: Option<&str>,
    explicit_path: Option<&Path>,
    role: &str,
    name_flag: &str,
) -> Result<PathBuf> {
    if let Some(path) = explicit_path {
        return Ok(path.to_path_buf());
    }
    let Some(name) = profile else {
        anyhow::bail!("{role} requires either {name_flag} <profile> or {name_flag}-path <dir>");
    };
    let dir = resolve_profile_dir(Some(name))?;
    if !dir.exists() {
        anyhow::bail!("{role} profile '{name}' not found");
    }
    Ok(dir.join("browsers").join("chromium").join("Default"))
}

// ---------------------------------------------------------------------------
// discover
// ---------------------------------------------------------------------------

/// The display name and signed-in email `Local State` records for a Chromium
/// profile (`profile.info_cache.<profile_name>`), or `(None, None)` when the
/// file or entry is missing or unreadable. Parsing lives in
/// `browser_credentials_migration::chromium`, shared with
/// `ah credentials scan --browsers`.
fn read_chromium_local_state_info(
    data_dir: &Path,
    profile_name: &str,
) -> (Option<String>, Option<String>) {
    let Ok(mut cache) =
        browser_credentials_migration::chromium::read_local_state_info_cache(data_dir)
    else {
        return (None, None);
    };
    match cache.remove(profile_name) {
        Some(entry) => (entry.display_name, entry.email),
        None => (None, None),
    }
}

fn cmd_discover(json_output: bool) -> Result<()> {
    let browsers = discover_browsers();
    let all_domains: Vec<&str> = AI_SERVICE_DOMAINS
        .iter()
        .flat_map(|(_, domains)| domains.iter().copied())
        .collect();

    if json_output {
        let mut entries = Vec::new();
        for install in &browsers {
            for profile_info in &install.profiles {
                let reader: Box<dyn CookieReader> = match install.family {
                    BrowserFamily::Chromium => {
                        Box::new(ChromiumCookieStore::new(&profile_info.path))
                    }
                    BrowserFamily::Firefox => Box::new(FirefoxCookieStore::new(&profile_info.path)),
                    BrowserFamily::Safari => continue,
                };

                let services = if let Ok(cookies) = reader.read_cookies(&all_domains) {
                    detect_services_from_cookies(&cookies)
                } else {
                    Vec::new()
                };
                let (display_name, user_email) =
                    read_chromium_local_state_info(&install.data_dir, &profile_info.name);

                entries.push(json!({
                    "browser": install.name,
                    "family": format!("{}", install.family),
                    "profile": profile_info.name,
                    "display_name": display_name,
                    "user_email": user_email,
                    "path": profile_info.path.display().to_string(),
                    "services": services,
                }));
            }
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "browsers": entries }))?
        );
        return Ok(());
    }

    if browsers.is_empty() {
        println!("No supported browsers found.");
        return Ok(());
    }

    println!("{:<20} {:<36} AI SERVICES", "BROWSER", "PROFILE");
    for install in &browsers {
        for profile_info in &install.profiles {
            let reader: Box<dyn CookieReader> = match install.family {
                BrowserFamily::Chromium => Box::new(ChromiumCookieStore::new(&profile_info.path)),
                BrowserFamily::Firefox => Box::new(FirefoxCookieStore::new(&profile_info.path)),
                BrowserFamily::Safari => continue,
            };

            let services_str = if let Ok(cookies) = reader.read_cookies(&all_domains) {
                let services = detect_services_from_cookies(&cookies);
                if services.is_empty() {
                    "(none)".to_string()
                } else {
                    services.join(", ")
                }
            } else {
                "(error reading cookies)".to_string()
            };
            let (display_name, user_email) =
                read_chromium_local_state_info(&install.data_dir, &profile_info.name);
            let profile_label = match (user_email.as_deref(), display_name.as_deref()) {
                (Some(email), _) => format!("{} ({})", profile_info.name, email),
                (None, Some(name)) if name != profile_info.name => {
                    format!("{} ({})", profile_info.name, name)
                }
                _ => profile_info.name.clone(),
            };

            println!(
                "{:<20} {:<36} {}",
                install.name, profile_label, services_str
            );
        }
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Parse a "Browser:Profile" specification.
fn parse_browser_spec(spec: &str) -> Result<(String, String)> {
    let parts: Vec<&str> = spec.splitn(2, ':').collect();
    if parts.len() != 2 || parts[0].is_empty() || parts[1].is_empty() {
        anyhow::bail!(
            "Invalid browser spec '{}'. Expected format: \"Browser:Profile\" (e.g. \"Chrome:Default\")",
            spec
        );
    }
    Ok((parts[0].to_string(), parts[1].to_string()))
}

/// Build domain filter from optional service list, or use all services.
fn build_domain_filter(services: Option<&[String]>) -> Vec<String> {
    match services {
        Some(svc_list) => {
            let mut domains = Vec::new();
            for svc in svc_list {
                for (name, svc_domains) in AI_SERVICE_DOMAINS {
                    if name.to_lowercase() == svc.to_lowercase() {
                        domains.extend(svc_domains.iter().map(|d| d.to_string()));
                    }
                }
            }
            if domains.is_empty() {
                // Fallback to all if no matches
                all_domains()
            } else {
                domains
            }
        }
        None => all_domains(),
    }
}

fn all_domains() -> Vec<String> {
    AI_SERVICE_DOMAINS
        .iter()
        .flat_map(|(_, domains)| domains.iter().map(|d| d.to_string()))
        .collect()
}

/// Detect which AI services have cookies present.
fn detect_services_from_cookies(cookies: &[browser_credentials_migration::Cookie]) -> Vec<String> {
    let mut services = Vec::new();
    for (service_name, domains) in AI_SERVICE_DOMAINS {
        let has_match = cookies.iter().any(|cookie| {
            domains
                .iter()
                .any(|d| cookie.domain.ends_with(d) || cookie.domain == d.trim_start_matches('.'))
        });
        if has_match {
            services.push(service_name.to_string());
        }
    }
    services
}

/// Forget the account emails `metadata.json` records for every backfill
/// provider whose cookies were just written into `profile_dir`
/// (`specs/Chat-History-Sync-State.md` §4.1.1 "Replacing a session clears
/// its email"), so the next `ah chat-history backfill` records what the
/// provider reports for the new session instead of the previous account's
/// email. Best effort, like the metadata sync around it: a failed write is a
/// warning.
#[allow(clippy::disallowed_methods)]
fn clear_replaced_session_emails(profile_dir: &Path, written: &[Cookie]) {
    let mut providers: Vec<&str> = written
        .iter()
        .flat_map(|cookie| crate::chat_history_cmd::providers_of_cookie_host(&cookie.domain))
        .collect();
    providers.sort_unstable();
    providers.dedup();
    if let Err(e) = crate::chat_history_cmd::clear_recorded_provider_emails(profile_dir, &providers)
    {
        eprintln!("  Warning: cannot clear the recorded account emails in metadata.json: {e:#}");
    }
}

#[cfg(test)]
mod tests {
    use super::read_chromium_local_state_info;

    /// `discover` reads names and emails through the shared `Local State`
    /// parser; this pins the `(display_name, email)` contract it relied on
    /// before the parser moved into `browser_credentials_migration`.
    #[test]
    #[serial_test::parallel(env)]
    fn local_state_info_trims_blanks_and_tolerates_missing_or_malformed_files() {
        let dir = tempfile::TempDir::new().unwrap();
        // Missing file.
        assert_eq!(
            read_chromium_local_state_info(dir.path(), "Default"),
            (None, None)
        );

        std::fs::write(
            dir.path().join("Local State"),
            r#"{"profile":{"info_cache":{
                "Default":{"name":"  Personal ","user_name":"alice@example.test"},
                "Profile 1":{"name":"Work","user_name":"   "}
            }}}"#,
        )
        .unwrap();
        assert_eq!(
            read_chromium_local_state_info(dir.path(), "Default"),
            (
                Some("Personal".to_string()),
                Some("alice@example.test".to_string())
            )
        );
        assert_eq!(
            read_chromium_local_state_info(dir.path(), "Profile 1"),
            (Some("Work".to_string()), None)
        );
        // A profile the cache does not list.
        assert_eq!(
            read_chromium_local_state_info(dir.path(), "Profile 2"),
            (None, None)
        );

        std::fs::write(dir.path().join("Local State"), b"{ not json").unwrap();
        assert_eq!(
            read_chromium_local_state_info(dir.path(), "Default"),
            (None, None)
        );
    }
}
