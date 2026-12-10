// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A task prompt reaches the agent byte for byte through iTerm2, and runs
//! neither in the host shell nor as AppleScript (see
//! `crate::prompt_injection_fixture`).
//!
//! The backend drives iTerm2 with AppleScript, run as `osascript -e SCRIPT`.
//! A session runs a command by `write text "LINE"`: iTerm2 types LINE and a
//! newline into the session's shell
//! (<https://iterm2.com/documentation-scripting.html>). The data is read
//! twice on the way:
//!
//! * AppleScript compiles the script and reads each string literal: `\\` and
//!   `\"` stand for a backslash and a quote, `\n`, `\r` and `\t` for a
//!   linefeed, a return and a tab, and the first other `"` ends the literal
//!   (AppleScript Language Guide, class reference, `text`, "Special String
//!   Characters":
//!   <https://developer.apple.com/library/archive/documentation/AppleScript/Conceptual/AppleScriptLangGuide/reference/ASLR_classes.html>).
//!   What follows the literal on its line is AppleScript code, which can call
//!   `do shell script`.
//! * The session's shell reads the typed line; the tests run it with `sh -c`.
//!
//! The tests read the scripts the backend gave a stand-in `osascript` the way
//! AppleScript reads them, and run the lines iTerm2 would type.

use super::*;
use crate::prompt_injection_fixture::InjectionFixture;

/// The `write text` statement that types a line into a session.
const WRITE_TEXT: &str = "write text ";

/// The test of `find_windows_by_title` against a session's name.
const NAME_CONTAINS: &str = "sessionName contains ";

/// AppleScript's reading of the string literal that opens `source` (with
/// its `"`): the text the literal stands for, and the source after its
/// closing `"`. The Language Guide defines the escapes `\\`, `\"`, `\n`,
/// `\r` and `\t` and no other, so the model refuses any other escape rather
/// than guess what AppleScript makes of it.
fn read_applescript_literal(source: &str) -> Result<(String, &str), String> {
    let mut chars = source.char_indices();
    if !matches!(chars.next(), Some((_, '"'))) {
        return Err("no string literal starts here".to_string());
    }
    let mut text = String::new();
    while let Some((index, c)) = chars.next() {
        match c {
            '"' => return Ok((text, &source[index + 1..])),
            '\\' => match chars.next() {
                Some((_, '\\')) => text.push('\\'),
                Some((_, '"')) => text.push('"'),
                Some((_, 'n')) => text.push('\n'),
                Some((_, 'r')) => text.push('\r'),
                Some((_, 't')) => text.push('\t'),
                Some((_, other)) => {
                    return Err(format!(
                        "the literal holds `\\{other}`, an escape AppleScript does not define"
                    ));
                }
                None => return Err("the literal ends in a lone backslash".to_string()),
            },
            other => text.push(other),
        }
    }
    Err("the literal is never closed".to_string())
}

/// The text of the string literal that follows `anchor` in `script`, read as
/// AppleScript reads it. The rest of the literal's line must be exactly
/// `rest_of_line` (blanks aside): anything else there is AppleScript that
/// the data wrote by ending the literal early.
fn literal_after(
    fixture: &InjectionFixture,
    label: &str,
    script: &str,
    anchor: &str,
    rest_of_line: &str,
) -> String {
    let start = script.find(anchor).unwrap_or_else(|| {
        panic!(
            "{label}: no `{anchor}` in the script; {}",
            fixture.log_status()
        )
    }) + anchor.len();
    let (text, rest) = read_applescript_literal(&script[start..]).unwrap_or_else(|error| {
        panic!(
            "{label}: AppleScript would not read the literal after `{anchor}`: {error}; {}",
            fixture.log_status()
        )
    });
    let after = rest.lines().next().unwrap_or_default().trim();
    assert_eq!(
        after,
        rest_of_line,
        "{label}: the data ended the AppleScript literal early, and the script goes on as \
         AppleScript: `{after}`; {}",
        fixture.log_status()
    );
    text
}

/// The line a script's `write text` types into the session.
fn written_line(fixture: &InjectionFixture, label: &str, script: &str) -> String {
    let line = literal_after(fixture, label, script, WRITE_TEXT, "");
    fixture.write_log(
        &format!("{label}: typed into the session"),
        &format!("{line:?}\n"),
    );
    line
}

