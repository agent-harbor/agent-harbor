// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A test run's fleet reaches only servers on this host
//! (`specs/Self-Hosted-Fleet.md` §"Under a test run").
//!
//! The per-user daemon signs in to the servers its configuration declares and
//! asks every server it holds a session for to enroll this device. On
//! 2026-12-03 test daemons that had lost the suite's isolation of the host's
//! managed configuration signed in to the production hub with the host's API
//! key and asked it to enroll the host's device
//! (`issues/2026-12-03-test-daemons-signed-in-to-the-production-hub-through-the-hosts-managed-config-security.org`).
//!
//! The check is the one every client of a server shares, in the REST client
//! layer ([`ah_rest_client::test_isolation`]): the fleet's declarations and
//! reconcile loop ask it here, the CLI's server resolution
//! (`crate::login`) asks it before reading a credential, and every request a
//! `RestClient` sends asks it before it leaves. Its tests are there.

pub use ah_rest_client::test_isolation::{
    off_host_refusal as refusal_under_test, off_host_refusal_with as refusal_under_test_with,
};
