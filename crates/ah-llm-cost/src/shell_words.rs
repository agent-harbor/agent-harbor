// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! POSIX shell word-splitting for the context-file extractors
//! (`specs/LLM-Request-Capture.md` LRC-AREQ4, "File attribution": Codex's
//! command lines are "parsed with shell word-splitting, not a regular
//! expression over the line; one it cannot parse is not attributed").
//!
//! This is the lexical layer of
//! [POSIX Shell Command Language §2.3-2.4](https://pubs.opengroup.org/onlinepubs/9699919799/utilities/V3_chap02.html)
//! and nothing more: quoting (single quotes, double quotes, backslash),
//! the control and redirection operators as separate tokens, and the
//! here-document introducer with its body. No expansion happens (`$VAR`,
//! globs and command substitutions stay literal text inside their word), which
//! is the right reading for attributing a command that already ran: a word
//! the shell expanded is not one the extractor can name a file by, and the
//! extractors only trust words made of literal text.

/// One lexical token of a command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Token {
    /// A word, with its quoting removed.
    Word(String),
    /// A control or redirection operator (`|`, `||`, `&&`, `;`, `&`, `>`,
    /// `>>`, `<`, `<<`, `<<-`, `<<<`, `>&`, `2>`, ...), or a newline outside a
    /// quote, which separates commands like `;`.
    Op(String),
}

/// Why a command line could not be split.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SplitError {
    /// A quote was never closed.
    UnterminatedQuote,
    /// A here-document introducer has no delimiter word.
    MissingHeredocDelimiter,
    /// A here-document body was never closed by its delimiter line.
    UnterminatedHeredoc,
}

/// A command line split into tokens, with the bodies of its here-documents.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Split {
    /// Words and operators, in order.
    pub tokens: Vec<Token>,
    /// The here-document bodies, in the order their introducers appear (the
    /// body text between the line that introduces it and its delimiter line,
    /// each line ending in a newline).
    pub heredocs: Vec<String>,
}

fn is_operator_start(c: char) -> bool {
    matches!(c, '|' | '&' | ';' | '<' | '>' | '\n')
}

/// Split `line` into tokens. A heredoc body is read from the lines that
/// follow the line holding its introducer, as the shell does.
pub fn split(line: &str) -> Result<Split, SplitError> {
    let chars: Vec<char> = line.chars().collect();
    let mut out = Split::default();
    // Delimiters of introducers whose body has not been read yet:
    // (delimiter, strip leading tabs, index into `out.heredocs`).
    let mut pending: Vec<(String, bool, usize)> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '\n' {
            // The end of a command line: read the bodies of the heredocs
            // introduced on it.
            i += 1;
            for (delimiter, strip_tabs, slot) in pending.drain(..) {
                let mut body = String::new();
                let mut closed = false;
                while i < chars.len() {
                    let end = chars[i..].iter().position(|c| *c == '\n').map(|n| i + n);
                    let text: String = chars[i..end.unwrap_or(chars.len())].iter().collect();
                    i = end.map_or(chars.len(), |n| n + 1);
                    let compare = if strip_tabs {
                        text.trim_start_matches('\t')
                    } else {
                        text.as_str()
                    };
                    if compare == delimiter {
                        closed = true;
                        break;
                    }
                    body.push_str(if strip_tabs { compare } else { &text });
                    body.push('\n');
                }
                if !closed {
                    return Err(SplitError::UnterminatedHeredoc);
                }
                out.heredocs[slot] = body;
            }
            out.tokens.push(Token::Op("\n".to_string()));
            continue;
        }
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c == '#' {
            // A comment runs to the end of the line.
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        // A file descriptor number written against a redirection (`2>`,
        // `2>&1`) is part of the operator, not an argument.
        let digits = chars[i..].iter().take_while(|c| c.is_ascii_digit()).count();
        let fd_prefix = (digits > 0 && matches!(chars.get(i + digits), Some('<' | '>')))
            .then(|| chars[i..i + digits].iter().collect::<String>());
        if fd_prefix.is_some() {
            i += digits;
        }
        let c = chars[i];
        if is_operator_start(c) {
            let mut op = String::from(c);
            i += 1;
            // Greedy operators: `&&`, `||`, `;;`, `>>`, `<<`, `<<-`, `<<<`, `>&`, `<&`, `>|`.
            while i < chars.len() && op.len() < 3 {
                let next = chars[i];
                let extend = matches!(
                    (op.as_str(), next),
                    ("&", '&')
                        | ("|", '|')
                        | (";", ';')
                        | (">", '>')
                        | ("<", '<')
                        | (">", '&')
                        | ("<", '&')
                        | (">", '|')
                        | ("<", '>')
                        | ("<<", '-')
                        | ("<<", '<')
                );
                if !extend {
                    break;
                }
                op.push(next);
                i += 1;
            }
            if op == "<<" || op == "<<-" {
                // The delimiter is the next word; quoting it (even partly)
                // only says the body is not expanded, which is not modelled.
                while i < chars.len() && (chars[i] == ' ' || chars[i] == '\t') {
                    i += 1;
                }
                let (word, next) = read_word(&chars, i)?;
                if word.is_empty() {
                    return Err(SplitError::MissingHeredocDelimiter);
                }
                i = next;
                out.heredocs.push(String::new());
                pending.push((word.clone(), op == "<<-", out.heredocs.len() - 1));
                out.tokens.push(Token::Op(op));
                out.tokens.push(Token::Word(word));
                continue;
            }
            if let Some(fd) = fd_prefix {
                op.insert_str(0, &fd);
            }
            out.tokens.push(Token::Op(op));
            continue;
        }
        let (word, next) = read_word(&chars, i)?;
        i = next;
        out.tokens.push(Token::Word(word));
    }
    if !pending.is_empty() {
        // The introducer's line was the last one: no body follows.
        return Err(SplitError::UnterminatedHeredoc);
    }
    Ok(out)
}