/// The scripts the backend gave the stand-in `osascript` (each as
/// `osascript -e SCRIPT`), oldest first.
fn recorded_scripts(fixture: &InjectionFixture, label: &str) -> Vec<String> {
    fixture
        .cli_calls()
        .into_iter()
        .map(|call| match call.as_slice() {
            [flag, script] if flag == "-e" => script.clone(),
            _ => panic!(
                "{label}: an unexpected osascript call {call:?}; {}",
                fixture.log_status()
            ),
        })
        .collect()
}

/// The one script with a `write text` among the recorded scripts.
fn writing_script(fixture: &InjectionFixture, label: &str) -> String {
    let mut writing: Vec<String> = recorded_scripts(fixture, label)
        .into_iter()
        .filter(|script| script.contains(WRITE_TEXT))
        .collect();
    assert_eq!(
        writing.len(),
        1,
        "{label}: expected one script typing into a session; {}",
        fixture.log_status()
    );
    writing.remove(0)
}

/// Run a typed line the way the session's shell reads it (`write text`
/// ends it with the newline that submits it).
fn run_written_line(fixture: &InjectionFixture, label: &str, line: &str) {
    fixture.run_pane(
        label,
        &["sh".to_string(), "-c".to_string(), line.to_string()],
        &[],
    );
}

/// Prompts aimed at an AppleScript literal escaped for `"` alone, where a
/// prompt's `\"` became `\\"`, an escaped backslash and then the quote that
/// ends the literal: one as a task quoting C has it, and one that goes on
/// as an AppleScript call of `do shell script` (spelled with `character id`,
/// as no `"` of its own would survive) and comments out the rest of the
/// line. The model does not run AppleScript; that the literal ends early is
/// the failure.
fn applescript_breaking_prompts(fixture: &InjectionFixture) -> Vec<String> {
    let payload = format!(
        "touch {}",
        fixture.dir().join("applescript-pwned").display()
    );
    let code_points: Vec<String> = payload.chars().map(|c| u32::from(c).to_string()).collect();
    vec![
        r#"printf("say \"hi\"\n") is what C's \"escapes\" print"#.to_string(),
        format!(
            r#"x\" & (do shell script (character id {{{}}})) --"#,
            code_points.join(", ")
        ),
    ]
}

