// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Exercise Security.framework offline: curl can pass using a file CA bundle even
//! when the Mach lookups required by SecTrust (and .NET) are denied.
#![cfg(target_os = "macos")]
// The failure path names the full log on stderr, as the test guidelines ask.
#![allow(clippy::disallowed_methods)]

use std::fs;
use std::process::Command;

use ah_sandbox_macos::SbplBuilder;

const TRUST_SERVICES: [&str; 4] = [
    "com.apple.trustd",
    "com.apple.trustd.agent",
    "com.apple.SecurityServer",
    "com.apple.ocspd",
];

#[test]
fn network_enabled_sandbox_evaluates_certificate_trust_offline() {
    use ah_process_output::ReliableOutput;
    // Persist full command output and generated profiles, including on success.
    let evidence = tempfile::Builder::new()
        .prefix("ah-certificate-trust-")
        .tempdir()
        .unwrap()
        .keep();
    let log_path = evidence.join("test.log");
    fs::write(&log_path, "Offline Security.framework sandbox regression\n").unwrap();
    let result = std::panic::catch_unwind(|| {
        // Export an existing public root without changing any keychain. Supplying
        // it as both certificate and explicit anchor avoids network and expiry of
        // a test server's leaf certificate. -N avoids the user's keychain list.
        let root = Command::new("/usr/bin/security")
            .args([
                "find-certificate",
                "-p",
                "/System/Library/Keychains/SystemRootCertificates.keychain",
            ])
            .reliable_output()
            .unwrap();
        append_output(&log_path, "export system root", &root);
        assert!(
            root.status.success(),
            "could not export a public system root"
        );
        let certificate = evidence.join("root.pem");
        fs::write(&certificate, &root.stdout).unwrap();

        let builder = || {
            SbplBuilder::new()
                .allow_read_subpath("/")
                .allow_exec_subpath("/usr/bin")
                .allow_file_map_executable()
                .deny_mach_lookup()
        };
        let enabled = builder().allow_network().build();
        let disabled = builder().build();
        let deny = enabled.find("(deny mach-lookup)").unwrap();
        for service in TRUST_SERVICES {
            let rule = format!("(allow mach-lookup (global-name \"{service}\"))");
            assert!(enabled.find(&rule).unwrap() > deny);
            assert!(
                !disabled.contains(service),
                "offline profile exposes {service}"
            );
        }
        assert!(!enabled.contains("(allow mach-lookup)"));
        assert!(disabled.contains("(deny network*)"));

        // Reproduce the old network-enabled policy by removing only the TLS
        // services. This keeps DNS, filesystem and network rules identical.
        let old = enabled
            .lines()
            .filter(|line| !TRUST_SERVICES.iter().any(|name| line.contains(name)))
            .collect::<Vec<_>>()
            .join("\n");
        for (name, profile, should_succeed) in [("old", old, false), ("fixed", enabled, true)] {
            let profile_path = evidence.join(format!("{name}.sb"));
            fs::write(&profile_path, profile).unwrap();
            let output = Command::new("/usr/bin/sandbox-exec")
                .arg("-f")
                .arg(&profile_path)
                .args(["/usr/bin/security", "verify-cert", "-c"])
                .arg(&certificate)
                .arg("-r")
                .arg(&certificate)
                .args(["-L", "-N", "-p", "basic"])
                .reliable_output()
                .unwrap();
            append_output(&log_path, name, &output);
            assert_eq!(
                output.status.success(),
                should_succeed,
                "{name} policy trust result"
            );
        }
    });
    if let Err(failure) = result {
        eprintln!(
            "Full test output: {} ({} bytes)",
            log_path.display(),
            fs::metadata(&log_path).unwrap().len()
        );
        std::panic::resume_unwind(failure);
    }
}

fn append_output(path: &std::path::Path, label: &str, output: &std::process::Output) {
    use std::io::Write;
    let mut log = fs::OpenOptions::new().append(true).open(path).unwrap();
    writeln!(log, "{label}: {}", output.status).unwrap();
    log.write_all(&output.stdout).unwrap();
    log.write_all(&output.stderr).unwrap();
}
