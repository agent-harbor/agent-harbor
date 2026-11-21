// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah foreign-helper <operation>`: the helper process that runs one
//! operation on a database Agent Harbor did not create, for a process that
//! must not parse such a file itself (`ah_foreign_helper`; SDS3,
//! `specs/Encrypted-Chat-History-Database.md` § "Foreign opens leave the
//! daemon").
//!
//! The request is one JSON document on standard input and the answer one on
//! standard output ([`ah_foreign_helper::serve_typed`]). Each
//! operation calls the same in-process function its caller would have called,
//! so the two paths cannot drift. The helper reads no configuration it does
//! not need, and runs nothing but the named operation.

use anyhow::{Result, bail};
use clap::Args;

/// Arguments of `ah foreign-helper`.
#[derive(Args, Debug, Clone)]
pub struct ForeignHelperArgs {
    /// The operation to run (an internal name, not a user-facing command).
    pub operation: String,
}

impl ForeignHelperArgs {
    /// Serve the operation over standard input and output.
    ///
    /// # Errors
    ///
    /// An unknown operation, or a failure to read the request or write the
    /// answer. The operation's own failure is part of the answer, not an error.
    pub fn run(&self) -> Result<()> {
        let input = std::io::stdin().lock();
        let output = std::io::stdout().lock();
        dispatch(&self.operation, input, output)
    }
}

/// Serve `operation`: the table of every operation a helper runs.
fn dispatch(operation: &str, input: impl std::io::Read, output: impl std::io::Write) -> Result<()> {
    // TEMPORARY: the browser-session import, and so its two helper
    // operations below, are built only on Linux and macOS
    // (`login_acquisition::import`), which unblocks the Windows build.
    // Windows browser-session import is required (operator decision,
    // 2026-11-20); until it lands a Windows helper answers both operations
    // as unknown. Tracked in
    // `issues/2026-11-20-browser-session-import-is-not-implemented-on-windows.org`
    // and milestone M10 of
    // `milestones/Browser-Automation/Session-Acquisition.milestones.org`.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    use crate::login_acquisition::import as login_import;
    use ah_agents::cursor::{CURSOR_AUTH_READ_OPERATION, CURSOR_AUTH_WRITE_OPERATION, CursorAgent};
    use ah_foreign_helper::serve_typed;
    use browser_credentials_migration as bcm;
    use browser_credentials_migration::chromium::ChromiumCookieStore;
    use browser_credentials_migration::firefox::FirefoxCookieStore;
    use std::collections::HashMap;
    use std::path::PathBuf;

    match operation {
        CURSOR_AUTH_READ_OPERATION => serve_typed(input, output, |db_path: PathBuf| {
            CursorAgent::extract_all_cursor_auth_data_in_process(&db_path)
                .map_err(|e| e.to_string())
        })?,
        CURSOR_AUTH_WRITE_OPERATION => serve_typed(
            input,
            output,
            |(db_path, credentials): (PathBuf, HashMap<String, String>)| {
                CursorAgent::populate_database_with_credentials_in_process(&db_path, &credentials)
                    .map_err(|e| e.to_string())
            },
        )?,
        bcm::CHROMIUM_COOKIES_READ_OPERATION => serve_typed(
            input,
            output,
            |(profile_dir, domains): (PathBuf, Vec<String>)| {
                let domains: Vec<&str> = domains.iter().map(String::as_str).collect();
                ChromiumCookieStore::new(profile_dir)
                    .read_cookies_in_process(&domains)
                    .map_err(|e| e.to_string())
            },
        )?,
        bcm::CHROMIUM_COOKIES_READ_ALL_OPERATION => {
            serve_typed(input, output, |profile_dir: PathBuf| {
                ChromiumCookieStore::new(profile_dir)
                    .read_all_cookies_in_process()
                    .map_err(|e| e.to_string())
            })?
        }
        bcm::CHROMIUM_COOKIES_METADATA_OPERATION => {
            serve_typed(input, output, |profile_dir: PathBuf| {
                ChromiumCookieStore::new(profile_dir)
                    .read_cookie_metadata_in_process()
                    .map_err(|e| e.to_string())
            })?
        }
        bcm::CHROMIUM_COOKIES_WRITE_OPERATION => serve_typed(
            input,
            output,
            |(profile_dir, cookies): (PathBuf, Vec<bcm::Cookie>)| {
                ChromiumCookieStore::new(profile_dir)
                    .write_cookies_in_process(&cookies)
                    .map_err(|e| e.to_string())
            },
        )?,
        bcm::FIREFOX_COOKIES_READ_OPERATION => serve_typed(
            input,
            output,
            |(profile_dir, domains): (PathBuf, Vec<String>)| {
                let domains: Vec<&str> = domains.iter().map(String::as_str).collect();
                FirefoxCookieStore::new(profile_dir)
                    .read_cookies_in_process(&domains)
                    .map_err(|e| e.to_string())
            },
        )?,
        bcm::FIREFOX_COOKIES_METADATA_OPERATION => {
            serve_typed(input, output, |profile_dir: PathBuf| {
                FirefoxCookieStore::new(profile_dir)
                    .read_cookie_metadata_in_process()
                    .map_err(|e| e.to_string())
            })?
        }
        ah_browser_detect::CHROMIUM_STORE_USES_V11_OPERATION => {
            serve_typed(input, output, |path: PathBuf| {
                ah_browser_detect::chromium_store_uses_v11_in_process(&path)
                    .map_err(|e| e.to_string())
            })?
        }
        agent_browser_profiles_utils::cookie_check::VERIFY_PROFILE_COOKIES_OPERATION => {
            serve_typed(
                input,
                output,
                |(profile_path, services): (PathBuf, Vec<String>)| {
                    let services: Vec<&str> = services.iter().map(String::as_str).collect();
                    Ok::<_, String>(
                        agent_browser_profiles_utils::cookie_check::verify_profile_cookies_in_process(
                            &profile_path,
                            &services,
                        ),
                    )
                },
            )?
        }
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        login_import::ROOKIE_CHROMIUM_READ_OPERATION => serve_typed(
            input,
            output,
            |(rookie_name, path, domains): (String, PathBuf, Vec<String>)| {
                login_import::rookie_chromium_read_in_process(&rookie_name, &path, domains)
                    .map_err(|error| format!("{error:#}"))
            },
        )?,
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        login_import::VALIDATE_COOKIE_STORE_OPERATION => serve_typed(
            input,
            output,
            |(path, table_name, label): (PathBuf, String, String)| {
                login_import::validate_sqlite_cookie_store_in_process(&path, &table_name, &label)
                    .map_err(|error| format!("{error:#}"))
            },
        )?,
        ah_semantic_index::SEMANTIC_INDEX_QUERY_OPERATION => serve_typed(
            input,
            output,
            |request: ah_semantic_index::IndexQueryRequest| {
                // The index API is async; the helper runs it on a thread of
                // its own with a current-thread runtime, since this command
                // is itself called from the CLI's runtime.
                std::thread::scope(|scope| {
                    scope
                        .spawn(|| {
                            tokio::runtime::Builder::new_current_thread()
                                .enable_all()
                                .build()
                                .map_err(|e| e.to_string())?
                                .block_on(ah_semantic_index::query_index_in_process(request))
                                .map_err(|e| e.to_string())
                        })
                        .join()
                        .unwrap_or_else(|_| Err("the semantic index read panicked".to_string()))
                })
            },
        )?,
        other => bail!("unknown foreign-database operation {other:?}"),
    }
    Ok(())
}
