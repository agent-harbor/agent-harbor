// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The history search language and its compilation to FTS5 MATCH
//! expressions (`specs/Sensitive-Data-Sources.md` § "History conversation
//! model and delivery as implemented (SDS8)").
//!
//! The language is deliberately small, because agents type queries and the
//! FTS5 query syntax ([https://sqlite.org/fts5.html#full_text_query_syntax])
//! has operators an agent should not be able to reach: column filters
//! (`title:`), `NEAR(…)`, `^`, `AND`/`OR`/`NOT` and parentheses change what is
//! matched, and a malformed expression is an error the caller would see. So:
//!
//! - whitespace separates **terms**, and every term must match (implicit AND);
//! - `"…"` is a **phrase** (an unterminated quote runs to the end);
//! - a bare word ending in `*` is a **prefix** of at least
//!   [`MIN_PREFIX_CHARS`] characters;
//! - everything else is literal text: `OR`, `NEAR(`, `title:x`, `^x`, `-x` and
//!   SQL are just words.
//!
//! Every term is emitted as an FTS5 string literal (`"…"` with `"` doubled),
//! the only FTS5 construct that cannot contain an operator, and the
//! expression is bound as a statement parameter, never spliced into SQL.

use super::HistoryError;

/// The longest query accepted, in bytes.
pub const MAX_QUERY_BYTES: usize = 512;
/// The most terms a query may have.
pub const MAX_QUERY_TERMS: usize = 16;
/// The shortest prefix a `word*` term may have, in characters.
pub const MIN_PREFIX_CHARS: usize = 3;
/// The shortest term the substring (trigram) index can match, in characters
/// ([https://sqlite.org/fts5.html#the_trigram_tokenizer]).
pub const MIN_SUBSTRING_CHARS: usize = 3;

/// How a term matches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TermKind {
    /// A word (or the words of a bare token with punctuation in it).
    Word,
    /// A quoted phrase.
    Phrase,
    /// A word prefix (`lant*`).
    Prefix,
}

/// One term of a query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryTerm {
    /// The term's text, without quotes or the prefix star.
    pub text: String,
    /// How it matches.
    pub kind: TermKind,
}

/// A parsed history query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryQuery {
    raw: String,
    terms: Vec<QueryTerm>,
}

impl HistoryQuery {
    /// Parse `raw`.
    ///
    /// # Errors
    ///
    /// [`HistoryError::InvalidQuery`] for an empty or overlong query, more
    /// than [`MAX_QUERY_TERMS`] terms, a prefix shorter than
    /// [`MIN_PREFIX_CHARS`], or a query with nothing to search for (only
    /// punctuation).
    pub fn parse(raw: &str) -> Result<Self, HistoryError> {
        if raw.len() > MAX_QUERY_BYTES {
            return Err(HistoryError::InvalidQuery(format!(
                "the query is longer than {MAX_QUERY_BYTES} bytes"
            )));
        }
        if raw.chars().any(|c| c.is_control() && !c.is_whitespace()) {
            return Err(HistoryError::InvalidQuery(
                "the query contains a control character".to_string(),
            ));
        }
        let mut terms = Vec::new();
        let mut chars = raw.chars().peekable();
        while let Some(&c) = chars.peek() {
            if c.is_whitespace() {
                chars.next();
                continue;
            }
            if c == '"' {
                chars.next();
                let mut text = String::new();
                for c in chars.by_ref() {
                    if c == '"' {
                        break;
                    }
                    text.push(c);
                }
                push_term(&mut terms, text, TermKind::Phrase)?;
                continue;
            }
            let mut token = String::new();
            while let Some(&c) = chars.peek() {
                if c.is_whitespace() || c == '"' {
                    break;
                }
                token.push(c);
                chars.next();
            }
            if let Some(stem) = token.strip_suffix('*') {
                let stem = stem.trim_end_matches('*');
                if stem.chars().any(char::is_alphanumeric) {
                    let chars_in_stem = stem.chars().filter(|c| c.is_alphanumeric()).count();
                    if chars_in_stem < MIN_PREFIX_CHARS {
                        return Err(HistoryError::InvalidQuery(format!(
                            "a prefix search needs at least {MIN_PREFIX_CHARS} characters \
                             before the `*`"
                        )));
                    }
                    push_term(&mut terms, stem.to_string(), TermKind::Prefix)?;
                    continue;
                }
            }
            push_term(&mut terms, token, TermKind::Word)?;
        }
        if terms.is_empty() {
            return Err(HistoryError::InvalidQuery(
                "the query has no words to search for".to_string(),
            ));
        }
        Ok(Self {
            raw: raw.to_string(),
            terms,
        })
    }

