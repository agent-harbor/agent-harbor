// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Parsing the arguments of `t!` and `tn!` (specs/Localization.md § Message
//! API). Shared by the procedural macros and the `syn` extractor through
//! `#[path]`, so both read a call site the same way.
//!
//! ```text
//! t!("text" [, option]* [, name = expr]* [, vars(name = expr, …)])
//! tn!("singular", "plural", count = expr [, option]* [, name = expr]* [, vars(…)])
//! option := ctx = "…" | comment = "…" | id = "…"
//! ```

use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::{Expr, Ident, LitStr, Token};

/// Option and argument names a placeholder may not use.
pub const RESERVED: &[&str] = &["ctx", "comment", "id", "vars"];

/// One `name = expr` binding.
pub struct Binding {
    pub name: Ident,
    pub value: Expr,
}

impl Parse for Binding {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let name: Ident = input.parse()?;
        input.parse::<Token![=]>()?;
        let value: Expr = input.parse()?;
        Ok(Binding { name, value })
    }
}

/// A parsed `t!` or `tn!` invocation.
pub struct MacroInput {
    /// One text for `t!`, singular and plural for `tn!`.
    pub texts: Vec<LitStr>,
    pub ctx: Option<LitStr>,
    pub comment: Option<LitStr>,
    pub id: Option<LitStr>,
    /// Named arguments in source order; for `tn!` the first is the count.
    pub args: Vec<Binding>,
    /// Declared arguments the English text does not render.
    pub vars: Vec<Binding>,
}

fn literal_text(input: ParseStream, what: &str) -> syn::Result<LitStr> {
    if input.peek(LitStr) {
        return input.parse();
    }
    let span = input.span();
    Err(syn::Error::new(
        span,
        format!(
            "{what} must be a string literal: a translator can only translate text the source spells out \
             (use Msg::verbatim for text that is not translated)"
        ),
    ))
}

impl MacroInput {
    /// Parses `count` texts and then the options and arguments.
    pub fn parse_with(input: ParseStream, count: usize, macro_name: &str) -> syn::Result<Self> {
        let mut texts = Vec::with_capacity(count);
        for index in 0..count {
            if index > 0 {
                input.parse::<Token![,]>()?;
            }
            let what = match (count, index) {
                (1, _) => format!("the text of {macro_name}!"),
                (_, 0) => format!("the singular text of {macro_name}!"),
                _ => format!("the plural text of {macro_name}!"),
            };
            texts.push(literal_text(input, &what)?);
        }
        let mut parsed = MacroInput {
            texts,
            ctx: None,
            comment: None,
            id: None,
            args: Vec::new(),
            vars: Vec::new(),
        };
        while !input.is_empty() {
            input.parse::<Token![,]>()?;
            if input.is_empty() {
                break;
            }
            let name: Ident = input.fork().parse()?;
            let key = name.to_string();
            if key == "vars" && input.peek2(syn::token::Paren) {
                input.parse::<Ident>()?;
                let content;
                syn::parenthesized!(content in input);
                let bindings = Punctuated::<Binding, Token![,]>::parse_terminated(&content)?;
                parsed.vars.extend(bindings);
                continue;
            }
            let binding: Binding = input.parse()?;
            let slot = match key.as_str() {
                "ctx" => Some(&mut parsed.ctx),
                "comment" => Some(&mut parsed.comment),
                "id" => Some(&mut parsed.id),
                _ => None,
            };
            match slot {
                Some(slot) => {
                    let Expr::Lit(syn::ExprLit {
                        lit: syn::Lit::Str(text),
                        ..
                    }) = binding.value
                    else {
                        return Err(syn::Error::new(
                            binding.name.span(),
                            format!("`{key}` takes a string literal"),
                        ));
                    };
                    if slot.is_some() {
                        return Err(syn::Error::new(
                            binding.name.span(),
                            format!("`{key}` given twice"),
                        ));
                    }
                    *slot = Some(text);
                }
                None => parsed.args.push(binding),
            }
        }
        Ok(parsed)
    }
}

/// `t!` input.
pub struct TInput(pub MacroInput);

impl Parse for TInput {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        MacroInput::parse_with(input, 1, "t").map(TInput)
    }
}

/// `tn!` input.
pub struct TnInput(pub MacroInput);

impl Parse for TnInput {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let parsed = MacroInput::parse_with(input, 2, "tn")?;
        if parsed.args.is_empty() {
            return Err(syn::Error::new(
                proc_macro2::Span::call_site(),
                "tn! needs its count argument after the two texts, e.g. `count = n`",
            ));
        }
        Ok(TnInput(parsed))
    }
}
