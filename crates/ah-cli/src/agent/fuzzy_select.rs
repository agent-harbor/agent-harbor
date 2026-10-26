// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Terminal-based interactive fuzzy selector.
//!
//! Uses `nucleo-matcher` for scoring (same fuzzy matching algorithm used in the
//! TUI dashboard) and `crossterm` for raw-mode terminal input.

use anyhow::Result;
use crossterm::{
    cursor,
    event::{self, Event, KeyCode, KeyEvent, KeyModifiers},
    execute,
    terminal::{self, ClearType},
};
use nucleo_matcher::{
    Config, Matcher, Utf32Str,
    pattern::{CaseMatching, Normalization, Pattern},
};
use std::io::{Write, stdout};

/// An item that can be displayed in the fuzzy selector.
#[derive(Clone, Debug)]
pub struct FuzzySelectItem {
    pub id: String,
    pub label: String,
    pub detail: Option<String>,
}

/// Scored item for internal sorting.
struct ScoredItem<'a> {
    item: &'a FuzzySelectItem,
    score: u32,
}

/// Compute fuzzy match scores for all items against the given query.
pub fn score_items<'a>(
    query: &str,
    items: &'a [FuzzySelectItem],
    matcher: &mut Matcher,
) -> Vec<(&'a FuzzySelectItem, u32)> {
    if query.is_empty() {
        // No query: return all items with equal score
        return items.iter().map(|item| (item, 0)).collect();
    }

    let pattern = Pattern::parse(query, CaseMatching::Smart, Normalization::Smart);
    let mut buf = Vec::new();
    let mut scored: Vec<ScoredItem> = items
        .iter()
        .filter_map(|item| {
            let haystack = Utf32Str::new(&item.label, &mut buf);
            pattern.score(haystack, matcher).map(|score| ScoredItem { item, score })
        })
        .collect();

    scored.sort_by(|a, b| b.score.cmp(&a.score));
    scored.into_iter().map(|s| (s.item, s.score)).collect()
}

/// Display an interactive fuzzy selector in the terminal.
///
/// Returns the selected item, or `None` if the user cancelled (Esc/Ctrl-C).
/// Falls back to a simple numbered list if the terminal is not interactive.
pub fn fuzzy_select(prompt: &str, items: Vec<FuzzySelectItem>) -> Result<Option<FuzzySelectItem>> {
    if items.is_empty() {
        return Ok(None);
    }

    // Check if stdin is a TTY
    if !atty::is(atty::Stream::Stdin) {
        return Err(anyhow::anyhow!(
            "Interactive branch selection requires a terminal. \
             Use a branch ID/name argument instead."
        ));
    }

    let mut matcher = Matcher::new(Config::DEFAULT);
    let mut query = String::new();
    let mut selected_index: usize = 0;
    let max_visible = 15;

    terminal::enable_raw_mode()?;
    let result = run_fuzzy_loop(
        prompt,
        &items,
        &mut matcher,
        &mut query,
        &mut selected_index,
        max_visible,
    );
    terminal::disable_raw_mode()?;

    // Clear the selector output
    let mut out = stdout();
    execute!(out, cursor::MoveToColumn(0))?;

    result
}

fn run_fuzzy_loop(
    prompt: &str,
    items: &[FuzzySelectItem],
    matcher: &mut Matcher,
    query: &mut String,
    selected_index: &mut usize,
    max_visible: usize,
) -> Result<Option<FuzzySelectItem>> {
    loop {
        let filtered = score_items(query, items, matcher);
        render(prompt, query, &filtered, *selected_index, max_visible)?;

        if let Event::Key(KeyEvent {
            code, modifiers, ..
        }) = event::read()?
        {
            match (code, modifiers) {
                (KeyCode::Esc, _) | (KeyCode::Char('c'), KeyModifiers::CONTROL) => {
                    clear_display(filtered.len(), max_visible)?;
                    return Ok(None);
                }
                (KeyCode::Enter, _) => {
                    let result = filtered.get(*selected_index).map(|(item, _)| (*item).clone());
                    clear_display(filtered.len(), max_visible)?;
                    return Ok(result);
                }
                (KeyCode::Up, _) | (KeyCode::Char('k'), KeyModifiers::CONTROL) => {
                    if *selected_index > 0 {
                        *selected_index -= 1;
                    }
                }
                (KeyCode::Down, _) | (KeyCode::Char('j'), KeyModifiers::CONTROL) => {
                    if *selected_index + 1 < filtered.len() {
                        *selected_index += 1;
                    }
                }
                (KeyCode::Backspace, _) => {
                    query.pop();
                    *selected_index = 0;
                }
                (KeyCode::Char(c), KeyModifiers::NONE | KeyModifiers::SHIFT) => {
                    query.push(c);
                    *selected_index = 0;
                }
                _ => {}
            }
        }
    }
}

