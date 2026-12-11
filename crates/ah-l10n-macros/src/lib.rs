// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `t!` and `tn!` source-text message macros (specs/Localization.md
//! § Message API). Use them through `ah_l10n`, which re-exports them.
//!
//! Each call is checked at compile time (the literal parses, every
//! placeholder is bound, no unknown argument is passed), hashed to its key
//! and expanded to an `ah_l10n::Msg` that carries the English Fluent entry,
//! so a build without compiled catalogs still renders English.

use proc_macro::TokenStream;
use proc_macro2::{Span, TokenStream as TokenStream2};
use quote::quote;
use syn::parse_macro_input;

#[path = "../../ah-l10n/src/shared/args.rs"]
mod args;
#[path = "../../ah-l10n/src/shared/describe.rs"]
#[allow(dead_code)]
mod describe;
#[path = "../../ah-l10n/src/shared/key.rs"]
#[allow(dead_code)]
mod key;
#[path = "../../ah-l10n/src/shared/literal.rs"]
#[allow(dead_code)]
mod literal;
#[path = "../../ah-l10n/src/shared/namespace.rs"]
#[allow(dead_code)]
mod namespace;

/// A message named by its English text: `t!("Save draft")`,
/// `t!("{$user} replied", user = name)`, `t!("Open", ctx = "verb")`,
/// `t!("{$user} is online", vars(gender = g))`.
///
/// A placeholder with no named argument binds the local variable of the same
/// name. Options: `ctx` (disambiguating context), `comment` (a translator
/// note), `id` (an explicit key for a message whose wording will change).
#[proc_macro]
pub fn t(input: TokenStream) -> TokenStream {
    let args::TInput(parsed) = parse_macro_input!(input as args::TInput);
    expand(&parsed, false).unwrap_or_else(|e| e.to_compile_error()).into()
}

/// A message whose only variation is plural:
/// `tn!("{$count} file", "{$count} files", count = n)`. The first named
/// argument is the count; it must be a number.
#[proc_macro]
pub fn tn(input: TokenStream) -> TokenStream {
    let args::TnInput(parsed) = parse_macro_input!(input as args::TnInput);
    expand(&parsed, true).unwrap_or_else(|e| e.to_compile_error()).into()
}

fn crate_namespace() -> Result<String, String> {
    let dir = std::env::var("CARGO_MANIFEST_DIR")
        .map_err(|_| "CARGO_MANIFEST_DIR is not set".to_string())?;
    let package = std::env::var("CARGO_PKG_NAME").unwrap_or_default();
    namespace::resolve(std::path::Path::new(&dir), &package)
}

fn expand(parsed: &args::MacroInput, plural: bool) -> syn::Result<TokenStream2> {
    let described = describe::describe(parsed, plural)?;
    let ns = crate_namespace().map_err(|message| syn::Error::new(Span::call_site(), message))?;
    let literal_span = parsed.texts[0].span();

    let mut bindings = Vec::new();
    for (index, binding) in parsed.args.iter().enumerate() {
        let name = binding.name.to_string();
        let value = &binding.value;
        if plural && index == 0 {
            bindings.push(quote! { (#name, ::ah_l10n::__private::num_arg(&(#value))) });
        } else {
            bindings.push(quote! { (#name, ::ah_l10n::ToArg::to_arg(&(#value))) });
        }
    }
    // Placeholders without a named argument capture the local of that name;
    // the span of the literal makes the identifier resolve at the call site
    // and points an "unbound" error at the text.
    let named: Vec<String> = parsed.args.iter().map(|b| b.name.to_string()).collect();
    for name in &described.placeholders {
        if named.contains(name) {
            continue;
        }
        let ident = syn::Ident::new(name, literal_span);
        bindings.push(quote! { (#name, ::ah_l10n::ToArg::to_arg(&(#ident))) });
    }
    for binding in &parsed.vars {
        let name = binding.name.to_string();
        let value = &binding.value;
        bindings.push(quote! { (#name, ::ah_l10n::ToArg::to_arg(&(#value))) });
    }

    let fluent_id = &described.fluent_id;
    let entry = &described.entry;
    let key = described.key;
    Ok(quote! {
        ::ah_l10n::__private::literal_msg(
            #ns,
            #fluent_id,
            #entry,
            #key,
            ::std::vec![#(#bindings),*],
        )
    })
}
