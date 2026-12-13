// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Modules compiled into both `ah-l10n` and `ah-l10n-macros` (through
//! `#[path]`), so the macros, the build helper and the extractor agree.

pub mod key;
pub mod literal;

#[cfg(feature = "build")]
pub mod args;
#[cfg(feature = "build")]
pub mod describe;
#[cfg(feature = "build")]
pub mod namespace;