/// The model reads literals as the Language Guide defines them: the five
/// escapes, the first other `"` ends the literal, an escaped backslash
/// before a quote leaves the quote to end it, and an escape the Guide does
/// not define, a lone backslash or an open literal are refused.
#[test]
#[serial_test::parallel(env)]
fn the_applescript_literal_model_reads_literals_as_the_language_guide_defines() {
    assert_eq!(
        read_applescript_literal(r#""a\\b\"c\n\r\t" & x"#),
        Ok(("a\\b\"c\n\r\t".to_string(), " & x"))
    );
    assert_eq!(
        read_applescript_literal(r#""x\\" & (do shell script y) --'""#),
        Ok(("x\\".to_string(), r#" & (do shell script y) --'""#))
    );
    assert!(read_applescript_literal(r#""it'\''s""#).is_err());
    assert!(read_applescript_literal(r#""end\""#).is_err());
    assert!(read_applescript_literal(r#""open"#).is_err());
    assert!(read_applescript_literal("no literal").is_err());
}

/// Split a pane with the agent's command line, from a working directory,
/// for each hostile prompt and each prompt aimed at the AppleScript literal;
/// read the script's `write text` literal as AppleScript reads it, and run
/// the line it types. The script must hold the line as one literal, the
/// agent must get the prompt as its one argument, and nothing in the prompt
/// may run.
///
/// Red before the fix: the literal escaped `"` but not `\`, so a prompt's
/// `\"` ended it and the rest of the prompt was AppleScript, and the
/// caller's `'\''` and a prompt's own backslashes left escapes in it that
/// AppleScript does not define.
#[test]
#[serial_test::serial(env)]
fn a_task_prompt_reaches_the_agent_byte_for_byte_through_iterm2_split_pane() {
    let fixture = InjectionFixture::new("iterm2-split");
    let _env = fixture.install_fake_cli("osascript", "");
    let iterm2 = ITerm2Multiplexer::default();
    let opts = CommandOptions {
        cwd: Some(fixture.dir()),
        env: None,
    };

    fixture.for_each_prompt_with(&applescript_breaking_prompts(&fixture), |label, prompt| {
        let command = fixture.agent_command(prompt);
        iterm2
            .split_pane(
                None,
                None,
                SplitDirection::Vertical,
                None,
                &opts,
                Some(&command),
            )
            .unwrap_or_else(|error| {
                panic!(
                    "{label}: split_pane failed: {error}; {}",
                    fixture.log_status()
                )
            });
        let line = written_line(&fixture, label, &writing_script(&fixture, label));
        fixture.assert_typable(label, &line);
        run_written_line(&fixture, label, &line);
        fixture.assert_agent_got(label, prompt, false, None);
    });
}

/// Run the agent's command line in a session, from a working directory, for
/// each hostile prompt and each prompt aimed at the AppleScript literal,
/// then run the line the script types. As for `split_pane`.
///
/// Red before the fix, as `split_pane`.
#[test]
#[serial_test::serial(env)]
fn a_task_prompt_reaches_the_agent_byte_for_byte_through_iterm2_run_command() {
    let fixture = InjectionFixture::new("iterm2-run");
    let _env = fixture.install_fake_cli("osascript", "");
    let iterm2 = ITerm2Multiplexer::default();
    let pane: PaneId = "iterm2-pane-1".to_string();
    let opts = CommandOptions {
        cwd: Some(fixture.dir()),
        env: None,
    };

    fixture.for_each_prompt_with(&applescript_breaking_prompts(&fixture), |label, prompt| {
        let command = fixture.agent_command(prompt);
        iterm2.run_command(&pane, &command, &opts).unwrap_or_else(|error| {
            panic!(
                "{label}: run_command failed: {error}; {}",
                fixture.log_status()
            )
        });
        let line = written_line(&fixture, label, &writing_script(&fixture, label));
        fixture.assert_typable(label, &line);
        run_written_line(&fixture, label, &line);
        fixture.assert_agent_got(label, prompt, false, None);
    });
}

/// A working directory reaches `cd` as one word in every line the backend
/// types: `split_pane` and `run_command` start the agent in a directory
/// whose name holds blanks, a single quote, `$(…)` and `;`, and
/// `open_window` changes to it; nothing in its name runs, and the window's
/// shell ends up in it.
///
/// Red before the fix: the directory was typed after `cd ` unquoted, so its
/// `$(…)` ran in the session's shell.
#[test]
#[serial_test::serial(env)]
fn a_working_directory_reaches_cd_as_one_word_through_iterm2() {
    let fixture = InjectionFixture::new("iterm2-cwd");
    let _env = fixture.install_fake_cli("osascript", "");
    let iterm2 = ITerm2Multiplexer::default();
    // Relative to the session's starting directory, the fixture directory.
    let injected = fixture.dir().join("cwd-pwned");
    let work_dir = fixture.dir().join("work dir 'q' $(touch cwd-pwned) ;x");
    std::fs::create_dir(&work_dir).expect("create the hostile working directory");
    // A prompt with no single quote, so only the directory can misbehave.
    let prompt = "plain prompt";
    let command = fixture.agent_command(prompt);
    let command_opts = CommandOptions {
        cwd: Some(&work_dir),
        env: None,
    };
    let mut failures = Vec::new();
    let mut check = |label: &str, start: &dyn Fn() -> Result<(), MuxError>| {
        fixture.reset_records();
        let _ = std::fs::remove_file(&injected);
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            start().unwrap_or_else(|error| {
                panic!(
                    "{label}: the call failed: {error}; {}",
                    fixture.log_status()
                )
            });
            let line = written_line(&fixture, label, &writing_script(&fixture, label));
            fixture.assert_typable(label, &line);
            run_written_line(&fixture, label, &line);
            assert!(
                !injected.exists(),
                "{label}: the directory name ran a command in the session's shell; {}",
                fixture.log_status()
            );
            fixture.assert_agent_got(label, prompt, false, None);
        }));
        if let Err(panic) = outcome {
            failures.push(
                panic
                    .downcast_ref::<String>()
                    .cloned()
                    .unwrap_or_else(|| format!("{label}: a panic without a message")),
            );
        }
    };

    check("split_pane", &|| {
        iterm2
            .split_pane(
                None,
                None,
                SplitDirection::Horizontal,
                None,
                &command_opts,
                Some(&command),
            )
            .map(drop)
    });
    check("run_command", &|| {
        iterm2.run_command(&"iterm2-pane-1".to_string(), &command, &command_opts)
    });

    // `open_window` types only the `cd`; the shell then stays in the
    // directory, which a `pwd` after the typed line records.
    let label = "open_window";
    fixture.reset_records();
    let _ = std::fs::remove_file(&injected);
    let window_opts = WindowOptions {
        title: Some("ah-task"),
        cwd: Some(&work_dir),
        profile: None,
        focus: false,
        init_command: None,
        env: None,
    };
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        iterm2.open_window(&window_opts).unwrap_or_else(|error| {
            panic!(
                "{label}: open_window failed: {error}; {}",
                fixture.log_status()
            )
        });
        let line = written_line(&fixture, label, &writing_script(&fixture, label));
        fixture.assert_typable(label, &line);
        let pwd_record = fixture.dir().join("session-pwd");
        let records = fixture.dir().display();
        run_written_line(
            &fixture,
            label,
            &format!("{line}\npwd > '{records}/session-pwd'"),
        );
        assert!(
            !injected.exists(),
            "{label}: the directory name ran a command in the session's shell; {}",
            fixture.log_status()
        );
        let pwd = std::fs::read_to_string(&pwd_record).unwrap_or_default();
        assert_eq!(
            pwd.trim_end_matches('\n'),
            work_dir.to_string_lossy(),
            "{label}: the session's shell is not in the working directory; {}",
            fixture.log_status()
        );
    }));
    if let Err(panic) = outcome {
        failures.push(
            panic
                .downcast_ref::<String>()
                .cloned()
                .unwrap_or_else(|| format!("{label}: a panic without a message")),
        );
    }

    assert!(
        failures.is_empty(),
        "{} of 3 paths failed:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// Text reaches the session byte for byte through `send_text`: whatever
/// quotes, backslashes, line breaks and tabs it holds, the script types
/// exactly that text, and no part of it is read as AppleScript.
///
/// Red before the fix: a `\"` ended the literal, and a backslash before any
/// other character left an escape AppleScript does not define.
#[test]
#[serial_test::serial(env)]
fn text_reaches_the_session_byte_for_byte_through_iterm2_send_text() {
    let fixture = InjectionFixture::new("iterm2-text");
    let _env = fixture.install_fake_cli("osascript", "");
    let iterm2 = ITerm2Multiplexer::default();
    let pane: PaneId = "iterm2-pane-1".to_string();
    let mut texts = applescript_breaking_prompts(&fixture);
    texts.extend([
        "ends in a backslash \\".to_string(),
        "tab\there, line\nbreak, return\r".to_string(),
        "é ✓ \u{7f}".to_string(),
    ]);

    fixture.for_each_prompt_with(&texts, |label, text| {
        iterm2.send_text(&pane, text).unwrap_or_else(|error| {
            panic!(
                "{label}: send_text failed: {error}; {}",
                fixture.log_status()
            )
        });
        let typed = written_line(&fixture, label, &writing_script(&fixture, label));
        assert_eq!(
            typed,
            text,
            "{label}: the session gets other text; {}",
            fixture.log_status()
        );
    });
}

/// A title filter reaches AppleScript as one literal: `list_windows` tests a
/// session's name against exactly the filter, whatever it holds, and no
/// part of it is read as AppleScript.
///
/// Red before the fix: as `send_text`.
#[test]
#[serial_test::serial(env)]
fn a_title_filter_is_one_applescript_literal_through_iterm2_list_windows() {
    let fixture = InjectionFixture::new("iterm2-title");
    let _env = fixture.install_fake_cli("osascript", "");
    let iterm2 = ITerm2Multiplexer::default();

    fixture.for_each_prompt_with(&applescript_breaking_prompts(&fixture), |label, title| {
        let windows = iterm2.list_windows(Some(title)).unwrap_or_else(|error| {
            panic!(
                "{label}: list_windows failed: {error}; {}",
                fixture.log_status()
            )
        });
        assert!(windows.is_empty(), "{label}: {}", fixture.log_status());
        let scripts = recorded_scripts(&fixture, label);
        assert_eq!(scripts.len(), 1, "{label}: {}", fixture.log_status());
        let filter = literal_after(&fixture, label, &scripts[0], NAME_CONTAINS, "then");
        assert_eq!(
            filter,
            title,
            "{label}: the names are tested against other text; {}",
            fixture.log_status()
        );
    });
}