/// Read one word starting at `start`, removing its quotes; the word and the
/// index just past it.
fn read_word(chars: &[char], start: usize) -> Result<(String, usize), SplitError> {
    let mut word = String::new();
    let mut i = start;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() || is_operator_start(c) {
            break;
        }
        match c {
            '\'' => {
                i += 1;
                let close = chars[i..]
                    .iter()
                    .position(|c| *c == '\'')
                    .ok_or(SplitError::UnterminatedQuote)?;
                word.extend(&chars[i..i + close]);
                i += close + 1;
            }
            '"' => {
                i += 1;
                loop {
                    let Some(&d) = chars.get(i) else {
                        return Err(SplitError::UnterminatedQuote);
                    };
                    match d {
                        '"' => {
                            i += 1;
                            break;
                        }
                        // Inside double quotes a backslash escapes only
                        // these (POSIX §2.2.3); before anything else it is
                        // literal.
                        '\\' => match chars.get(i + 1) {
                            Some(&e) if matches!(e, '"' | '\\' | '$' | '`') => {
                                word.push(e);
                                i += 2;
                            }
                            Some('\n') => i += 2,
                            _ => {
                                word.push('\\');
                                i += 1;
                            }
                        },
                        other => {
                            word.push(other);
                            i += 1;
                        }
                    }
                }
            }
            '\\' => match chars.get(i + 1) {
                // A backslash-newline is a line continuation.
                Some('\n') => i += 2,
                Some(&e) => {
                    word.push(e);
                    i += 2;
                }
                None => {
                    word.push('\\');
                    i += 1;
                }
            },
            other => {
                word.push(other);
                i += 1;
            }
        }
    }
    Ok((word, i))
}

/// A simple command: its words, with the operator that ended it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Command {
    /// The command's words, redirections removed.
    pub words: Vec<String>,
    /// The index into [`Split::heredocs`] of the body fed to its standard
    /// input, when it was introduced with `<<`.
    pub heredoc: Option<usize>,
    /// Whether a redirection other than a here-document touched it (an
    /// output redirect means its standard output did not reach the result).
    pub redirected: bool,
}

