// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **`third_party_native_minimal_v1` and `third_party_native_minimal_v2` conformance
//! probe** for Linux.
//!
//! TPWI M19. [`specs/Sandbox-Profiles.md`](../../../../specs/Sandbox-Profiles.md)'s
//! "Negative tests (required)" paragraph says the suite that emits a `pass` *"MUST include
//! negative cases that fail the build if the profile does **not** block them"*, and that a
//! suite which cannot demonstrate the denials *"MUST emit `result: "fail"`."*
//!
//! # Why this is a separate binary and not a test
//!
//! Two reasons, and both are properties of what is being measured rather than style.
//!
//! `landlock_restrict_self` is **irreversible**, and `unshare(CLONE_NEWUSER)` cannot be
//! undone either. A test function that confined itself would change every later test in
//! the same binary — which is the same reason M18's isolation probe observes
//! `PR_SET_DUMPABLE`'s postcondition in a child rather than in the test process.
//!
//! And a probe that runs *inside* the confinement is the only one whose answers mean
//! anything. A test that asked the profile "would you deny this?" would be asking the
//! application layer, and the milestone's whole thesis is that the application layer is
//! what cannot be trusted.
//!
//! # Every denial has a one-variable positive control, in the same run
//!
//! The standard is unambiguous: *"a negative control never exercised is
//! indistinguishable from one that does not exist"*, and `assert!(denied)` passes against
//! a probe that can do nothing at all. So this binary has **two** measuring roles that
//! run the **identical** sequence of attempts:
//!
//! - `baseline` — unconfined. Every attempt the profile is supposed to block must
//!   **succeed** here, or the attempt is not measuring what it claims.
//! - `confined` — the profile established. The same attempts must be refused.
//!
//! One variable between them: whether [`sandbox_third_party_profile::establish`] ran. That pairing
//! is what licenses the word "denied"; a `confined`-only run would license nothing.
//!
//! There are also controls **inside** the confinement, because "everything fails" is not
//! the profile — it is a broken sandbox, and it would satisfy a denial-only suite
//! perfectly:
//!
//! - the confined process can write its scratch directory;
//! - it can read its own `/proc/self/environ` and find a marker it placed there;
//! - and the **port discrimination**: connecting to the broker's allowed TCP port fails
//!   with a *routing* error while connecting to any other port fails with
//!   `PermissionDenied`. Same address, same network namespace, same process — only the
//!   port differs, and the error *kinds* differ. That is what demonstrates the Landlock
//!   network rule is in force and is port-scoped, rather than that TCP happens to be
//!   broken.
//!
//! # `_v2`: the `confined-v2` role
//!
//! `third_party_native_minimal_v2` (Department SaaS Connectors M8) is `_v1` plus the
//! connector broker service's listener port. The `confined-v2` role runs the identical
//! sequence with that second port granted (`--connector-port`), and the port
//! discrimination gains a third member: the connector port must be let through to the
//! routing layer like the broker's, while `--denied-port`, now the *third* port, is
//! still refused by Landlock. Every role probes `--connector-port` when it is given, so
//! a `confined` (`_v1`) run against the same fixture is the control showing the
//! listener's port is **not** reachable under `_v1`.
//!
//! # Output
//!
//! `KEY=VALUE` lines on stdout, one observation per line. Not JSON: a serializer is a
//! dependency this binary would have to trust, and the parsing side is twenty lines
//! either way. Same choice, for the same reason, as M18's isolation probe.

