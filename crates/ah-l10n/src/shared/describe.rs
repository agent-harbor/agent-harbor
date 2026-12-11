// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! From a parsed `t!`/`tn!` call to the message it names: its key, catalog
//! ID, English Fluent entry and arguments, with every compile-time check of
//! specs/Localization.md § Message API ("What each compiler checks"): the
//! literal parses, every placeholder is bound, no unknown argument is passed.
//!
//! Shared by the procedural macros and the extractor through `#[path]`;
//! expects `super::{args, key, literal}` beside it.

use super::args::{Binding, MacroInput, RESERVED};
use super::key;
use super::literal::{self, Piece};

/// The message a call site names.
pub struct Described {
    pub key: u64,
    /// Catalog identifier: `t-` and the key's spelling.
    pub fluent_id: String,
    /// The English Fluent entry (`t-… = …`), ending in a newline.
    pub entry: String,
    pub ctx: Option<String>,
    pub comment: Option<String>,
    pub explicit_id: Option<String>,
    /// English texts as written (one for `t!`, two for `tn!`).
    pub texts: Vec<String>,
    /// Placeholders in first-use order.
    pub placeholders: Vec<String>,
    /// For `tn!`, the count argument's name.
    pub count: Option<String>,
    /// Declared arguments the English text does not render.
    pub vars: Vec<String>,
}

fn err(span: proc_macro2::Span, message: impl std::fmt::Display) -> syn::Error {
    syn::Error::new(span, message)
}

/// Validates a call and computes its message. `plural` selects `tn!` rules.
pub fn describe(input: &MacroInput, plural: bool) -> syn::Result<Described> {
    let mut pieces: Vec<Vec<Piece>> = Vec::new();
    for text in &input.texts {
        let value = text.value();
        let scanned = literal::scan(&value).map_err(|message| err(text.span(), message))?;
        pieces.push(scanned);
    }
    let mut placeholders: Vec<String> = Vec::new();
    for scanned in &pieces {
        for name in literal::placeholders(scanned) {
            if !placeholders.contains(&name) {
                placeholders.push(name);
            }
        }
    }
    let first_span = input.texts[0].span();
    for name in &placeholders {
        if RESERVED.contains(&name.as_str()) {
            return Err(err(
                first_span,
                format!(
                    "`{{${name}}}`: `{name}` is reserved for an option; rename the placeholder"
                ),
            ));
        }
    }

    let count = if plural {
        Some(input.args[0].name.to_string())
    } else {
        None
    };
    let mut seen: Vec<String> = Vec::new();
    for Binding { name, .. } in input.args.iter().chain(input.vars.iter()) {
        let text = name.to_string();
        if seen.contains(&text) {
            return Err(err(name.span(), format!("argument `{text}` given twice")));
        }
        if RESERVED.contains(&text.as_str()) {
            return Err(err(
                name.span(),
                format!("`{text}` is an option name, not an argument"),
            ));
        }
        seen.push(text);
    }
    for (index, Binding { name, .. }) in input.args.iter().enumerate() {
        let text = name.to_string();
        let is_count = plural && index == 0;
        if !is_count && !placeholders.contains(&text) {
            return Err(err(
                name.span(),
                format!(
                    "unknown argument `{text}`: the text has no {{${text}}} \
                     (pass it in vars({text} = …) if a translation selects on it)"
                ),
            ));
        }
    }
    for Binding { name, .. } in &input.vars {
        let text = name.to_string();
        if placeholders.contains(&text) {
            return Err(err(
                name.span(),
                format!(
                    "`{text}` is rendered by the text; pass it as `{text} = …`, not in vars(…)"
                ),
            ));
        }
        if !literal::is_var_name(&text) {
            return Err(err(
                name.span(),
                format!("`{text}` is not a valid argument name"),
            ));
        }
    }

    let ctx = input.ctx.as_ref().map(|c| c.value());
    let explicit_id = input.id.as_ref().map(|i| i.value());
    let texts: Vec<String> = input.texts.iter().map(|t| t.value()).collect();
    let key = match (&explicit_id, plural) {
        (Some(id), _) => key::id_key(id),
        (None, false) => key::literal_key(ctx.as_deref(), &texts[0]),
        (None, true) => key::plural_key(
            ctx.as_deref(),
            count.as_deref().unwrap_or(""),
            &texts[0],
            &texts[1],
        ),
    };
    let fluent_id = key::spell(key);
    let entry = if plural {
        literal::plural_entry(
            &fluent_id,
            count.as_deref().unwrap_or(""),
            &pieces[0],
            &pieces[1],
        )
    } else {
        literal::literal_entry(&fluent_id, &pieces[0])
    };
    if let Err((_, errors)) = fluent_syntax::parser::parse(entry.as_str()) {
        return Err(err(
            first_span,
            format!(
                "internal error: the literal encodes to Fluent that does not parse ({errors:?}): {entry}"
            ),
        ));
    }
    Ok(Described {
        key,
        fluent_id,
        entry,
        ctx,
        comment: input.comment.as_ref().map(|c| c.value()),
        explicit_id,
        texts,
        placeholders,
        count,
        vars: input.vars.iter().map(|b| b.name.to_string()).collect(),
    })
}
