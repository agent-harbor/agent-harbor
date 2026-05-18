// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Text adaptation for local TTS backends.
//!
//! The adapter turns screen-oriented content into short spoken summaries for
//! constructs that are usually unpleasant or unhelpful when read verbatim:
//! fenced code blocks, markdown tables, long URLs, and dense log excerpts.

use url::Url;

const LONG_URL_THRESHOLD: usize = 56;
const MIN_LOG_GROUP_LINES: usize = 3;

/// Result of adapting text for speech synthesis.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentAdaptation {
    pub text: String,
    pub rules_applied: Vec<ContentAdaptationRule>,
}

/// Adaptation rules applied to a text fragment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentAdaptationRule {
    CodeBlock,
    LongUrl,
    MarkdownTable,
    NoisyLog,
}

/// Adapt screen-oriented text into a deterministic speech-friendly form.
pub fn adapt_tts_content(input: &str) -> ContentAdaptation {
    let mut rules = Vec::new();
    let without_code = adapt_code_blocks(input, &mut rules);
    let without_tables = adapt_markdown_tables(&without_code, &mut rules);
    let without_urls = adapt_long_urls(&without_tables, &mut rules);
    let without_logs = adapt_noisy_logs(&without_urls, &mut rules);

    ContentAdaptation {
        text: normalize_spoken_whitespace(&without_logs),
        rules_applied: rules,
    }
}

fn adapt_code_blocks(input: &str, rules: &mut Vec<ContentAdaptationRule>) -> String {
    let mut output = Vec::new();
    let mut lines = input.lines();

    while let Some(line) = lines.next() {
        let trimmed = line.trim_start();
        if let Some(language) = trimmed.strip_prefix("```") {
            let language = language.trim();
            let mut line_count = 0usize;
            for body_line in lines.by_ref() {
                if body_line.trim_start().starts_with("```") {
                    break;
                }
                line_count += 1;
            }
            rules.push(ContentAdaptationRule::CodeBlock);
            let language = if language.is_empty() {
                "plain text"
            } else {
                language
            };
            output.push(format!(
                "Code block in {language}, {line_count} {}.",
                plural(line_count, "line", "lines")
            ));
        } else {
            output.push(line.to_string());
        }
    }

    output.join("\n")
}

fn adapt_markdown_tables(input: &str, rules: &mut Vec<ContentAdaptationRule>) -> String {
    let lines: Vec<&str> = input.lines().collect();
    let mut output = Vec::new();
    let mut index = 0usize;

    while index < lines.len() {
        if index + 1 < lines.len()
            && is_table_row(lines[index])
            && is_table_separator(lines[index + 1])
        {
            let columns = table_column_count(lines[index]);
            let mut end = index + 2;
            while end < lines.len() && is_table_row(lines[end]) {
                end += 1;
            }
            let data_rows = end.saturating_sub(index + 2);
            rules.push(ContentAdaptationRule::MarkdownTable);
            output.push(format!(
                "Table with {columns} {} and {data_rows} data {}.",
                plural(columns, "column", "columns"),
                plural(data_rows, "row", "rows")
            ));
            index = end;
        } else {
            output.push(lines[index].to_string());
            index += 1;
        }
    }

    output.join("\n")
}

fn adapt_long_urls(input: &str, rules: &mut Vec<ContentAdaptationRule>) -> String {
    let mut output = String::with_capacity(input.len());
    let mut token = String::new();

    for ch in input.chars() {
        if ch.is_whitespace() {
            flush_url_token(&mut output, &token, rules);
            token.clear();
            output.push(ch);
        } else {
            token.push(ch);
        }
    }
    flush_url_token(&mut output, &token, rules);

    output
}

fn flush_url_token(output: &mut String, token: &str, rules: &mut Vec<ContentAdaptationRule>) {
    if token.len() <= LONG_URL_THRESHOLD {
        output.push_str(token);
        return;
    }

    let trimmed = token.trim_end_matches(|ch: char| [',', '.', ')', ']', '}'].contains(&ch));
    let trailing = &token[trimmed.len()..];
    if let Ok(url) = Url::parse(trimmed) {
        if matches!(url.scheme(), "http" | "https") {
            rules.push(ContentAdaptationRule::LongUrl);
            let host = url.host_str().unwrap_or("unknown host");
            output.push_str("link to ");
            output.push_str(host);
            output.push_str(", path omitted");
            output.push_str(trailing);
            return;
        }
    }

    output.push_str(token);
}

fn adapt_noisy_logs(input: &str, rules: &mut Vec<ContentAdaptationRule>) -> String {
    let lines: Vec<&str> = input.lines().collect();
    let mut output = Vec::new();
    let mut index = 0usize;

    while index < lines.len() {
        if !is_noisy_log_line(lines[index]) {
            output.push(lines[index].to_string());
            index += 1;
            continue;
        }

        let start = index;
        let mut errors = 0usize;
        let mut warnings = 0usize;
        while index < lines.len() && is_noisy_log_line(lines[index]) {
            let upper = lines[index].to_ascii_uppercase();
            if upper.contains("ERROR") || upper.contains("FATAL") {
                errors += 1;
            }
            if upper.contains("WARN") {
                warnings += 1;
            }
            index += 1;
        }

        let count = index - start;
        if count >= MIN_LOG_GROUP_LINES {
            rules.push(ContentAdaptationRule::NoisyLog);
            output.push(format!(
                "Log excerpt with {count} lines, {errors} errors, and {warnings} warnings."
            ));
        } else {
            output.extend(lines[start..index].iter().map(|line| (*line).to_string()));
        }
    }

    output.join("\n")
}

fn is_table_row(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.contains('|') && table_column_count(trimmed) >= 2
}

fn table_column_count(line: &str) -> usize {
    line.trim_matches('|').split('|').filter(|cell| !cell.trim().is_empty()).count()
}

fn is_table_separator(line: &str) -> bool {
    let trimmed = line.trim().trim_matches('|');
    let cells: Vec<_> = trimmed.split('|').map(str::trim).collect();
    cells.len() >= 2
        && cells.iter().all(|cell| {
            let without_alignment = cell.trim_matches(':');
            without_alignment.len() >= 3 && without_alignment.chars().all(|ch| ch == '-')
        })
}

fn is_noisy_log_line(line: &str) -> bool {
    let trimmed = line.trim_start();
    let upper = trimmed.to_ascii_uppercase();
    upper.starts_with("ERROR")
        || upper.starts_with("WARN")
        || upper.starts_with("INFO")
        || upper.starts_with("DEBUG")
        || upper.starts_with("TRACE")
        || upper.starts_with("FATAL")
        || upper.starts_with("AT ")
        || upper.starts_with("CAUSED BY:")
        || upper.contains(" ERROR ")
        || upper.contains(" WARN ")
        || upper.contains(" INFO ")
        || upper.contains(" DEBUG ")
        || upper.contains(" TRACE ")
        || upper.contains("[ERROR]")
        || upper.contains("[WARN]")
        || upper.contains("[INFO]")
        || upper.contains("[DEBUG]")
        || upper.contains("[TRACE]")
}

fn normalize_spoken_whitespace(input: &str) -> String {
    let mut output = Vec::new();
    let mut previous_blank = false;

    for line in input.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if !previous_blank {
                output.push(String::new());
                previous_blank = true;
            }
        } else {
            output.push(trimmed.to_string());
            previous_blank = false;
        }
    }

    output.join("\n").trim().to_string()
}

fn plural<'a>(count: usize, singular: &'a str, plural: &'a str) -> &'a str {
    if count == 1 { singular } else { plural }
}
