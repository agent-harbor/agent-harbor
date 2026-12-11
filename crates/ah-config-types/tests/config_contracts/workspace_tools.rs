// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Contracts of `ah_config_types::workspace_tools`: the login shell that
//! `workspace-tools.terminal` defaults to (`specs/Configuration.md` §
//! "`[workspace-tools]` Section": "default the login shell"), which
//! `login_shell_from_env` documents as `$SHELL` when set and not blank, else
//! `/bin/sh` (on Windows `%COMSPEC%`, else `cmd.exe`).
//!
//! The tests of one binary share a process, so these never set an
//! environment variable: they read the environment and assert what holds
//! whatever it is.

use ah_config_types::workspace_tools::login_shell_from_env;

/// `login_shell_from_env` answers the shell variable when it is set and not
/// blank, else the documented fallback: `$SHELL`, else `/bin/sh` (on Windows
/// `%COMSPEC%`, else `cmd.exe`), the doc comment of `login_shell_from_env`
/// and the default of `workspace-tools.terminal` (`specs/Configuration.md`
/// § "`[workspace-tools]` Section"). The expected value is read from this
/// process's environment, so the assertion holds in any environment.
#[test]
fn the_login_shell_is_the_shell_variable_or_the_documented_fallback() {
    let mut log =
        crate::TestLog::new("the_login_shell_is_the_shell_variable_or_the_documented_fallback");
    let (variable, fallback) = if cfg!(windows) {
        ("COMSPEC", "cmd.exe")
    } else {
        ("SHELL", "/bin/sh")
    };
    let configured = std::env::var(variable).ok().filter(|value| !value.trim().is_empty());
    let shell = login_shell_from_env();
    log.record("variable", variable);
    log.record("configured", &configured);
    log.record("login shell", &shell);
    let expected = configured.unwrap_or_else(|| fallback.to_string());
    assert_eq!(
        shell, expected,
        "the login shell is ${variable} when set and not blank, else {fallback}"
    );
}
