// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Harbor's localization runtime (specs/Localization.md § ah-l10n).
//!
//! - [`negotiate`]: the configured locale, then the OS locale, matched
//!   against the locales present; no match means `en`.
//! - [`Msg`]: the one message value, produced by [`t!`], [`tn!`] and the
//!   typed-ID functions [`build`] generates from a consumer's English catalogs.
//! - [`Localizer`]: formats messages through the providers the build selected
//!   (features `static`, `files`, `overrides`; without `static`, English only),
//!   with `en` fallback, bidi isolation for right-to-left locales only, the
//!   `en-XA`/`ar-XB` pseudo-locales and the locale's [`Direction`].
//!
//! Rust stays on Fluent until a MessageFormat 2 crate exists (L10N-AREQ4).

pub mod catalog;
mod localizer;
mod msg;
pub mod negotiate;
pub mod process;
pub mod pseudo;
#[doc(hidden)]
pub mod shared;

#[cfg(feature = "files")]
mod files;

#[cfg(feature = "build")]
pub mod build;
#[cfg(feature = "build")]
pub mod extract;
#[cfg(feature = "build")]
pub mod slint_tr;

pub use ah_l10n_macros::{t, tn};
pub use localizer::{
    Catalogs, Direction, Localizer, LocalizerBuilder, Override, PSEUDO_OFFERED, StaticCatalog,
};
pub use msg::{Arg, Msg, ToArg, ToNumArg};
pub use negotiate::LocaleEnv;
pub use shared::key;
pub use unic_langid::LanguageIdentifier;

#[doc(hidden)]
pub use msg::private as __private;

/// Lists a consumer's compiled translations. Generated code calls it; with
/// the `static` provider built it yields the catalogs, without it nothing, so
/// a build without `static` links no translation text.
#[cfg(feature = "static")]
#[doc(hidden)]
#[macro_export]
macro_rules! __static_translations {
    ($($catalog:expr),* $(,)?) => { &[$($catalog),*] };
}

#[cfg(not(feature = "static"))]
#[doc(hidden)]
#[macro_export]
macro_rules! __static_translations {
    ($($catalog:expr),* $(,)?) => {
        &[]
    };
}
