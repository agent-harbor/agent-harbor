// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use proc_macro::TokenStream;
use quote::{format_ident, quote};
use syn::{ItemFn, LitStr, parse_macro_input};

/// Expand a scenario test into a Tokio test that constructs a ScenarioHarness.
///
/// The wrapped function must be async and accept one `ScenarioHarness` argument.
/// The scenario path is resolved relative to the consuming crate's
/// `CARGO_MANIFEST_DIR`.
#[proc_macro_attribute]
pub fn scenario_test(attr: TokenStream, item: TokenStream) -> TokenStream {
    let scenario_path = parse_macro_input!(attr as LitStr);
    let input = parse_macro_input!(item as ItemFn);

    let attrs = input.attrs;
    let vis = input.vis;
    let sig = input.sig;
    let name = sig.ident.clone();
    let impl_name = format_ident!("__{}_scenario_impl", name);
    let block = input.block;

    if sig.asyncness.is_none() {
        return syn::Error::new_spanned(
            sig.fn_token,
            "#[scenario_test] can only be used on async functions",
        )
        .to_compile_error()
        .into();
    }

    let mut impl_sig = sig.clone();
    impl_sig.ident = impl_name.clone();

    let expanded = quote! {
        #(#attrs)*
        #[tokio::test]
        #vis async fn #name() -> ::anyhow::Result<()> {
            #impl_sig #block

            let scenario_path = ::std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join(#scenario_path);
            let harness = ::ide_e2e_harness::ScenarioHarness::start(&scenario_path).await?;
            #impl_name(harness).await
        }
    };

    expanded.into()
}
