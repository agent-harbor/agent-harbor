// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The message value (specs/Localization.md § Message API, "One message
//! value").
//!
//! [`Msg`] is what widgets take where they show text. It implements neither
//! `From<&str>` nor `Display`, so a plain string where a message is required
//! is a type error, and a message cannot be shown without a
//! [`Localizer`](crate::Localizer). Both forms produce it: `t!`/`tn!` and the
//! typed-ID functions a consumer's `build.rs` generates.

use std::borrow::Cow;

/// An argument bound to a message variable.
#[derive(Debug, Clone, PartialEq)]
pub enum Arg {
    /// Text; a translation may select on it but never use it as a number.
    Text(String),
    /// An integer; selects plural categories and formats per locale.
    Int(i64),
    /// A floating-point number.
    Float(f64),
}

/// Values a message argument can be made from: text and numbers.
pub trait ToArg {
    fn to_arg(&self) -> Arg;
}

/// Values a numeric argument (a plural count) can be made from: numbers only,
/// so passing text where a translation selects a plural is a compile error.
pub trait ToNumArg {
    fn to_num_arg(&self) -> Arg;
}

impl<T: ToArg + ?Sized> ToArg for &T {
    fn to_arg(&self) -> Arg {
        (**self).to_arg()
    }
}

impl<T: ToNumArg + ?Sized> ToNumArg for &T {
    fn to_num_arg(&self) -> Arg {
        (**self).to_num_arg()
    }
}

impl ToArg for str {
    fn to_arg(&self) -> Arg {
        Arg::Text(self.to_string())
    }
}

impl ToArg for String {
    fn to_arg(&self) -> Arg {
        Arg::Text(self.clone())
    }
}

impl ToArg for Cow<'_, str> {
    fn to_arg(&self) -> Arg {
        Arg::Text(self.to_string())
    }
}

macro_rules! int_args {
    ($($ty:ty),*) => {$(
        impl ToNumArg for $ty {
            fn to_num_arg(&self) -> Arg {
                match i64::try_from(*self) {
                    Ok(value) => Arg::Int(value),
                    // Only u64/usize/i128/u128 beyond i64 get here.
                    Err(_) => Arg::Float(*self as f64),
                }
            }
        }
        impl ToArg for $ty {
            fn to_arg(&self) -> Arg {
                self.to_num_arg()
            }
        }
    )*};
}
int_args!(
    i8, i16, i32, i64, i128, isize, u8, u16, u32, u64, u128, usize
);

macro_rules! float_args {
    ($($ty:ty),*) => {$(
        impl ToNumArg for $ty {
            fn to_num_arg(&self) -> Arg {
                Arg::Float(f64::from(*self))
            }
        }
        impl ToArg for $ty {
            fn to_arg(&self) -> Arg {
                self.to_num_arg()
            }
        }
    )*};
}
float_args!(f32, f64);

/// A message from a catalog: either form, with its English entry.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CatalogMsg {
    pub(crate) namespace: &'static str,
    /// Fluent identifier: a typed ID, or `t-` and the key's spelling.
    pub(crate) id: &'static str,
    /// A Fluent attribute of a typed ID (`.title`, `.aria-label`).
    pub(crate) attribute: Option<&'static str>,
    /// English Fluent source containing the message: the entry of a literal,
    /// or the whole English namespace file of a typed ID.
    pub(crate) source: &'static str,
    pub(crate) key: u64,
    pub(crate) args: Vec<(&'static str, Arg)>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Repr {
    Catalog(CatalogMsg),
    Verbatim(String),
}

/// A translatable message, or verbatim text explicitly marked as such.
#[derive(Debug, Clone, PartialEq)]
pub struct Msg(pub(crate) Repr);

impl Msg {
    /// Text shown as given in every locale: user and agent content, paths,
    /// identifiers. Naming it makes the choice visible at the call site.
    pub fn verbatim(text: impl Into<String>) -> Self {
        Msg(Repr::Verbatim(text.into()))
    }

    /// The message's 64-bit key (specs/Localization.md § Message API, Keys);
    /// `None` for verbatim text.
    pub fn key(&self) -> Option<u64> {
        match &self.0 {
            Repr::Catalog(msg) => Some(msg.key),
            Repr::Verbatim(_) => None,
        }
    }

    /// The catalog identifier (`t-…` or the typed ID); `None` for verbatim text.
    pub fn catalog_id(&self) -> Option<&'static str> {
        match &self.0 {
            Repr::Catalog(msg) => Some(msg.id),
            Repr::Verbatim(_) => None,
        }
    }

    /// The namespace whose catalogs hold the message.
    pub fn namespace(&self) -> Option<&'static str> {
        match &self.0 {
            Repr::Catalog(msg) => Some(msg.namespace),
            Repr::Verbatim(_) => None,
        }
    }

    /// The arguments bound to the message, in binding order.
    pub fn args(&self) -> &[(&'static str, Arg)] {
        match &self.0 {
            Repr::Catalog(msg) => &msg.args,
            Repr::Verbatim(_) => &[],
        }
    }
}

/// Constructors the macros and generated code expand to. Not public API.
#[doc(hidden)]
pub mod private {
    use super::*;

    pub fn literal_msg(
        namespace: &'static str,
        id: &'static str,
        source: &'static str,
        key: u64,
        args: Vec<(&'static str, Arg)>,
    ) -> Msg {
        Msg(Repr::Catalog(CatalogMsg {
            namespace,
            id,
            attribute: None,
            source,
            key,
            args,
        }))
    }

    pub fn typed_msg(
        namespace: &'static str,
        id: &'static str,
        attribute: Option<&'static str>,
        source: &'static str,
        key: u64,
        args: Vec<(&'static str, Arg)>,
    ) -> Msg {
        Msg(Repr::Catalog(CatalogMsg {
            namespace,
            id,
            attribute,
            source,
            key,
            args,
        }))
    }

    pub fn num_arg<T: ToNumArg + ?Sized>(value: &T) -> Arg {
        value.to_num_arg()
    }
}