/// The simple commands of a split line, grouped by the operator that joins
/// them: `groups[i]` is the pipeline (commands joined by `|`) of the i-th
/// list item (items joined by `&&`, `||`, `;`, `&` or a newline).
pub fn pipelines(split: &Split) -> Vec<Vec<Command>> {
    let mut groups: Vec<Vec<Command>> = vec![Vec::new()];
    let mut current = Command {
        words: Vec::new(),
        heredoc: None,
        redirected: false,
    };
    let mut heredoc_slot = 0;
    let mut iter = split.tokens.iter().peekable();
    let flush = |current: &mut Command, groups: &mut Vec<Vec<Command>>| {
        if !current.words.is_empty() || current.heredoc.is_some() {
            groups.last_mut().expect("a group exists").push(std::mem::replace(
                current,
                Command {
                    words: Vec::new(),
                    heredoc: None,
                    redirected: false,
                },
            ));
        }
    };
    while let Some(token) = iter.next() {
        match token {
            Token::Word(word) => current.words.push(word.clone()),
            Token::Op(op) => match op.as_str() {
                "|" => flush(&mut current, &mut groups),
                "&&" | "||" | ";" | "&" | "\n" | ";;" => {
                    flush(&mut current, &mut groups);
                    if !groups.last().is_some_and(Vec::is_empty) {
                        groups.push(Vec::new());
                    }
                }
                "<<" | "<<-" => {
                    // Its delimiter word follows; the body was read by `split`.
                    iter.next();
                    current.heredoc = Some(heredoc_slot);
                    heredoc_slot += 1;
                }
                _ => {
                    // A redirection: its target word is not an argument.
                    current.redirected |= op.starts_with('>') || op.contains('>');
                    iter.next();
                }
            },
        }
    }
    flush(&mut current, &mut groups);
    groups.retain(|group| !group.is_empty());
    groups
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(line: &str) -> Vec<String> {
        split(line)
            .expect("splits")
            .tokens
            .into_iter()
            .filter_map(|token| match token {
                Token::Word(word) => Some(word),
                Token::Op(_) => None,
            })
            .collect()
    }

    #[test]
    fn quotes_and_escapes_are_removed_like_a_shell_does() {
        assert_eq!(
            words("sed -n '10,40p' src/a.rs"),
            ["sed", "-n", "10,40p", "src/a.rs"]
        );
        assert_eq!(words(r#"cat "my file.txt""#), ["cat", "my file.txt"]);
        assert_eq!(words(r"cat my\ file.txt"), ["cat", "my file.txt"]);
        assert_eq!(words(r#"echo "a\"b" 'c\d'"#), ["echo", "a\"b", r"c\d"]);
        assert_eq!(words("echo a'b'\"c\"d"), ["echo", "abcd"]);
        // No expansion: the word stays literal text.
        assert_eq!(words("cat $HOME/x"), ["cat", "$HOME/x"]);
    }

    #[test]
    fn operators_are_separate_tokens_and_group_into_pipelines() {
        let parsed = split("nl -ba src/b.rs | sed -n '3,8p' && echo done").expect("splits");
        let groups = pipelines(&parsed);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].len(), 2);
        assert_eq!(groups[0][0].words, ["nl", "-ba", "src/b.rs"]);
        assert_eq!(groups[0][1].words, ["sed", "-n", "3,8p"]);
        assert_eq!(groups[1][0].words, ["echo", "done"]);
    }

    #[test]
    fn a_heredoc_body_is_read_from_the_lines_after_its_introducer() {
        let line = "apply_patch <<'PATCH'\n*** Begin Patch\n*** End Patch\nPATCH";
        let parsed = split(line).expect("splits");
        assert_eq!(parsed.heredocs, ["*** Begin Patch\n*** End Patch\n"]);
        let groups = pipelines(&parsed);
        assert_eq!(groups[0][0].words, ["apply_patch"]);
        assert_eq!(groups[0][0].heredoc, Some(0));
    }

    #[test]
    fn output_redirection_is_noted_and_its_target_is_not_an_argument() {
        let parsed = split("cat a.txt > out.txt").expect("splits");
        let groups = pipelines(&parsed);
        assert_eq!(groups[0][0].words, ["cat", "a.txt"]);
        assert!(groups[0][0].redirected);
    }

    #[test]
    fn what_a_shell_would_reject_is_not_split() {
        assert_eq!(split("cat 'oops"), Err(SplitError::UnterminatedQuote));
        assert_eq!(split("cat \"oops"), Err(SplitError::UnterminatedQuote));
        assert_eq!(split("cat <<"), Err(SplitError::MissingHeredocDelimiter));
        assert_eq!(
            split("cat <<EOF\nno end"),
            Err(SplitError::UnterminatedHeredoc)
        );
        assert_eq!(split("cat <<EOF"), Err(SplitError::UnterminatedHeredoc));
    }

    #[test]
    fn a_file_descriptor_against_a_redirection_is_not_an_argument() {
        let parsed = split("rg -n beta src 2>/dev/null").expect("splits");
        let groups = pipelines(&parsed);
        assert_eq!(groups[0][0].words, ["rg", "-n", "beta", "src"]);
        assert!(groups[0][0].redirected);
        let merged = split("rg beta src 2>&1").expect("splits");
        assert_eq!(pipelines(&merged)[0][0].words, ["rg", "beta", "src"]);
    }

    #[test]
    fn comments_are_dropped() {
        assert_eq!(words("cat a # not a word\n"), ["cat", "a"]);
    }

    /// Inside double quotes a backslash keeps its special meaning only before
    /// `$`, `` ` ``, `"`, `\` and a newline (POSIX Shell Command Language
    /// §2.2.3, the quoting this module implements); before any other
    /// character it is literal and stays in the word, so a pattern quoted for
    /// `grep` keeps its escapes. A backslash-newline there is a line
    /// continuation (§2.2.1) and leaves nothing.
    #[test]
    fn inside_double_quotes_a_backslash_escapes_only_what_posix_lists() {
        assert_eq!(
            words(r#"grep -n "beta_1\|beta_2" src/b.rs"#),
            ["grep", "-n", r"beta_1\|beta_2", "src/b.rs"]
        );
        assert_eq!(
            words(r#"echo "\$HOME \`pwd\` \\ \"q\"""#),
            ["echo", r#"$HOME `pwd` \ "q""#]
        );
        assert_eq!(words("echo \"one\\\ntwo\""), ["echo", "onetwo"]);
    }
}
