// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// cspell:ignore nixbase

#![allow(clippy::disallowed_methods)]
// this binary's stdout IS its interface: the test parses store_hash/is_fixture/store_path out of it, which is the whole point of a probe

//! Name `ah_native_root::test_support::NativeRootFixture` and measure a
//! caller-chosen hash string with it.
//!
//! This file is the probe. Compiled against `ah-native-root`'s DEFAULT features
//! it must FAIL TO BUILD, because the module it names is not in that build;
//! compiled with `--features with-test-support` it must build **and run**,
//! printing the measurement. Two builds, one variable.
//!
//! The run is not decoration. A compile-fail assertion on its own is satisfied
//! by a crate that fails to build for any reason at all — a typo, a missing
//! import, an unrelated error elsewhere in the workspace — so the positive
//! control has to establish that this exact source, unchanged, both compiles
//! and does the thing the negative case claims is unavailable.

fn main() {
    let hash = std::env::args()
        .nth(1)
        .expect("usage: ah-native-root-gate-probe <nixbase32-hash>");
    let fixture = ah_native_root::test_support::NativeRootFixture::new();
    let measured = fixture.measure(&hash);
    // The whole point of the residual: a caller-chosen *string* became an
    // `ExternalMeasurement`. Print both halves so the test can check the route
    // really ran rather than that a binary exited zero.
    println!("store_hash={}", measured.store_hash());
    println!("is_fixture={}", measured.is_fixture());
    println!("store_path={}", measured.store_path().display());
}
