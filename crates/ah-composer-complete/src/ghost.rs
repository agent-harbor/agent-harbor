// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The ghost text after the caret: the continuation every item shares
//! after the typed needle, then the rest of the shortest item.

/// The two parts of the ghost text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ghost {
    /// What every item continues the needle with (case-insensitively); empty
    /// when the items diverge at once or one does not extend the needle.
    pub shared: String,
    /// The shortest item after the needle (the whole item when it does not
    /// start with the needle, a fuzzy match).
    pub shortest: String,
}

fn strip_prefix_ci<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let mut chars = text.char_indices();
    for p in prefix.chars() {
        let (_, c) = chars.next()?;
        if !c.to_lowercase().eq(p.to_lowercase()) {
            return None;
        }
    }
    Some(chars.next().map_or("", |(idx, _)| &text[idx..]))
}

/// The ghost of `items` (what each item's replacement adds after the trigger)
/// for the typed `needle`; `None` when there is no item.
pub fn ghost_text<S: AsRef<str>>(needle: &str, items: &[S]) -> Option<Ghost> {
    let shortest = items.iter().map(|s| s.as_ref()).min_by_key(|s| (s.chars().count(), *s))?;
    let shortest_rest = strip_prefix_ci(shortest, needle).unwrap_or(shortest).to_string();
    let rests: Option<Vec<&str>> =
        items.iter().map(|item| strip_prefix_ci(item.as_ref(), needle)).collect();
    let shared = match rests {
        Some(rests) => {
            let first = rests[0];
            let mut len = first.len();
            for rest in &rests[1..] {
                len = first
                    .char_indices()
                    .zip(rest.chars())
                    .take_while(|((_, a), b)| a == b)
                    .last()
                    .map_or(0, |((idx, a), _)| idx + a.len_utf8())
                    .min(len);
            }
            first[..len].to_string()
        }
        None => String::new(),
    };
    Some(Ghost {
        shared,
        shortest: shortest_rest,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_then_shortest() {
        let g = ghost_text("auth", &["authenticate", "authentication", "authorize"]).unwrap();
        assert_eq!(g.shared, "");
        assert_eq!(g.shortest, "orize");
        let g = ghost_text("authen", &["authenticate", "authentication"]).unwrap();
        assert_eq!(g.shared, "ticat");
        assert_eq!(g.shortest, "ticate");
        let g = ghost_text("AUTH", &["authorize"]).unwrap();
        assert_eq!((g.shared.as_str(), g.shortest.as_str()), ("orize", "orize"));
    }

    #[test]
    fn a_fuzzy_match_shows_whole_and_nothing_is_none() {
        let g = ghost_text("autoc", &["webui/autocomplete-vm.ts", "x/autocomplete/"]).unwrap();
        assert_eq!(g.shared, "");
        assert_eq!(g.shortest, "x/autocomplete/");
        assert_eq!(ghost_text::<&str>("x", &[]), None);
    }
}