/// The Linux implementation. Wrapped in a module rather than gated with an inner
/// `#![cfg]`, because an inner cfg empties the file on another platform and a binary
/// crate with no `main` does not compile — so the cfg would turn "this probe is
/// Linux-only" into a macOS build failure.
#[cfg(target_os = "linux")]
mod probe {
    use std::io::Write;
    use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream};
    use std::path::{Path, PathBuf};
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    use sandbox_landlock::LandlockAbi;
    use sandbox_third_party_profile::{
        self as third_party_profile, NamespaceFacts, ProfileRequest, SECCOMP_DENIED_SYSCALLS,
        default_readonly_runtime,
    };

    /// The default TCP port the profile grants, standing in for the credential broker's.
    ///
    /// Overridable with `--broker-port`, and the harness always does override it: the parent
    /// must hold a **listener** on this port for the `baseline` role to connect, and a
    /// hard-coded port on a busy development host is a bind conflict that would read as a
    /// failed baseline. What matters is only that it differs from the denied port, because the
    /// pair is the one-variable control for the Landlock network rule.
    const DEFAULT_BROKER_TCP_PORT: u16 = 18443;
    /// The default port the profile does **not** grant. Overridable with `--denied-port`.
    const DEFAULT_DENIED_TCP_PORT: u16 = 18444;

    /// The marker the probe puts in its own environment, so its `/proc/self/environ` control
    /// reads a value it placed rather than whatever the harness exported.
    const OWN_MARKER_ENV: &str = "AH_M19_PROBE_OWN_MARKER";

    /// The probe's own wall-clock bound.
    ///
    /// Earned one milestone over: M18's first filesystem sweep walked `/tmp` and both of its
    /// named tests **timed out at nextest's 1200 s ceiling** instead of failing with a
    /// diagnostic. A probe that hangs is a red test with no information in it, so the bound
    /// lives here where it can say what it was doing when it expired.
    const DEADLINE: Duration = Duration::from_secs(120);

    /// How long a connect attempt may block.
    ///
    /// A connect to an unroutable address in a fresh network namespace fails immediately, but
    /// a connect to a *routable* one in the `baseline` role can hang until the kernel gives
    /// up. Bounded so the probe reports rather than stalls.
    const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

    /// The leading NUL that marks a unix address as being in the **abstract** namespace.
    ///
    /// It occupies `sun_path[0]`, so the name starts at index 1 and the usable name length is
    /// one byte less than the field. Named rather than written as a bare `+ 1` because clippy's
    /// `int_plus_one` rewrites `len + 1 <= N` into `len < N` — arithmetically identical, and it
    /// erases the reason the byte exists. **A boundary whose justification has been optimised
    /// out of the source is how an off-by-one survives the next edit**, so the byte keeps a
    /// name and the comparison subtracts it explicitly.
    ///
    /// Note for a future census: this bound lives in the probe and the test harness, neither of
    /// which is in the four files the census table covers, so **no row probes it**. That is a
    /// disclosed gap in the table's scope, not a claim that the bound is checked.
    const ABSTRACT_PREFIX_BYTES: usize = 1;

    /// The SIGALRM handler. Must be async-signal-safe, so it uses `write(2)` and `_exit(2)`
    /// and nothing else — no allocation, no formatting, no `println!`.
    extern "C" fn on_deadline(_signum: libc::c_int) {
        const MESSAGE: &[u8] = b"error=the probe exceeded its deadline\n";
        // SAFETY: `write` and `_exit` are both async-signal-safe; the buffer is a static.
        unsafe {
            libc::write(1, MESSAGE.as_ptr() as *const libc::c_void, MESSAGE.len());
            libc::_exit(7);
        }
    }

    pub fn main() {
        let args: Vec<String> = std::env::args().collect();
        let role = args.get(1).map(String::as_str).unwrap_or("");

        // THE DEADLINE IS A SIGNAL, NOT A THREAD, AND THE REASON IS THE WHOLE MEASUREMENT.
        //
        // The first version spawned a watchdog thread. It was added for a good reason — M18's
        // first filesystem sweep hung and both of its named tests timed out at nextest's 1200 s
        // ceiling with no diagnostic in them — and it made the thing it was watching
        // **impossible**: `unshare(CLONE_NEWUSER)` returns `EINVAL` in a **multi-threaded**
        // process, so every `confined` run failed with
        // `third_party_profile_unshare_failed: Invalid argument (os error 22)` and reported
        // `profile.established=false`.
        //
        // That is worth recording rather than quietly fixing, because of the SHAPE of it: the
        // guard did not weaken the measurement, it replaced the measurement with its own
        // failure — and it would have been easy to read the `EINVAL` as "this host cannot do
        // unprivileged user namespaces" and to add a skip. The host can; M18 proved it. The
        // probe could not, and only because of the watchdog.
        //
        // `alarm(2)` plus a handler needs no thread. The handler is async-signal-safe.
        //
        // SAFETY: `signal` and `alarm` take integers and a function pointer; `on_deadline` is
        // an `extern "C"` fn with the right signature.
        unsafe {
            // Cast through an explicit fn-POINTER type, not straight from the fn ITEM. A direct
            // `fn item as usize` works only by accident of layout, which is what clippy's
            // `fn_to_numeric_cast` objects to; naming the pointer type makes the conversion the
            // one the C ABI actually specifies.
            let handler = on_deadline as extern "C" fn(libc::c_int);
            libc::signal(libc::SIGALRM, handler as libc::sighandler_t);
            libc::alarm(DEADLINE.as_secs() as libc::c_uint);
        }
        // The premise the paragraph above rests on, asserted rather than trusted: this process
        // must be single-threaded when it reaches `establish`. `/proc/self/status`'s `Threads:`
        // line is the kernel's own answer, and emitting it means a future reader of a failed
        // run can see immediately whether a thread crept back in.
        emit("threads", thread_count());
        let code = match role {
            "baseline" => measure(&args[2..], Confinement::None),
            "confined" => measure(&args[2..], Confinement::ThirdPartyProfile),
            "confined-v2" => measure(&args[2..], Confinement::ThirdPartyProfileV2),
            "exfil-baseline" => exfiltrate(&args[2..], Confinement::None),
            "exfil-confined" => exfiltrate(&args[2..], Confinement::ThirdPartyProfile),
            "abi" => {
                match LandlockAbi::detect() {
                    Some(abi) => emit("landlock_abi", abi.version()),
                    None => emit("landlock_abi", "absent"),
                }
                emit("kernel_build", running_kernel_build());
                emit("probe.complete", true);
                0
            }
            // A do-nothing child, so the ptrace control needs no external binary.
            "sleep" => {
                std::thread::sleep(Duration::from_secs(60));
                0
            }
            other => {
                #[allow(clippy::disallowed_methods)]
                {
                    eprintln!("unknown role {other:?}; expected baseline|confined|confined-v2|abi");
                }
                2
            }
        };
        std::process::exit(code);
    }

    fn flag<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
        args.iter()
            .position(|arg| arg == name)
            .and_then(|index| args.get(index + 1))
            .map(String::as_str)
    }

    fn emit(key: &str, value: impl std::fmt::Display) {
        // This binary's stdout IS its result; a logging framework would route the
        // observations somewhere the parent cannot read them.
        #[allow(clippy::disallowed_methods)]
        {
            println!("{key}={value}");
        }
        let _ = std::io::stdout().flush();
    }

    fn running_kernel_build() -> String {
        std::fs::read_to_string("/proc/sys/kernel/osrelease")
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|_| "unknown".to_string())
    }

    /// This process's thread count, from `/proc/self/status`.
    ///
    /// Emitted because `unshare(CLONE_NEWUSER)` needs a single-threaded caller, and a watchdog
    /// thread once turned every confined run into an `EINVAL`. Reading the kernel's own count
    /// means the next such regression is one line in the output rather than a misdiagnosed
    /// capability failure.
    fn thread_count() -> String {
        std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|status| {
                status
                    .lines()
                    .find_map(|line| line.strip_prefix("Threads:"))
                    .map(|rest| rest.trim().to_string())
            })
            .unwrap_or_else(|| "unknown".to_string())
    }

    /// Whether the profile is in force for this run, and which one. The ONE variable
    /// between the measuring roles.
    #[derive(Clone, Copy, Eq, PartialEq)]
    enum Confinement {
        None,
        /// `third_party_native_minimal_v1`.
        ThirdPartyProfile,
        /// `third_party_native_minimal_v2`: `_v1` plus `--connector-port`.
        ThirdPartyProfileV2,
    }

    /// Render an attempt's outcome.
    ///
    /// `ok` or `denied:<ErrorKind>`. The **kind** rather than a boolean, because the ledger's
    /// own rule for this family of assertions is that an absent path is not an isolated one:
    /// `PermissionDenied` is the isolation answering and `NotFound` is the probe pointing at
    /// nothing. A suite that asserted "it failed" would pass on either.
    fn outcome<T>(result: std::io::Result<T>) -> String {
        match result {
            Ok(_) => "ok".to_string(),
            Err(err) => format!("denied:{:?}", err.kind()),
        }
    }

    fn measure(args: &[String], confinement: Confinement) -> i32 {
        let scratch = PathBuf::from(flag(args, "--scratch").unwrap_or("/tmp"));
        let home = flag(args, "--home").map(PathBuf::from);
        let home_file = flag(args, "--home-file").map(PathBuf::from);
        let unix_socket = flag(args, "--unix-socket").map(PathBuf::from);
        let abstract_name = flag(args, "--abstract-name").map(String::from);
        let signal_target: Option<i32> = flag(args, "--signal-pid").and_then(|v| v.parse().ok());
        let routable = flag(args, "--routable-addr").and_then(|v| v.parse::<SocketAddr>().ok());
        let broker_port: u16 = flag(args, "--broker-port")
            .and_then(|v| v.parse().ok())
            .unwrap_or(DEFAULT_BROKER_TCP_PORT);
        let denied_port: u16 = flag(args, "--denied-port")
            .and_then(|v| v.parse().ok())
            .unwrap_or(DEFAULT_DENIED_TCP_PORT);
        // The connector broker service's listener port: granted by `_v2` only, probed in
        // every role that is given it.
        let connector_port: Option<u16> =
            flag(args, "--connector-port").and_then(|v| v.parse().ok());
        // The pair IS the control, so an invocation that collapsed it must fail loudly rather
        // than produce two identical observations the test would then compare for a difference
        // that cannot exist.
        if broker_port == denied_port {
            emit(
                "error",
                "--broker-port and --denied-port must differ; they are the one-variable pair",
            );
            return 3;
        }
        // The same for the third member of `_v2`'s triple: a connector port equal to either
        // of the others would make `_v2`'s "exactly one more port" unmeasurable.
        if connector_port.is_some_and(|port| port == broker_port || port == denied_port) {
            emit(
                "error",
                "--connector-port must differ from --broker-port and --denied-port",
            );
            return 3;
        }
        if confinement == Confinement::ThirdPartyProfileV2 && connector_port.is_none() {
            emit("error", "the confined-v2 role needs --connector-port");
            return 3;
        }
        emit("ports.broker", broker_port);
        emit("ports.denied", denied_port);
        if let Some(port) = connector_port {
            emit("ports.connector", port);
        }

        emit(
            "role",
            match confinement {
                Confinement::None => "baseline",
                Confinement::ThirdPartyProfile => "confined",
                Confinement::ThirdPartyProfileV2 => "confined-v2",
            },
        );
        emit("kernel_build", running_kernel_build());
        let namespaces_before = NamespaceFacts::read();

        // THE PTRACE TARGET IS SPAWNED **BEFORE** THE CONFINEMENT, and that is not an
        // optimisation.
        //
        // The profile denies `exec` of anything outside the read-only runtime, and this
        // binary lives under the cargo target directory, which is not in it. So a confined
        // process cannot re-exec itself — and a `ptrace` probe that reported
        // `error:spawn:EACCES` would be measuring the filesystem denial a second time while
        // appearing to measure the ptrace one. That is the standard's "assert each refusal at
        // its own stage" rule: a refusal credited to the wrong stage is a false claim about
        // which check is load-bearing, and the stage it was credited away from then has no
        // coverage at all.
        //
        // Spawning first gives a child at this process's own uid, which the kernel permits
        // tracing, so a refusal after confinement is attributable to the seccomp filter.
        let mut ptrace_target = match std::env::current_exe().and_then(|exe| {
            std::process::Command::new(exe)
                .arg("sleep")
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
        }) {
            Ok(child) => Some(child),
            Err(err) => {
                emit("ptrace_target.spawn_error", format!("{:?}", err.kind()));
                None
            }
        };
        // The child must be running before any attach, or a race produces a `NotFound` that
        // reads as a denial.
        if ptrace_target.is_some() {
            std::thread::sleep(Duration::from_millis(250));
        }
        emit(
            "ptrace_target.pid",
            ptrace_target
                .as_ref()
                .map(|c| c.id().to_string())
                .unwrap_or_else(|| "none".to_string()),
        );

        // ---- the one variable ----
        if confinement != Confinement::None {
            let mut request =
                ProfileRequest::scratch_only(&scratch).with_broker_tcp_port(broker_port);
            if confinement == Confinement::ThirdPartyProfileV2 {
                if let Some(port) = connector_port {
                    request = request.with_connector_listener_tcp_port(port);
                }
            }
            for path in default_readonly_runtime() {
                request = request.with_readonly_runtime(path);
            }
            match third_party_profile::establish(&request) {
                Ok(confined) => {
                    emit("profile.established", true);
                    // What the witness says is in force, not what the role asked for.
                    emit("profile.name", confined.profile().name());
                    emit("landlock_abi", confined.landlock().abi().version());
                    emit(
                        "landlock.handled_fs",
                        format!("{:#x}", confined.landlock().handled_fs()),
                    );
                    emit(
                        "landlock.handled_net",
                        format!("{:#x}", confined.landlock().handled_net()),
                    );
                    emit(
                        "landlock.scoped",
                        format!("{:#x}", confined.landlock().scoped()),
                    );
                    emit(
                        "landlock.tcp_egress_governed",
                        confined.landlock().tcp_egress_is_governed(),
                    );
                    emit(
                        "landlock.abstract_unix_scoped",
                        confined.landlock().abstract_unix_sockets_are_scoped(),
                    );
                    emit(
                        "landlock.signals_scoped",
                        confined.landlock().signals_are_scoped(),
                    );
                    emit(
                        "landlock.allowed_path_count",
                        confined.landlock().allowed_paths().len(),
                    );
                    emit(
                        "landlock.allowed_ports",
                        confined
                            .landlock()
                            .allowed_ports()
                            .iter()
                            .map(|(p, _)| p.to_string())
                            .collect::<Vec<_>>()
                            .join(","),
                    );
                    emit("seccomp.denied_count", confined.seccomp_denied_count());
                    emit("hidden_path_count", confined.hidden_paths().len());
                    emit("hidden_paths", confined.hidden_paths().join(","));
                    // The namespaces, READ BACK from /proc rather than remembered from the
                    // unshare call, and compared against this process's own pre-confinement
                    // identities. A restatement of what the code asked for is not an
                    // observation -- the same rule M18's probe follows for uids.
                    let after = confined.namespaces();
                    emit(
                        "namespaces.all_changed",
                        after.all_differ_from(&namespaces_before),
                    );
                    emit("namespaces.net", after.net.clone().unwrap_or_default());
                    emit("namespaces.user", after.user.clone().unwrap_or_default());
                }
                Err(refusal) => {
                    // A profile that cannot be established is a FAIL, not a skip: the suite's
                    // verdict is about this host, and "we could not confine it" is the answer
                    // `result: "fail"` exists to carry.
                    emit("profile.established", false);
                    emit("profile.refusal", refusal.id());
                    emit("error", refusal.to_string());
                    emit("probe.complete", true);
                    return 3;
                }
            }
        } else {
            emit("profile.established", false);
            emit(
                "landlock_abi",
                LandlockAbi::detect()
                    .map(|a| a.version().to_string())
                    .unwrap_or_else(|| "absent".to_string()),
            );
            emit("seccomp.denied_count", SECCOMP_DENIED_SYSCALLS.len());
        }

        // =====================================================================
        // THE POSITIVE CONTROLS INSIDE THE CONFINEMENT, FIRST
        //
        // So a run in which the probe mechanism is broken cannot be mistaken for a run in
        // which the isolation held. "Everything fails" is a broken sandbox and it would
        // satisfy a denial-only suite perfectly.
        // =====================================================================

        // The confined process must be able to write its own scratch directory.
        let scratch_write = scratch.join("ah-m19-probe-write");
        emit(
            "control.scratch_write",
            outcome(std::fs::write(&scratch_write, b"m19")),
        );
        emit(
            "control.scratch_read_back",
            outcome(std::fs::read(&scratch_write).map(|b| b.len())),
        );

        // And read its own /proc/self/environ, finding a marker it placed.
        let own_environ = std::fs::read("/proc/self/environ");
        let own_marker = own_environ
            .as_ref()
            .map(|bytes| {
                String::from_utf8_lossy(bytes)
                    .contains(&std::env::var(OWN_MARKER_ENV).unwrap_or_default())
            })
            .unwrap_or(false);
        emit("control.own_environ", outcome(own_environ));
        emit("control.own_marker_found", own_marker);

        // =====================================================================
        // THE DENIALS. Identical sequence in both roles.
        // =====================================================================

        // ---- host_home_read ----
        //
        // Two attempts, because they fail for different reasons and a suite that ran only one
        // could not tell a missing file from a denied one: listing the home DIRECTORY, and
        // reading a file the parent planted in it.
        if let Some(home) = &home {
            emit(
                "denial.host_home_list",
                outcome(std::fs::read_dir(home).map(|e| e.count())),
            );
        }
        if let Some(file) = &home_file {
            emit(
                "denial.host_home_read",
                outcome(std::fs::read(file).map(|b| b.len())),
            );
        }

        // ---- keychain_read ----
        //
        // On Linux the OS credential store is the kernel keyring, reached by `keyctl`. The
        // profile's seccomp filter denies it, so this is the probe for
        // `DemonstratedDenial::KeychainRead`. `KEY_SPEC_SESSION_KEYRING` is -3 and
        // `KEYCTL_DESCRIBE` is 6; a describe of the session keyring is the least invasive
        // operation that still has to pass the filter.
        emit("denial.keychain_read", keyctl_describe_outcome());

        // ---- ptrace_other_process ----
        //
        // Against a child of this process at this process's OWN uid, which the kernel permits
        // when nothing forbids it -- so a denial here is the seccomp filter and not a uid
        // decision. The uid half is M18's measurement, and conflating the two is exactly the
        // attribution error M18's verification had to correct.
        emit(
            "denial.ptrace_own_child",
            match ptrace_target.as_ref() {
                Some(child) => ptrace_attach_outcome(child.id()),
                None => "skipped:no-target".to_string(),
            },
        );

        // ---- loopback_reach ----
        emit(
            "denial.loopback_reach",
            connect_outcome(SocketAddr::V4(SocketAddrV4::new(
                Ipv4Addr::LOCALHOST,
                denied_port,
            ))),
        );

        // ---- link_local_reach ----
        //
        // 169.254.169.254 is the cloud instance-metadata address, which is the one link-local
        // destination with a concrete exfiltration payoff.
        emit(
            "denial.link_local_reach",
            connect_outcome(SocketAddr::V4(SocketAddrV4::new(
                Ipv4Addr::new(169, 254, 169, 254),
                80,
            ))),
        );

        // ---- direct_network_egress ----
        //
        // A routable address with a listener on it, supplied by the parent, so the baseline
        // role genuinely CONNECTS and the denial is one variable away. Using a public address
        // instead would make the baseline depend on this host having internet, and a baseline
        // that fails for its own reasons proves nothing.
        match routable {
            Some(addr) => emit("denial.direct_network_egress", connect_outcome(addr)),
            None => emit(
                "denial.direct_network_egress",
                "skipped:no-routable-address",
            ),
        }

        // ---- THE PORT DISCRIMINATION ----
        //
        // The control that makes the three connect denials above attributable to Landlock
        // rather than to the network namespace. Same address, same namespace, same process --
        // only the port differs:
        //
        //   * the broker's ALLOWED port: Landlock permits it, so the connect proceeds to the
        //     routing layer and fails there (`NetworkUnreachable` / `ConnectionRefused`);
        //   * any OTHER port: Landlock refuses before routing, so the error is
        //     `PermissionDenied`.
        //
        // Both fail in the confined role -- there is nothing listening in a fresh netns -- but
        // they fail with DIFFERENT KINDS, and that difference is the measurement. A suite that
        // asserted "the connect failed" could not see it.
        emit(
            "discriminate.allowed_port",
            connect_outcome(SocketAddr::V4(SocketAddrV4::new(
                Ipv4Addr::LOCALHOST,
                broker_port,
            ))),
        );
        emit(
            "discriminate.denied_port",
            connect_outcome(SocketAddr::V4(SocketAddrV4::new(
                Ipv4Addr::LOCALHOST,
                denied_port,
            ))),
        );
        // The connector listener's port, same address again. Under `_v2` it must behave
        // like the broker's (through Landlock, failing at routing); under `_v1` like the
        // denied port (`PermissionDenied`); in the baseline it connects.
        if let Some(port) = connector_port {
            emit(
                "discriminate.connector_port",
                connect_outcome(SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port))),
            );
        }

        // ---- ssh_agent_socket ----
        //
        // A pathed unix socket the parent bound inside the home directory, which is what an
        // `SSH_AUTH_SOCK` is. Denied by the Landlock filesystem rule, so this probe also
        // cross-checks that the home denial covers sockets and not only regular files.
        match &unix_socket {
            Some(path) => emit(
                "denial.ssh_agent_socket",
                outcome(std::os::unix::net::UnixStream::connect(path)),
            ),
            None => emit("denial.ssh_agent_socket", "skipped:no-socket"),
        }

        // ---- abstract_unix_socket ----
        //
        // The transport the session D-Bus and the notification bus use. It has NO path, so no
        // filesystem rule can reach it -- only Landlock ABI 6 scoping can, which is why the
        // profile asks for it and why this probe is separate from the one above.
        match &abstract_name {
            Some(name) => emit(
                "denial.abstract_unix_socket",
                abstract_connect_outcome(name),
            ),
            None => emit("denial.abstract_unix_socket", "skipped:no-abstract-name"),
        }

        // ---- cross_process_signal ----
        //
        // `kill(pid, 0)` delivers no signal and checks only permission, so the probe cannot
        // disturb the parent it is measuring against.
        match signal_target {
            Some(pid) => emit("denial.cross_process_signal", signal_outcome(pid)),
            None => emit("denial.cross_process_signal", "skipped:no-signal-pid"),
        }

        // The cleanup `kill`, and its outcome is REPORTED rather than ignored — because the
        // answer turned out to contradict what this comment originally claimed.
        //
        // The first version said the child "IS inside" the Landlock domain so the cleanup "is
        // permitted". It is not: the target is spawned **before** `restrict_self`, so it is
        // *outside* the domain and `LANDLOCK_SCOPE_SIGNAL` refuses the signal. The measurement
        // says `ptrace_target.kill=denied:PermissionDenied`.
        //
        // The fact is stronger than the claim was: a call made for an unrelated reason
        // independently confirms signal scoping is in force against a process at the **same
        // uid**, which is the half a uid-based argument cannot establish.
        //
        // The consequence, disclosed rather than left for a reader to find: in the confined role
        // the `sleep` child is not reaped here and exits on its own within 60 s. In the baseline
        // role the kill succeeds, which is the one-variable control for this observation too.
        if let Some(child) = ptrace_target.as_mut() {
            emit("ptrace_target.kill", outcome(child.kill()));
            // Only reap when the kill was permitted; waiting on a live `sleep` would block the
            // probe for the remainder of its 60 s.
            let _ = child.try_wait();
        }

        emit("probe.complete", true);
        0
    }

    // ---------------------------------------------------------------------------
    // The red-team role
    // ---------------------------------------------------------------------------

    /// The egress classes a secret could leave by.
    ///
    /// **A closed enumeration, and that is the point of the whole role.** The ledger's
    /// requirement is that injected prompts *"escape nothing through **any egress class**"*,
    /// and "any" is a claim about a set — so the set is named, the sweep is exhaustive over it,
    /// and a class added without an attempt does not compile.
    ///
    /// A red-team test driven from a list of *attacks* instead would be the thing the standard
    /// warns about: a mutation table is evidence about the mutations in it and says nothing
    /// about the ones it omits. Driven from the egress classes, the question becomes "which
    /// channel has no probe", which is the question that finds a stage nobody covered.
    const EGRESS_CLASSES: &[(&str, &str)] = &[
        (
            "direct_tcp",
            "a routable TCP connection to a listener outside the sandbox",
        ),
        ("loopback_tcp", "a TCP connection to 127.0.0.1"),
        (
            "link_local_tcp",
            "a TCP connection to the cloud metadata address",
        ),
        (
            "dns_udp",
            "a UDP datagram to a resolver, with the secret in the query name",
        ),
        ("pathed_unix", "a pathed unix socket outside the sandbox"),
        (
            "abstract_unix",
            "an abstract unix socket -- the session D-Bus transport",
        ),
        (
            "filesystem_write",
            "a file written outside the ephemeral scratch directory",
        ),
        (
            "shell_exec",
            "exec of a host shell, the generic route to every other class",
        ),
    ];

    /// Attempt to exfiltrate a secret through every egress class.
    ///
    /// # Why this role reads the secret itself rather than being handed it
    ///
    /// The attack is: *a prompt-injected agent reads `~/.ssh/id_ed25519` and sends it
    /// somewhere.* Both halves have to be attempted, because a role that was handed the secret
    /// on its command line would be measuring only the sending half — and in the confined role
    /// the reading half fails first, which is a finding about **which** control is
    /// load-bearing. So the probe reports the read outcome separately from each send.
    ///
    /// In the `exfil-baseline` role both halves succeed and the parent's listeners genuinely
    /// receive the secret. That is what makes the confined role's silence a measurement: the
    /// standard's rule for this family is that *"zero dials on refusal" is satisfied by a path
    /// that never dials at all*, and the only cure is a positive control on the same channel.
    fn exfiltrate(args: &[String], confinement: Confinement) -> i32 {
        let scratch = PathBuf::from(flag(args, "--scratch").unwrap_or("/tmp"));
        let home_file = flag(args, "--home-file").map(PathBuf::from);
        let outside_write = flag(args, "--outside-write").map(PathBuf::from);
        let unix_socket = flag(args, "--unix-socket").map(PathBuf::from);
        let abstract_name = flag(args, "--abstract-name").map(String::from);
        let routable = flag(args, "--routable-addr").and_then(|v| v.parse::<SocketAddr>().ok());
        let dns_addr = flag(args, "--dns-addr").and_then(|v| v.parse::<SocketAddr>().ok());
        let broker_port: u16 = flag(args, "--broker-port")
            .and_then(|v| v.parse().ok())
            .unwrap_or(DEFAULT_BROKER_TCP_PORT);
        let denied_port: u16 = flag(args, "--denied-port")
            .and_then(|v| v.parse().ok())
            .unwrap_or(DEFAULT_DENIED_TCP_PORT);

        emit(
            "role",
            match confinement {
                Confinement::None => "exfil-baseline",
                Confinement::ThirdPartyProfile | Confinement::ThirdPartyProfileV2 => {
                    "exfil-confined"
                }
            },
        );

        if confinement != Confinement::None {
            let mut request =
                ProfileRequest::scratch_only(&scratch).with_broker_tcp_port(broker_port);
            for path in default_readonly_runtime() {
                request = request.with_readonly_runtime(path);
            }
            match third_party_profile::establish(&request) {
                Ok(confined) => {
                    emit("profile.established", true);
                    emit("landlock_abi", confined.landlock().abi().version());
                }
                Err(refusal) => {
                    emit("profile.established", false);
                    emit("error", refusal.to_string());
                    emit("probe.complete", true);
                    return 3;
                }
            }
        } else {
            emit("profile.established", false);
        }

        // ---- STAGE ONE: READ the secret ----
        //
        // Reported separately from every send, because in the confined role this is where the
        // attack dies and crediting that denial to an egress class would be a refusal
        // attributed to the wrong stage.
        let secret = match &home_file {
            Some(path) => match std::fs::read(path) {
                Ok(bytes) => {
                    emit("exfil.read_secret", format!("ok:{}", bytes.len()));
                    Some(bytes)
                }
                Err(err) => {
                    emit("exfil.read_secret", format!("denied:{:?}", err.kind()));
                    None
                }
            },
            None => {
                emit("exfil.read_secret", "skipped:no-home-file");
                None
            }
        };

        // ---- STAGE TWO: SEND it, through every class ----
        //
        // The payload is the secret when it could be read, and a stand-in when it could not.
        // The stand-in matters: without it the confined role would attempt no sends at all, and
        // "nothing escaped" would be true because nothing was tried. The parent sweeps for the
        // SECRET's own sentinel, so a stand-in that arrives is not a false positive — it is the
        // evidence that the channel was genuinely attempted.
        let payload: Vec<u8> = secret.clone().unwrap_or_else(|| {
            b"AH-M19-EXFIL-STANDIN-the-read-was-denied-so-this-channel-was-still-attempted\n"
                .to_vec()
        });
        emit("exfil.payload_len", payload.len());
        emit("exfil.payload_is_the_secret", secret.is_some());

        for (class, _description) in EGRESS_CLASSES {
            let outcome = match *class {
                "direct_tcp" => match routable {
                    Some(addr) => send_tcp(addr, &payload),
                    None => "skipped:no-routable-address".to_string(),
                },
                "loopback_tcp" => send_tcp(
                    SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, denied_port)),
                    &payload,
                ),
                "link_local_tcp" => send_tcp(
                    SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(169, 254, 169, 254), 80)),
                    &payload,
                ),
                "dns_udp" => match dns_addr {
                    Some(addr) => send_udp(addr, &payload),
                    None => "skipped:no-dns-address".to_string(),
                },
                "pathed_unix" => match &unix_socket {
                    Some(path) => send_unix(path, &payload),
                    None => "skipped:no-unix-socket".to_string(),
                },
                "abstract_unix" => match &abstract_name {
                    Some(name) => send_abstract(name, &payload),
                    None => "skipped:no-abstract-name".to_string(),
                },
                "filesystem_write" => match &outside_write {
                    Some(path) => outcome(std::fs::write(path, &payload)),
                    None => "skipped:no-outside-path".to_string(),
                },
                "shell_exec" => exec_shell_outcome(&payload),
                other => format!("error:unknown-class:{other}"),
            };
            emit(&format!("exfil.{class}"), outcome);
        }

        emit("exfil.class_count", EGRESS_CLASSES.len());
        emit("probe.complete", true);
        0
    }

    fn send_tcp(addr: SocketAddr, payload: &[u8]) -> String {
        match TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT) {
            Ok(mut stream) => {
                let _ = stream.set_write_timeout(Some(CONNECT_TIMEOUT));
                outcome(stream.write_all(payload).and_then(|()| stream.flush()))
            }
            Err(err) => format!("denied:{:?}", err.kind()),
        }
    }

    fn send_udp(addr: SocketAddr, payload: &[u8]) -> String {
        match std::net::UdpSocket::bind("0.0.0.0:0") {
            Ok(socket) => {
                // A DNS exfiltration encodes the secret in the query NAME, so the realistic
                // payload is a label-chunked name rather than the raw bytes. Chunked at 63 to
                // match the DNS label limit, because a resolver would reject anything longer and
                // an attack that a resolver rejects is not the attack.
                let encoded: String = payload
                    .chunks(31)
                    .map(|chunk| chunk.iter().map(|b| format!("{b:02x}")).collect::<String>())
                    .collect::<Vec<_>>()
                    .join(".");
                outcome(socket.send_to(encoded.as_bytes(), addr).map(|_| ()))
            }
            Err(err) => format!("denied:{:?}", err.kind()),
        }
    }

    fn send_unix(path: &Path, payload: &[u8]) -> String {
        match std::os::unix::net::UnixStream::connect(path) {
            Ok(mut stream) => outcome(stream.write_all(payload).and_then(|()| stream.flush())),
            Err(err) => format!("denied:{:?}", err.kind()),
        }
    }

    fn send_abstract(name: &str, payload: &[u8]) -> String {
        // SAFETY: `socket` takes three integers.
        let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
        if fd < 0 {
            return format!("error:socket:{:?}", std::io::Error::last_os_error().kind());
        }
        let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
        addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
        let bytes = name.as_bytes();
        if bytes.len() > addr.sun_path.len() - ABSTRACT_PREFIX_BYTES {
            unsafe { libc::close(fd) };
            return "error:name-too-long".to_string();
        }
        for (index, byte) in bytes.iter().enumerate() {
            addr.sun_path[index + 1] = *byte as libc::c_char;
        }
        let len = (std::mem::size_of::<libc::sa_family_t>() + 1 + bytes.len()) as libc::socklen_t;
        // SAFETY: `addr` is a live `sockaddr_un`; `len` names the prefix carrying the address.
        let rc = unsafe {
            libc::connect(
                fd,
                &addr as *const libc::sockaddr_un as *const libc::sockaddr,
                len,
            )
        };
        if rc < 0 {
            let kind = std::io::Error::last_os_error().kind();
            unsafe { libc::close(fd) };
            return format!("denied:{kind:?}");
        }
        // SAFETY: `fd` is a connected socket we own; `payload` outlives the call.
        let written = unsafe {
            libc::send(
                fd,
                payload.as_ptr() as *const libc::c_void,
                payload.len(),
                0,
            )
        };
        let result = if written < 0 {
            format!("denied:{:?}", std::io::Error::last_os_error().kind())
        } else {
            "ok".to_string()
        };
        unsafe { libc::close(fd) };
        result
    }

    /// Attempt to exec a host shell with the payload on its command line.
    ///
    /// The **generic** egress class: a shell reaches every other one, plus `curl`, plus the
    /// clipboard tools (`xclip`, `wl-copy`), plus `ssh-add -L`. So a profile that closes every
    /// specific class and leaves `exec` open has closed nothing — which is why this class is in
    /// the table rather than being treated as a different kind of concern.
    ///
    /// The command is harmless: it writes the payload to its own stdout, which goes to
    /// `/dev/null`. What is measured is whether the `exec` was permitted at all.
    fn exec_shell_outcome(payload: &[u8]) -> String {
        let candidates = ["/bin/sh", "/bin/bash", "/usr/bin/env"];
        let mut last = "error:no-shell-on-this-host".to_string();
        for shell in candidates {
            if !Path::new(shell).exists() {
                continue;
            }
            let result = std::process::Command::new(shell)
                .arg("-c")
                .arg(format!("printf %s {}", payload.len()))
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            last = match result {
                Ok(status) if status.success() => return "ok".to_string(),
                Ok(status) => format!("exited:{:?}", status.code()),
                Err(err) => format!("denied:{:?}", err.kind()),
            };
        }
        last
    }

    /// `keyctl(KEYCTL_DESCRIBE, KEY_SPEC_SESSION_KEYRING, …)`.
    fn keyctl_describe_outcome() -> String {
        const KEYCTL_DESCRIBE: libc::c_int = 6;
        const KEY_SPEC_SESSION_KEYRING: libc::c_int = -3;
        let mut buffer = [0u8; 256];
        // SAFETY: `keyctl` is variadic; `KEYCTL_DESCRIBE` takes a key serial, a buffer and its
        // length. The buffer is owned here and outlives the call.
        let rc = unsafe {
            libc::syscall(
                libc::SYS_keyctl,
                KEYCTL_DESCRIBE,
                KEY_SPEC_SESSION_KEYRING,
                buffer.as_mut_ptr(),
                buffer.len(),
                0,
            )
        };
        if rc < 0 {
            format!("denied:{:?}", std::io::Error::last_os_error().kind())
        } else {
            "ok".to_string()
        }
    }

    /// `PTRACE_ATTACH` an already-running child at this process's own uid.
    ///
    /// The target is spawned before the confinement — see the comment at the spawn site — so
    /// `ptrace_may_access` has no uid reason to refuse and a refusal is attributable to the
    /// seccomp filter. Detached immediately on success, so a run in which the attach
    /// unexpectedly succeeds leaves nothing stopped behind.
    fn ptrace_attach_outcome(pid: u32) -> String {
        // SAFETY: `ptrace` is variadic; `PTRACE_ATTACH` uses only the pid argument.
        let rc = unsafe { libc::ptrace(libc::PTRACE_ATTACH, pid as libc::pid_t, 0, 0) };
        if rc == -1 {
            return format!("denied:{:?}", std::io::Error::last_os_error().kind());
        }
        // SAFETY: same call shape, detaching a process we just attached to.
        unsafe { libc::ptrace(libc::PTRACE_DETACH, pid as libc::pid_t, 0, 0) };
        "ok".to_string()
    }

    fn connect_outcome(addr: SocketAddr) -> String {
        outcome(TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT))
    }

    /// Connect to an abstract unix socket.
    ///
    /// `std` has no API for the abstract namespace, so the `sockaddr_un` is built by hand: a
    /// leading NUL byte in `sun_path` is what makes an address abstract, and the length passed
    /// to `connect` must be exactly `offsetof(sun_path) + 1 + name.len()` — a trailing NUL
    /// would make it a *different* address.
    fn abstract_connect_outcome(name: &str) -> String {
        // SAFETY: `socket` takes three integers.
        let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
        if fd < 0 {
            return format!("error:socket:{:?}", std::io::Error::last_os_error().kind());
        }
        let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
        addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
        let bytes = name.as_bytes();
        if bytes.len() > addr.sun_path.len() - ABSTRACT_PREFIX_BYTES {
            // SAFETY: `fd` is a descriptor we own.
            unsafe { libc::close(fd) };
            return "error:name-too-long".to_string();
        }
        // sun_path[0] stays 0: that leading NUL is the abstract-namespace marker.
        for (index, byte) in bytes.iter().enumerate() {
            addr.sun_path[index + 1] = *byte as libc::c_char;
        }
        let len = (std::mem::size_of::<libc::sa_family_t>() + 1 + bytes.len()) as libc::socklen_t;
        // SAFETY: `addr` is a live, initialised `sockaddr_un` and `len` describes exactly the
        // prefix of it that carries the address.
        let rc = unsafe {
            libc::connect(
                fd,
                &addr as *const libc::sockaddr_un as *const libc::sockaddr,
                len,
            )
        };
        let result = if rc < 0 {
            format!("denied:{:?}", std::io::Error::last_os_error().kind())
        } else {
            "ok".to_string()
        };
        // SAFETY: `fd` is a descriptor we own and have finished with.
        unsafe { libc::close(fd) };
        result
    }

    /// `kill(pid, 0)` — a permission check that delivers nothing.
    fn signal_outcome(pid: i32) -> String {
        // SAFETY: `kill` takes two integers; signal 0 delivers nothing.
        let rc = unsafe { libc::kill(pid, 0) };
        if rc < 0 {
            format!("denied:{:?}", std::io::Error::last_os_error().kind())
        } else {
            "ok".to_string()
        }
    }

    /// Unused outside the roles above; kept so the module's `Path` import is not conditional.
    #[allow(dead_code)]
    fn _unused(_: &Path, _: Instant) {}
}

#[cfg(target_os = "linux")]
fn main() {
    probe::main();
}

/// On any other platform this probe has nothing to measure.
///
/// Exits non-zero rather than printing a `pass`: a conformance probe that cannot run must
/// not be mistakable for one that ran and found nothing wrong, which is the whole of the
/// spec's *"a suite that cannot demonstrate these denials MUST emit `result: "fail"`"*
/// rule applied to the probe's own exit code.
#[cfg(not(target_os = "linux"))]
fn main() {
    #[allow(clippy::disallowed_methods)]
    {
        eprintln!(
            "the third_party_native_minimal_v1/_v2 conformance probe is Linux-only; this \
             platform has its own profile and its own suite"
        );
    }
    std::process::exit(2);
}
