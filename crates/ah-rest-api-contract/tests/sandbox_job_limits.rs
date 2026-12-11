// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The size bound of a sandbox job's `stdin` (`POST /api/v1/sandbox-jobs`,
//! `specs/REST-Service/Direct-Sandbox-Launch.md` § Launch: "`stdin`
//! (optional) — UTF-8 text written to the process's stdin, then closed. …
//! Max 1 MiB."). The bound is stated in the spec's unit, not through the
//! crate's own constant, so a change to the constant is caught too.
//!
//! No test doubles: the request is plain data and `validate` is pure.

use ah_rest_api_contract::sandbox_jobs::{
    CreateSandboxJobRequest, MAX_STDIN_BYTES, SandboxSubstrate,
};

/// One mebibyte, the spec's bound.
const ONE_MIB: usize = 1024 * 1024;

fn request_with_stdin(bytes: usize) -> CreateSandboxJobRequest {
    CreateSandboxJobRequest {
        name: "stdin-bound".into(),
        substrate: SandboxSubstrate::LocalSandbox,
        command: vec!["cat".into()],
        stdin: Some("x".repeat(bytes)),
        ..Default::default()
    }
}

#[test]
fn the_published_stdin_bound_is_one_mebibyte() {
    assert_eq!(MAX_STDIN_BYTES, ONE_MIB);
}

#[test]
fn a_stdin_of_exactly_one_mebibyte_is_accepted_and_one_byte_more_is_refused() {
    assert_eq!(request_with_stdin(ONE_MIB).validate(), Ok(()));
    let (field, _) = request_with_stdin(ONE_MIB + 1)
        .validate()
        .expect_err("a stdin over 1 MiB is refused");
    assert_eq!(field, "stdin");
}