    /// The query as given.
    pub fn raw(&self) -> &str {
        &self.raw
    }

    /// The terms.
    pub fn terms(&self) -> &[QueryTerm] {
        &self.terms
    }

    /// The MATCH expression for the word index (`unicode61`): every term as
    /// a string literal, prefixes with FTS5's `*` after the literal.
    pub fn fts_word_expression(&self) -> String {
        self.terms
            .iter()
            .map(|term| match term.kind {
                TermKind::Word | TermKind::Phrase => fts_string(&term.text),
                TermKind::Prefix => format!("{} *", fts_string(&term.text)),
            })
            .collect::<Vec<_>>()
            .join(" AND ")
    }

    /// The MATCH expression for the substring index (`trigram`), when every
    /// term is long enough for it to match; a prefix is matched as a
    /// substring there.
    pub fn fts_substring_expression(&self) -> Option<String> {
        let long_enough = self
            .terms
            .iter()
            .all(|term| term.text.trim().chars().count() >= MIN_SUBSTRING_CHARS);
        long_enough.then(|| {
            self.terms
                .iter()
                .map(|term| fts_string(term.text.trim()))
                .collect::<Vec<_>>()
                .join(" AND ")
        })
    }

    /// The lowercased words of the query a 3-gram lookup can narrow by
    /// (`Fts5HistoryStore`'s adapter-conversation candidates): words of at
    /// least three characters that `crate::chat_history::tokenize_words`
    /// keeps (not stop words, not secret-shaped).
    pub fn index_words(&self) -> Vec<String> {
        let mut words = Vec::new();
        for term in &self.terms {
            for word in
                term.text.split(|c: char| !c.is_alphanumeric()).filter(|word| !word.is_empty())
            {
                let lower = word.to_lowercase();
                if lower.chars().count() >= 3
                    && lower.len() <= 48
                    && !crate::chat_history::is_stop_word(&lower)
                    && !crate::chat_history::looks_like_high_entropy_secret(&lower)
                    && !words.contains(&lower)
                {
                    words.push(lower);
                }
            }
        }
        words
    }

    /// The PostgreSQL target of the query (FSA12's content store,
    /// `specs/Encrypted-Chat-History-Database.md` "The PostgreSQL content
    /// store"): one [`PostgresTerm`] per term, in term order. Every term
    /// must match, as every FTS5 term must.
    ///
    /// A term's words are what FTS5's `unicode61` tokenizer makes of it:
    /// the runs of letters and digits (FTS5 matches a string literal of
    /// several tokens as a phrase). They keep their case and accents: SQL
    /// folds them with the same functions the stored text is folded with
    /// (`to_tsquery`'s `simple` dictionary and `ah_history_fold`, after
    /// `ah_history_unaccent`), so both sides fold alike whatever the
    /// database's collation folds.
    pub fn postgres_terms(&self) -> Vec<PostgresTerm> {
        self.terms
            .iter()
            .filter_map(|term| {
                let words = unicode61_words(&term.text);
                if words.is_empty() {
                    return None;
                }
                let last = words.len() - 1;
                let tsquery = words
                    .iter()
                    .enumerate()
                    .map(|(index, word)| {
                        let lexeme = tsquery_lexeme(word);
                        if term.kind == TermKind::Prefix && index == last {
                            format!("{lexeme}:*")
                        } else {
                            lexeme
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(" <-> ");
                Some(PostgresTerm {
                    tsquery,
                    like_pattern: format!("%{}%", words.join("%")),
                })
            })
            .collect()
    }

    /// The whole query as one `tsquery` (`to_tsquery` syntax): every term's
    /// [`PostgresTerm::tsquery`] joined by `&`.
    pub fn tsquery_expression(&self) -> String {
        self.postgres_terms()
            .into_iter()
            .map(|term| term.tsquery)
            .collect::<Vec<_>>()
            .join(" & ")
    }

    /// The texts a snippet looks for, lowercased.
    pub fn needles(&self) -> Vec<String> {
        self.terms
            .iter()
            .map(|term| term.text.trim().to_lowercase())
            .filter(|text| !text.is_empty())
            .collect()
    }
}

fn push_term(terms: &mut Vec<QueryTerm>, text: String, kind: TermKind) -> Result<(), HistoryError> {
    // A term without a letter or digit has nothing an index tokenizes (`(`,
    // `-`, `*`); dropping it is what FTS5 would match anyway.
    if !text.chars().any(char::is_alphanumeric) {
        return Ok(());
    }
    if terms.len() == MAX_QUERY_TERMS {
        return Err(HistoryError::InvalidQuery(format!(
            "the query has more than {MAX_QUERY_TERMS} terms"
        )));
    }
    terms.push(QueryTerm { text, kind });
    Ok(())
}

/// How one term of a query matches a conversation of the PostgreSQL content
/// store ([`HistoryQuery::postgres_terms`]). A conversation is a candidate
/// for the term when the stored vector matches [`Self::tsquery`] or the
/// folded title or body is `LIKE` [`Self::like_pattern`]; the candidates are
/// then ranked in memory with FTS5, which drops the ones FTS5 does not
/// match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostgresTerm {
    /// The term in `to_tsquery` syntax: its words as quoted lexemes joined
    /// by `<->` (a phrase), the last one followed by `:*` for a prefix.
    /// Nothing in it is an operator a query could inject: every lexeme is
    /// a quoted run of letters and digits.
    pub tsquery: String,
    /// The term's words in order, with `%` before, between and after them:
    /// a `LIKE` pattern, folded in SQL like the text it is matched against
    /// (lowercased, unaccented), which `pg_trgm`'s GIN index serves. It matches wherever FTS5's word,
    /// phrase, prefix or trigram query matches, including inside a host
    /// name, an e-mail address or a path that PostgreSQL's parser keeps as
    /// one lexeme. The words hold no `%`, `_` or `\`, so the pattern needs
    /// no escaping.
    pub like_pattern: String,
}

/// The tokens FTS5's `unicode61` tokenizer makes of `text`: the runs of
/// letters and digits ([https://sqlite.org/fts5.html#unicode61_tokenizer]),
/// in their own case (SQL folds them, [`HistoryQuery::postgres_terms`]).
fn unicode61_words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_string)
        .collect()
}

