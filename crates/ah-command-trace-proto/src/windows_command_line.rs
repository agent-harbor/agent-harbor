// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Splitting a Windows command line into the argument vector the started
//! program sees.
//!
//! `CreateProcessW` takes one command-line string, and every program splits it
//! itself; the shim's `CreateProcessW` hook reports the argument vector a
//! program built with the Microsoft C runtime (and `CommandLineToArgvW`) gets,
//! so a [`crate::CommandStart`] carries argv on Windows as it does elsewhere.
//!
//! The rules (Microsoft, "Parsing C++ command-line arguments",
//! <https://learn.microsoft.com/en-us/cpp/cpp/main-function-command-line-args#parsing-c-command-line-arguments>,
//! referenced by `CommandLineToArgvW`,
//! <https://learn.microsoft.com/en-us/windows/win32/api/shellapi/nf-shellapi-commandlinetoargvw>):
//!
//! * Arguments are delimited by spaces and tabs.
//! * The first argument (the program name) is special: it ends at the first
//!   space or tab outside double quotes, and backslashes in it are literal —
//!   quotes are removed, never escaped.
//! * A string surrounded by double quotes is one argument however much white
//!   space it contains; a quoted string can be embedded in an argument.
//! * Backslashes are literal unless they immediately precede a double quote:
//!   `2n` backslashes and a quote produce `n` backslashes and a quote
//!   *delimiter*; `2n + 1` backslashes and a quote produce `n` backslashes and
//!   a literal quote.
//! * Inside a quoted string, two consecutive double quotes produce one
//!   literal quote and the string continues.

/// The argument vector `command_line` gives a program — see the module
/// documentation. The program name is the first element.
#[must_use]
pub fn split_windows_command_line(command_line: &str) -> Vec<String> {
    let chars: Vec<char> = command_line.chars().collect();
    let mut args = Vec::new();
    let mut index = 0;
    let is_blank = |c: char| c == ' ' || c == '\t';

    // The program name.
    let mut program = String::new();
    let mut quoted = false;
    while index < chars.len() {
        let c = chars[index];
        if c == '"' {
            quoted = !quoted;
        } else if is_blank(c) && !quoted {
            break;
        } else {
            program.push(c);
        }
        index += 1;
    }
    if !program.is_empty() || !chars.is_empty() {
        args.push(program);
    }

    loop {
        while index < chars.len() && is_blank(chars[index]) {
            index += 1;
        }
        if index >= chars.len() {
            break;
        }
        let mut arg = String::new();
        let mut quoted = false;
        while index < chars.len() {
            let c = chars[index];
            if c == '\\' {
                let start = index;
                while index < chars.len() && chars[index] == '\\' {
                    index += 1;
                }
                let backslashes = index - start;
                if index < chars.len() && chars[index] == '"' {
                    arg.extend(std::iter::repeat_n('\\', backslashes / 2));
                    if backslashes % 2 == 1 {
                        arg.push('"');
                        index += 1;
                    }
                    // An even count leaves the quote to the delimiter rule.
                } else {
                    arg.extend(std::iter::repeat_n('\\', backslashes));
                }
                continue;
            }
            if c == '"' {
                if quoted && chars.get(index + 1) == Some(&'"') {
                    arg.push('"');
                    index += 2;
                    continue;
                }
                quoted = !quoted;
                index += 1;
                continue;
            }
            if is_blank(c) && !quoted {
                break;
            }
            arg.push(c);
            index += 1;
        }
        args.push(arg);
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The documented examples, and the program-name and empty-argument cases.
    #[test]
    fn test_windows_command_lines_split_like_the_c_runtime() {
        let cases: &[(&str, &[&str])] = &[
            // Microsoft's table ("Results of parsing command lines").
            (r#"prog "a b c" d e"#, &["prog", "a b c", "d", "e"]),
            (r#"prog "ab\"c" "\\" d"#, &["prog", "ab\"c", "\\", "d"]),
            (r#"prog a\\\b d"e f"g h"#, &["prog", r"a\\\b", "de fg", "h"]),
            (r#"prog a\\\"b c d"#, &["prog", "a\\\"b", "c", "d"]),
            (r#"prog a\\\\"b c" d e"#, &["prog", r"a\\b c", "d", "e"]),
            (r#"prog a"b"" c d"#, &["prog", "ab\" c d"]),
            // The program name: quotes removed, backslashes literal.
            (
                r#""C:\Program Files\pwsh\pwsh.exe" -Command "Get-Item x""#,
                &[r"C:\Program Files\pwsh\pwsh.exe", "-Command", "Get-Item x"],
            ),
            (
                r#"C:\Windows\System32\cmd.exe /c "echo hi""#,
                &[r"C:\Windows\System32\cmd.exe", "/c", "echo hi"],
            ),
            (r#"prog "" x"#, &["prog", "", "x"]),
            ("prog\t a  \t b ", &["prog", "a", "b"]),
        ];
        for (line, expected) in cases {
            assert_eq!(split_windows_command_line(line), *expected, "{line}");
        }
        assert!(split_windows_command_line("").is_empty());
    }
}