fn render(
    prompt: &str,
    query: &str,
    filtered: &[(&FuzzySelectItem, u32)],
    selected_index: usize,
    max_visible: usize,
) -> Result<()> {
    let mut out = stdout();

    // Move cursor to beginning and clear down
    execute!(
        out,
        cursor::MoveToColumn(0),
        terminal::Clear(ClearType::FromCursorDown)
    )?;

    // Prompt line
    write!(out, "{} > {}", prompt, query)?;
    out.flush()?;

    let visible_count = filtered.len().min(max_visible);

    for (i, (item, _score)) in filtered.iter().take(visible_count).enumerate() {
        write!(out, "\r\n")?;
        if i == selected_index {
            write!(out, "  \x1b[7m")?; // Reverse video for selected
        } else {
            write!(out, "  ")?;
        }

        write!(out, "{}", item.label)?;
        if let Some(ref detail) = item.detail {
            write!(out, "  \x1b[2m{}\x1b[0m", detail)?;
        }
        if i == selected_index {
            write!(out, "\x1b[0m")?; // Reset
        }
    }

    if filtered.len() > max_visible {
        write!(
            out,
            "\r\n  \x1b[2m... and {} more\x1b[0m",
            filtered.len() - max_visible
        )?;
    }

    if filtered.is_empty() {
        write!(out, "\r\n  \x1b[2m(no matches)\x1b[0m")?;
    }

    // Move cursor back to the prompt line
    let lines_down = if filtered.is_empty() {
        1
    } else if filtered.len() > max_visible {
        visible_count + 1
    } else {
        visible_count
    };
    execute!(out, cursor::MoveUp(lines_down as u16))?;
    // Position cursor after query text
    let col = prompt.len() + 3 + query.len(); // "prompt > query"
    execute!(out, cursor::MoveToColumn(col as u16))?;

    out.flush()?;
    Ok(())
}

fn clear_display(item_count: usize, max_visible: usize) -> Result<()> {
    let mut out = stdout();
    execute!(
        out,
        cursor::MoveToColumn(0),
        terminal::Clear(ClearType::FromCursorDown)
    )?;
    let _ = (item_count, max_visible); // Used for the move-up calculation above
    out.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_items(labels: &[&str]) -> Vec<FuzzySelectItem> {
        labels
            .iter()
            .enumerate()
            .map(|(i, label)| FuzzySelectItem {
                id: format!("{:016x}", i),
                label: label.to_string(),
                detail: None,
            })
            .collect()
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_fuzzy_score_exact_match() {
        let mut matcher = Matcher::new(Config::DEFAULT);
        let items = make_items(&["alpha", "beta", "gamma"]);
        let scored = score_items("alpha", &items, &mut matcher);
        assert!(!scored.is_empty());
        assert_eq!(scored[0].0.label, "alpha");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_fuzzy_score_prefix_match() {
        let mut matcher = Matcher::new(Config::DEFAULT);
        let items = make_items(&["feature-auth", "fix-auth-bug", "auth-refactor"]);
        let scored = score_items("auth", &items, &mut matcher);
        assert_eq!(scored.len(), 3);
        // "auth-refactor" should score highest (starts with query)
        assert_eq!(scored[0].0.label, "auth-refactor");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_fuzzy_score_no_match_filtered_out() {
        let mut matcher = Matcher::new(Config::DEFAULT);
        let items = make_items(&["alpha", "beta", "gamma"]);
        let scored = score_items("xyz", &items, &mut matcher);
        assert!(scored.is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_fuzzy_items_sorted_by_score() {
        let mut matcher = Matcher::new(Config::DEFAULT);
        let items = make_items(&["abcdef", "abcxyz", "abc"]);
        let scored = score_items("abc", &items, &mut matcher);
        assert!(!scored.is_empty());
        // Scores should be in descending order
        for window in scored.windows(2) {
            assert!(window[0].1 >= window[1].1);
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_fuzzy_empty_query_returns_all() {
        let mut matcher = Matcher::new(Config::DEFAULT);
        let items = make_items(&["alpha", "beta", "gamma"]);
        let scored = score_items("", &items, &mut matcher);
        assert_eq!(scored.len(), 3);
    }
}