/// `word` as a quoted `tsquery` lexeme: single quotes around it, with every
/// quote doubled and every backslash escaped
/// ([https://www.postgresql.org/docs/current/datatype-textsearch.html#DATATYPE-TSQUERY]).
pub fn tsquery_lexeme(word: &str) -> String {
    format!("'{}'", word.replace('\\', "\\\\").replace('\'', "''"))
}

/// `text` as an FTS5 string literal: double quotes around it and every
/// double quote inside doubled
/// ([https://sqlite.org/fts5.html#fts5_strings]).
pub fn fts_string(text: &str) -> String {
    format!("\"{}\"", text.replace('"', "\"\""))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(query: &HistoryQuery) -> Vec<(String, TermKind)> {
        query.terms().iter().map(|t| (t.text.clone(), t.kind)).collect()
    }

    #[test]
    fn words_phrases_and_prefixes_parse() {
        let query = HistoryQuery::parse(r#"  slate "grey heron" lant*  "#).expect("parse");
        assert_eq!(
            kinds(&query),
            [
                ("slate".to_string(), TermKind::Word),
                ("grey heron".to_string(), TermKind::Phrase),
                ("lant".to_string(), TermKind::Prefix),
            ]
        );
        assert_eq!(
            query.fts_word_expression(),
            r#""slate" AND "grey heron" AND "lant" *"#
        );
        assert_eq!(
            query.fts_substring_expression().as_deref(),
            Some(r#""slate" AND "grey heron" AND "lant""#)
        );
        assert_eq!(query.index_words(), ["slate", "grey", "heron", "lant"]);
    }

    /// FTS query escaping: every FTS5 operator and every quote is literal
    /// text inside a string literal, so no input changes the expression's
    /// structure.
    #[test]
    fn fts5_operators_are_literal_text() {
        for raw in [
            "title:secret",
            "NEAR(alpha beta)",
            "alpha OR beta",
            "alpha NOT beta",
            "^alpha",
            "-alpha +beta",
            "(alpha)",
            "alpha AND",
            "{title body}: alpha",
        ] {
            let query = HistoryQuery::parse(raw).expect(raw);
            let expression = query.fts_word_expression();
            // The expression is literals joined by AND: strip each literal
            // and only the joiners remain.
            let mut rest = expression.clone();
            for term in query.terms() {
                let literal = fts_string(&term.text);
                rest = rest.replacen(&literal, "", 1);
            }
            let structure: String = rest.split_whitespace().collect::<Vec<_>>().join(" ");
            assert!(
                structure.split(' ').all(|part| part == "AND" || part == "*" || part.is_empty()),
                "{raw}: {expression} leaves {structure:?}"
            );
        }
        let query = HistoryQuery::parse(r#"say "it's \"x\"" now"#).expect("quotes");
        assert!(query.fts_word_expression().contains(r#""it's \"#));
        let query = HistoryQuery::parse("a\"b").expect("embedded quote");
        assert_eq!(kinds(&query)[0].0, "a");
        assert_eq!(kinds(&query)[1], ("b".to_string(), TermKind::Phrase));
        assert_eq!(fts_string(r#"x"y"#), r#""x""y""#);
    }

    #[test]
    fn invalid_queries_are_refused() {
        assert!(matches!(
            HistoryQuery::parse(""),
            Err(HistoryError::InvalidQuery(_))
        ));
        assert!(matches!(
            HistoryQuery::parse("  ( ) * - "),
            Err(HistoryError::InvalidQuery(_))
        ));
        assert!(matches!(
            HistoryQuery::parse("ab*"),
            Err(HistoryError::InvalidQuery(_))
        ));
        assert!(matches!(
            HistoryQuery::parse(&"x".repeat(MAX_QUERY_BYTES + 1)),
            Err(HistoryError::InvalidQuery(_))
        ));
        let many = (0..=MAX_QUERY_TERMS).map(|i| format!("w{i}")).collect::<Vec<_>>().join(" ");
        assert!(matches!(
            HistoryQuery::parse(&many),
            Err(HistoryError::InvalidQuery(_))
        ));
        assert!(matches!(
            HistoryQuery::parse("a\u{0}b"),
            Err(HistoryError::InvalidQuery(_))
        ));
        // An unterminated quote runs to the end.
        let query = HistoryQuery::parse("\"open phrase").expect("unterminated");
        assert_eq!(
            kinds(&query),
            [("open phrase".to_string(), TermKind::Phrase)]
        );
    }

    /// The `tsquery` target: phrases with `<->`, a prefix's last word with
    /// `:*`, terms joined by `&`; and the folded `LIKE` patterns, the words
    /// in order. Operators and quotes of the input are never operators of
    /// the `tsquery`: only runs of letters and digits become lexemes.
    #[test]
    fn the_tsquery_target_quotes_every_lexeme() {
        let query = HistoryQuery::parse(r#"Slate "grey heron" lant* foo.bar*"#).expect("parse");
        let terms = query.postgres_terms();
        assert_eq!(
            terms.iter().map(|t| t.tsquery.as_str()).collect::<Vec<_>>(),
            [
                "'Slate'",
                "'grey' <-> 'heron'",
                "'lant':*",
                "'foo' <-> 'bar':*"
            ]
        );
        assert_eq!(
            terms.iter().map(|t| t.like_pattern.as_str()).collect::<Vec<_>>(),
            ["%Slate%", "%grey%heron%", "%lant%", "%foo%bar%"]
        );
        assert_eq!(
            query.tsquery_expression(),
            "'Slate' & 'grey' <-> 'heron' & 'lant':* & 'foo' <-> 'bar':*"
        );
        for raw in [
            "a & b",
            "x | y",
            "!z",
            "'quoted' <-> it",
            "back\\slash",
            "100%_done",
        ] {
            let query = HistoryQuery::parse(raw).expect(raw);
            for term in query.postgres_terms() {
                // Only quoted lexemes, `<->` and `:*` remain.
                let structure: String = term
                    .tsquery
                    .split(" <-> ")
                    .map(|lexeme| lexeme.trim_end_matches(":*"))
                    .all(|lexeme| {
                        lexeme.len() >= 2
                            && lexeme.starts_with('\'')
                            && lexeme.ends_with('\'')
                            && lexeme[1..lexeme.len() - 1].chars().all(char::is_alphanumeric)
                    })
                    .to_string();
                assert_eq!(structure, "true", "{raw}: {}", term.tsquery);
                assert!(
                    !term.like_pattern.contains('_') && !term.like_pattern.contains('\\'),
                    "{raw}: {}",
                    term.like_pattern
                );
            }
        }
        assert_eq!(tsquery_lexeme("it's"), "'it''s'");
        assert_eq!(tsquery_lexeme(r"a\b"), r"'a\\b'");
        // Accented and non-Latin letters are words, kept as they are: SQL
        // folds case and accents with the functions the stored text uses.
        let query = HistoryQuery::parse("Café Ωmega").expect("parse");
        assert_eq!(query.tsquery_expression(), "'Café' & 'Ωmega'");
    }

    #[test]
    fn short_terms_have_no_substring_expression_and_stop_words_do_not_narrow() {
        let query = HistoryQuery::parse("go lang").expect("parse");
        assert_eq!(query.fts_substring_expression(), None);
        assert_eq!(query.index_words(), ["lang"]);
        let query = HistoryQuery::parse("the with").expect("parse");
        assert!(query.index_words().is_empty());
    }
}
