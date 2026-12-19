// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SEC-858: the host allow-list every listener applies
//! (specs/REST-Service/API.md §"Security and Tenancy", **Host**). Its own
//! file so `tests/host_guard.rs`, which drives a real server, also builds
//! against a tree without the allow-list and shows it red there.

use ah_rest_server::ServerConfig;

/// The allow-list itself, as every listener applies it: IP literals,
/// `localhost` and configured names (case-insensitive, any port) are
/// answered; another name, one that merely contains an answered name, and a
/// value that is not a bare authority are not.
#[test]
fn the_allow_list_answers_ip_literals_localhost_and_configured_names() {
    let config = ServerConfig {
        public_base_url: Some("https://hub.example.lan".to_string()),
        ..Default::default()
    };
    let list = ah_rest_server::host_guard::host_allow_list(&config);
    for ok in [
        "127.0.0.1",
        "127.0.0.1:3001",
        "[::1]:3001",
        "192.168.64.1:4111",
        "localhost:3001",
        "LOCALHOST",
        "hub.example.lan",
        "Hub.Example.Lan:443",
    ] {
        assert!(list.allows(ok, false), "{ok}");
    }
    for refused in [
        "attacker.example",
        "attacker.example:3001",
        "localhost.attacker.example",
        "hub.example.lan.attacker.example",
        "x@127.0.0.1",
        "127.0.0.1/x",
        "a b",
        "",
    ] {
        assert!(!list.allows(refused, false), "{refused}");
    }
}

/// Exactly `localhost` is answered, and a name under it only when listed
/// (not every browser or resolver keeps those off DNS); the names the hub's
/// certificate covers (`AH_TLS_SANS`) are answered; this machine's own host
/// name only on a request over the server's own TLS (a search domain or an
/// outside resolver could give it to a page over plain HTTP).
#[test]
fn localhost_certificate_names_and_this_machines_name_over_tls_are_answered() {
    // nextest runs each test in its own process.
    std::env::set_var("AH_TLS_SANS", "hub.home.arpa,192.168.1.20");
    std::env::set_var("AH_DAEMON_ALLOWED_HOSTS", "listed.localhost");
    let list = ah_rest_server::host_guard::host_allow_list(&ServerConfig::default());
    for ok in [
        "localhost:3001",
        "listed.localhost",
        "hub.home.arpa",
        "HUB.home.arpa:443",
    ] {
        assert!(list.allows(ok, false), "{ok}");
    }
    for refused in [
        "daemon.localhost",
        "a.b.localhost:3001",
        "localhost.attacker.example",
        "home.arpa",
        "x.hub.home.arpa",
    ] {
        assert!(!list.allows(refused, false), "{refused}");
    }
    let own = gethostname::gethostname().into_string().expect("host name");
    assert!(
        !list.allows(&own, false),
        "this machine's name {own} over plain HTTP"
    );
    assert!(
        list.allows(&own, true),
        "this machine's name {own} over the server's own TLS"
    );
}

/// The check applies to single-user servers; a multi-tenant deployment's
/// front door owns its host policy.
#[test]
fn the_check_applies_to_single_user_servers() {
    use ah_rest_server::host_guard::applies;
    assert!(applies(&ServerConfig::default()));
    let multi_tenant = ServerConfig {
        deployment_mode: ah_rest_server::DeploymentMode::MultiTenant,
        ..Default::default()
    };
    assert!(!applies(&multi_tenant));
}
