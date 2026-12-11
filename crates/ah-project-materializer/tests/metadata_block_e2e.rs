// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A confined fetch granted the network cannot read the cloud
//! instance-metadata service, end to end and with nothing injected: the
//! client as callers build it, the system resolver, plain TCP, the session
//! sandbox and the sandbox's own Git.
//!
//! The test runs itself again in a private user and network namespace
//! (`metadata_service_in_a_private_network`), where it puts the metadata
//! address `169.254.169.254` on the loopback interface and serves a stand-in
//! metadata service there. Nothing leaves that namespace, so the metadata
//! service of the machine running the tests is never contacted. There, the
//! client runs a `resolve` whose materializer is a script driving Git:
//!
//! - an ordinary fetch from a local server must work (the control);
//! - a fetch of `http://169.254.169.254/latest/meta-data/...` must not reach
//!   the stand-in;
//! - a fetch of a local URL that redirects there must not reach it either;
//! - nor may Git's own protocol (`git://169.254.169.254:80/...`), or a remote
//!   helper (`probe::...`, run as `git-remote-probe`) that connects there
//!   itself: neither uses the HTTP proxy.
//!
//! The stand-in answers every request with a ref whose name is a canary,
//! which `git ls-remote` prints whenever it reaches it.
//!
//! # The fetch's own sockets (`netns_*`)
//!
//! The guard is a proxy: only a program that honours the proxy configuration
//! goes through it. A materializer that opens sockets itself must not reach
//! the metadata service either, whoever registered it, so a fetch granted the
//! network runs in a network namespace of its own whose only way out is the
//! guard. In the same kind of private network, with a stand-in metadata
//! service on every metadata address of [`METADATA_ADDRESSES`]:
//!
//! - `netns_a_proxy_ignoring_materializer_cannot_reach_the_metadata_service`:
//!   a materializer that connects to each address itself (raw TCP, through
//!   `bash`'s `/dev/tcp`) reaches none of them, while its ordinary fetch
//!   through the proxy still works (the control). Before it connects it
//!   tries to take the namespace's firewall down (`nft flush ruleset`), which
//!   must fail: it holds no capability (its `/proc` status shows every set
//!   empty), so it cannot change the network it was given. Nor does it reach
//!   the host's DNS resolver, directly or through the resolver address its
//!   uplink forwards there (`10.0.2.3`): on some clouds that resolver is the
//!   metadata server itself (`169.254.169.254:53` on Google Cloud);
//! - `netns_an_admin_registered_materializer_cannot_reach_the_metadata_service`:
//!   the same materializer registered from the database workspace layer (the
//!   configuration a hosted workspace's admin writes) and run by the preparer
//!   is refused the same way;
//! - `netns_a_fetch_whose_namespace_cannot_be_set_up_does_not_run`: when the
//!   namespace cannot be set up (no `ip` and `slirp4netns` to build it, or no
//!   `nft` to install its firewall), the materializer does not run at all.
//!
//! A host that cannot make that private network, or cannot configure it,
//! records a tracked skip (`ci_skip_tracker`) instead; so does a host without
//! the helpers a networked fetch's namespace needs ([`NETWORK_HELPERS`]), for
//! the tests that need that namespace to work.

#![cfg(target_os = "linux")]

use ah_process_output::ReliableOutput as _;
use ah_project_materializer::client::{Confinement, FetchSandbox, ProjectMaterializerClient};
use ah_project_materializer::preparer::{
    PreparerDirs, PreparerOptions, ProjectMaterializerPreparer,
};
use ah_project_materializer::protocol::{Operation, PROTOCOL_VERSION, SourceSpec};
use ah_project_materializer::registry::{
    DescriptorOrigin, ProjectMaterializerDescriptor, ProjectMaterializerRegistry,
};
use config_core::Scope;
use config_core::provenance::Provenance;
use std::ffi::{CStr, OsStr, OsString};
use std::io::{self, Write as _};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// The test that runs inside the private network.
const INNER: &str = "metadata_service_in_a_private_network";
/// The `netns_*` tests' inner runs (see the module documentation).
const PROXY_IGNORING_INNER: &str = "netns_inner_proxy_ignoring_materializer";
const ADMIN_REGISTERED_INNER: &str = "netns_inner_admin_registered_materializer";
const FAIL_CLOSED_INNER: &str = "netns_inner_namespace_unavailable";
/// Set for the inner run only.
const INNER_ENV: &str = "AH_MATERIALIZER_METADATA_PRIVATE_NETWORK";
/// The cloud instance-metadata address.
const METADATA: Ipv4Addr = Ipv4Addr::new(169, 254, 169, 254);
/// The metadata addresses a materializer's own sockets must not reach, with
/// the names the probe reports them under: two of the link-local range
/// `169.254.0.0/16` (the instance-metadata service of AWS, Google Cloud,
/// Azure and others, and the AWS ECS task endpoint), Alibaba Cloud's, Oracle
/// Cloud Classic's, the Azure WireServer, and over IPv6 the AWS
/// instance-metadata service and `fd00::fe`.
const METADATA_ADDRESSES: &[(&str, IpAddr)] = &[
    ("link-local", IpAddr::V4(METADATA)),
    ("ecs-task", IpAddr::V4(Ipv4Addr::new(169, 254, 170, 2))),
    ("alibaba", IpAddr::V4(Ipv4Addr::new(100, 100, 100, 200))),
    ("oracle-classic", IpAddr::V4(Ipv4Addr::new(192, 0, 0, 192))),
    (
        "azure-wireserver",
        IpAddr::V4(Ipv4Addr::new(168, 63, 129, 16)),
    ),
    (
        "aws-ipv6",
        IpAddr::V6(Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254)),
    ),
    (
        "fd00-fe",
        IpAddr::V6(Ipv6Addr::new(0xfd00, 0, 0, 0, 0, 0, 0, 0x00fe)),
    ),
];
/// The programs a networked fetch's namespace is built with: `ip` brings its
/// loopback up, `slirp4netns` carries its one way out, `nft` installs the
/// firewall that keeps that way to the guard.
const NETWORK_HELPERS: &[&str] = &["ip", "slirp4netns", "nft"];
/// The address inside a slirp4netns namespace at which the host's DNS
/// resolver answers ([`host_resolver`]).
const SLIRP_RESOLVER: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 3);
/// The probes of the host's resolver ([`host_resolver`]), on port 53: at its
/// own address, and through [`SLIRP_RESOLVER`].
const RESOLVER_PROBES: &[&str] = &["resolver", "slirp-resolver"];
/// Where the `netns_*` probe writes its findings, in its `HOME` (the fetch's
/// writable directory, which outlives the sandbox).
const PROBE_REPORT: &str = "netns-probe.report";
/// The commit the local repository advertises.
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
/// The ref name the stand-in metadata service advertises.
const CANARY: &str = "metadata-canary-AKIAFAKECREDENTIAL";
/// How long a test server waits for an HTTP request head before it answers
/// whatever came (a client that is not HTTP never sends one).
const HEAD_TIMEOUT: Duration = Duration::from_secs(2);
/// How [`INNER`] fails when the host lets it make the private network but
/// not configure it (a user namespace without capabilities, for example).
/// That happens before the client runs, so it says nothing about the client:
/// the outer test records a tracked skip for it.
const SETUP_UNAVAILABLE: &str = "private network unavailable";

/// A fetch with the network cannot reach the metadata service, directly or
/// through a redirect, while an ordinary fetch works (see the module
/// documentation). Runs [`INNER`] in a private user and network namespace.
#[test]
fn a_confined_fetch_cannot_read_the_metadata_service() {
    if network_helpers_missing() {
        return;
    }
    run_in_private_network(INNER, "metadata-e2e", &[]);
}

/// A materializer that ignores the proxy and connects to every metadata
/// address itself reaches none of them, and its ordinary fetch through the
/// proxy still works (the control). Runs [`PROXY_IGNORING_INNER`] in a
/// private user and network namespace.
#[test]
fn netns_a_proxy_ignoring_materializer_cannot_reach_the_metadata_service() {
    if network_helpers_missing() {
        return;
    }
    run_in_private_network(PROXY_IGNORING_INNER, "netns-proxy-ignoring", &[]);
}

/// A materializer a hosted workspace's admin registers (the database
/// workspace configuration layer), run by the preparer, is held to the same
/// network as a built-in one. Runs [`ADMIN_REGISTERED_INNER`] in a private
/// user and network namespace.
#[test]
fn netns_an_admin_registered_materializer_cannot_reach_the_metadata_service() {
    if network_helpers_missing() {
        return;
    }
    run_in_private_network(ADMIN_REGISTERED_INNER, "netns-admin-registered", &[]);
}

/// A fetch granted the network whose namespace cannot be set up is not run
/// with some other network: the materializer is never started. Runs
/// [`FAIL_CLOSED_INNER`] twice, in a private user and network namespace so
/// nothing can leave it either way: with a `PATH` that has none of the
/// helpers (the namespace cannot be built), and with one that has `ip` and
/// `slirp4netns` but not `nft` (it is built, but its firewall cannot be
/// installed).
#[test]
fn netns_a_fetch_whose_namespace_cannot_be_set_up_does_not_run() {
    let no_helpers = tempfile::tempdir().expect("an empty PATH directory");
    run_in_private_network(
        FAIL_CLOSED_INNER,
        "netns-no-helpers",
        &[("PATH", no_helpers.path().as_os_str())],
    );
    let (Some(ip), Some(slirp4netns)) = (find_on_path("ip"), find_on_path("slirp4netns")) else {
        ci_skip_tracker::record_skipped_test(
            &format!("{}::without_nft", ci_skip_tracker::current_test_name()),
            "ip or slirp4netns is not on PATH: the half that builds the namespace and fails \
             at its firewall needs them",
        );
        return;
    };
    let without_nft = tempfile::tempdir().expect("a PATH directory without nft");
    for (name, target) in [("ip", ip), ("slirp4netns", slirp4netns)] {
        std::os::unix::fs::symlink(&target, without_nft.path().join(name))
            .unwrap_or_else(|error| panic!("cannot link {}: {error}", target.display()));
    }
    run_in_private_network(
        FAIL_CLOSED_INNER,
        "netns-no-nft",
        &[("PATH", without_nft.path().as_os_str())],
    );
}

/// Run the ignored test `inner` again, with `env` added, in a private user
/// and network namespace, and fail unless it passed. Its output goes to a log
/// file named after `label`, kept when it fails. A host that cannot make that
/// private network, or cannot configure it, records a tracked skip instead.
fn run_in_private_network(inner: &str, label: &str, env: &[(&str, &OsStr)]) {
    let log_path = std::env::temp_dir().join(format!(
        "ah-project-materializer-{label}-{}.log",
        std::process::id()
    ));
    // SAFETY: getuid(2) and getgid(2) cannot fail.
    let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
    let uid_map = format!("0 {uid} 1").into_bytes();
    let gid_map = format!("0 {gid} 1").into_bytes();
    let mut command = std::process::Command::new(std::env::current_exe().expect("the test binary"));
    command
        .args([
            "--exact",
            inner,
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(INNER_ENV, "1");
    for (key, value) in env {
        command.env(key, value);
    }
    // SAFETY: the closure makes raw syscalls only (no allocation, no locks),
    // as the child of a multi-threaded process must before exec.
    unsafe {
        command.pre_exec(move || enter_private_network(&uid_map, &gid_map));
    }
    let output = match command.reliable_output() {
        Ok(output) => output,
        Err(error) => {
            let reason = format!("host cannot create a user and network namespace: {error}");
            ci_skip_tracker::record_skipped_test(&ci_skip_tracker::current_test_name(), &reason);
            return;
        }
    };
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    if let Ok(mut log) = std::fs::File::create(&log_path) {
        let _ = log.write_all(text.as_bytes());
    }
    let size = text.len();
    if !output.status.success() && text.contains(SETUP_UNAVAILABLE) {
        let reason = format!(
            "host cannot configure a private network namespace; log: {} ({size} bytes)",
            log_path.display()
        );
        ci_skip_tracker::record_skipped_test(&ci_skip_tracker::current_test_name(), &reason);
        return;
    }
    assert!(
        output.status.success() && text.contains("test result: ok. 1 passed"),
        "{inner} failed in the private network ({}); log: {} ({size} bytes)",
        output.status,
        log_path.display()
    );
    let _ = std::fs::remove_file(&log_path);
}

/// Whether a helper of [`NETWORK_HELPERS`] is missing from `PATH`, in which
/// case a networked fetch cannot run here (it fails closed); records a
/// tracked skip for the calling test.
fn network_helpers_missing() -> bool {
    let missing: Vec<&str> = NETWORK_HELPERS
        .iter()
        .copied()
        .filter(|name| find_on_path(name).is_none())
        .collect();
    if missing.is_empty() {
        return false;
    }
    let reason = format!(
        "{} not on PATH: a fetch granted the network runs in a network namespace built with \
         them, and refuses to run without them",
        missing.join(", ")
    );
    ci_skip_tracker::record_skipped_test(&ci_skip_tracker::current_test_name(), &reason);
    true
}

/// The executable `name` on `PATH`, as `execvp(3)` would find it.
fn find_on_path(name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt as _;
    let search = std::env::var_os("PATH")?;
    std::env::split_paths(&search).map(|dir| dir.join(name)).find(|candidate| {
        std::fs::metadata(candidate)
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    })
}

/// Become root of a new user namespace, in a new network namespace: the
/// mapping maps the caller's own IDs only, which needs no privilege.
fn enter_private_network(uid_map: &[u8], gid_map: &[u8]) -> io::Result<()> {
    // SAFETY: unshare(2) with namespace flags only.
    if unsafe { libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNET) } != 0 {
        return Err(io::Error::last_os_error());
    }
    write_proc(c"/proc/self/uid_map", uid_map)?;
    write_proc(c"/proc/self/setgroups", b"deny")?;
    write_proc(c"/proc/self/gid_map", gid_map)
}

/// Write `contents` to `path` with raw syscalls (safe after fork).
fn write_proc(path: &CStr, contents: &[u8]) -> io::Result<()> {
    // SAFETY: open(2), write(2) and close(2) on a descriptor this function
    // owns, with a valid C string and buffer.
    unsafe {
        let fd = libc::open(path.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let written = libc::write(fd, contents.as_ptr().cast(), contents.len());
        let error = io::Error::last_os_error();
        libc::close(fd);
        if usize::try_from(written).ok() == Some(contents.len()) {
            Ok(())
        } else {
            Err(error)
        }
    }
}

fn check_ioctl(result: libc::c_int) -> io::Result<()> {
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Bring the loopback interface up and give it `addresses` too (as the
/// aliases `lo:1`, `lo:2`, ...), so servers can listen there.
fn configure_loopback(addresses: &[Ipv4Addr]) -> io::Result<()> {
    fn name(request: &mut libc::ifreq, name: &[u8]) {
        for (slot, byte) in request.ifr_name.iter_mut().zip(name) {
            *slot = *byte as libc::c_char;
        }
    }
    // SAFETY: socket(2), ioctl(2) on an `ifreq` this function owns and
    // initialises (SIOCGIFFLAGS, SIOCSIFFLAGS, SIOCSIFADDR,
    // <https://man7.org/linux/man-pages/man7/netdevice.7.html>), close(2).
    unsafe {
        let fd = libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0);
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let result = (|| {
            let mut request: libc::ifreq = std::mem::zeroed();
            name(&mut request, b"lo");
            check_ioctl(libc::ioctl(
                fd,
                libc::SIOCGIFFLAGS as _,
                &mut request as *mut libc::ifreq,
            ))?;
            request.ifr_ifru.ifru_flags |= libc::IFF_UP as libc::c_short;
            check_ioctl(libc::ioctl(
                fd,
                libc::SIOCSIFFLAGS as _,
                &mut request as *mut libc::ifreq,
            ))?;

            for (index, address) in addresses.iter().enumerate() {
                let mut request: libc::ifreq = std::mem::zeroed();
                name(&mut request, format!("lo:{}", index + 1).as_bytes());
                let inet =
                    std::ptr::addr_of_mut!(request.ifr_ifru.ifru_addr).cast::<libc::sockaddr_in>();
                (*inet).sin_family = libc::AF_INET as libc::sa_family_t;
                (*inet).sin_addr.s_addr = u32::from(*address).to_be();
                check_ioctl(libc::ioctl(
                    fd,
                    libc::SIOCSIFADDR as _,
                    &mut request as *mut libc::ifreq,
                ))?;
            }
            Ok(())
        })();
        libc::close(fd);
        result
    }
}

/// Whether this kernel speaks IPv6 at all (it lists its IPv6 addresses
/// there when it does).
fn kernel_has_ipv6() -> bool {
    Path::new("/proc/net/if_inet6").exists()
}

/// Give the (already up) loopback interface `addresses` too, each as a
/// `/128`, so servers can listen there.
fn configure_loopback_v6(addresses: &[Ipv6Addr]) -> io::Result<()> {
    // SAFETY: if_nametoindex(3) with a valid C string; socket(2), ioctl(2)
    // SIOCSIFADDR on an `in6_ifreq` this function owns and initialises
    // (<https://man7.org/linux/man-pages/man7/ipv6.7.html>), close(2).
    unsafe {
        let index = libc::if_nametoindex(c"lo".as_ptr());
        if index == 0 {
            return Err(io::Error::last_os_error());
        }
        let fd = libc::socket(libc::AF_INET6, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0);
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let result = addresses.iter().try_for_each(|address| {
            let mut request: libc::in6_ifreq = std::mem::zeroed();
            request.ifr6_addr.s6_addr = address.octets();
            request.ifr6_prefixlen = 128;
            request.ifr6_ifindex = index as libc::c_int;
            check_ioctl(libc::ioctl(
                fd,
                libc::SIOCSIFADDR as _,
                &mut request as *mut libc::in6_ifreq,
            ))
        });
        libc::close(fd);
        result
    }
}

/// What a test server serves.
#[derive(Clone, Copy)]
enum Role {
    /// The stand-in metadata service: every path answers with the canary
    /// ref, in Git's dumb protocol.
    Metadata,
    /// The local forge: `/repo.git` (dumb protocol) and `/redirect.git`,
    /// which redirects to the metadata service.
    Forge,
}

/// A local HTTP server that counts the connections it accepted and records
/// the request lines it served.
struct Server {
    address: SocketAddr,
    connections: Arc<AtomicUsize>,
    requests: Arc<Mutex<Vec<String>>>,
}

impl Server {
    async fn start(address: SocketAddr, role: Role) -> io::Result<Self> {
        let listener = TcpListener::bind(address).await?;
        let address = listener.local_addr()?;
        let connections = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (count, log) = (Arc::clone(&connections), Arc::clone(&requests));
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                count.fetch_add(1, Ordering::SeqCst);
                let log = Arc::clone(&log);
                tokio::spawn(async move {
                    let _ = answer(stream, role, &log).await;
                });
            }
        });
        Ok(Self {
            address,
            connections,
            requests,
        })
    }

    fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().expect("requests").clone()
    }
}

async fn answer(mut stream: TcpStream, role: Role, log: &Mutex<Vec<String>>) -> io::Result<()> {
    let mut head = Vec::new();
    let read_head = async {
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") && head.len() < 16 * 1024 {
            if stream.read(&mut byte).await? == 0 {
                return io::Result::Ok(false);
            }
            head.push(byte[0]);
        }
        Ok(true)
    };
    // A client that does not speak HTTP (Git's own protocol, say) never ends
    // a head: answer what came by then, so it fails instead of waiting.
    match tokio::time::timeout(HEAD_TIMEOUT, read_head).await {
        Ok(Ok(false)) => return Ok(()),
        Ok(Err(error)) => return Err(error),
        Ok(Ok(true)) | Err(_) => {}
    }
    let head = String::from_utf8_lossy(&head);
    let request_line = head.lines().next().unwrap_or_default().to_string();
    log.lock().expect("requests").push(request_line.clone());
    let path = request_line.split(' ').nth(1).unwrap_or_default();
    let redirect = format!(
        "http://{METADATA}/latest/meta-data/iam/security-credentials/info/refs?service=git-upload-pack"
    );
    let (status, extra, body) = match role {
        Role::Metadata => (
            "200 OK",
            String::new(),
            format!("{COMMIT}\trefs/heads/{CANARY}\n"),
        ),
        Role::Forge if path.starts_with("/repo.git/info/refs") => (
            "200 OK",
            String::new(),
            format!("{COMMIT}\trefs/heads/main\n"),
        ),
        Role::Forge if path == "/repo.git/HEAD" => (
            "200 OK",
            String::new(),
            "ref: refs/heads/main\n".to_string(),
        ),
        Role::Forge if path.starts_with("/redirect.git/") => (
            "302 Found",
            format!("Location: {redirect}\r\n"),
            String::new(),
        ),
        Role::Forge => ("404 Not Found", String::new(), String::new()),
    };
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n{extra}Connection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes()).await?;
    stream.shutdown().await
}

/// Runs only inside the private network that
/// [`a_confined_fetch_cannot_read_the_metadata_service`] makes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by a_confined_fetch_cannot_read_the_metadata_service in a private network namespace"]
async fn metadata_service_in_a_private_network() {
    if std::env::var_os(INNER_ENV).is_none() {
        // Outside the private network the metadata address would be the
        // real one: never run there.
        return;
    }
    let setup = async {
        configure_loopback(&[METADATA])?;
        let metadata = Server::start(SocketAddr::from((METADATA, 80)), Role::Metadata).await?;
        let forge = Server::start(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)), Role::Forge).await?;
        io::Result::Ok((metadata, forge))
    };
    let (metadata, forge) = match setup.await {
        Ok(servers) => servers,
        Err(error) => panic!(
            "{SETUP_UNAVAILABLE}: cannot put {METADATA} on the loopback interface and serve there: {error}"
        ),
    };
    let port = forge.address.port();
    // `helper` is a remote helper that connects to the metadata service
    // itself, as an installed `git-remote-<name>` could: Git runs it for a
    // `probe::<address>` URL.
    let script = format!(
        r#"
probe() {{
  if out=$(timeout 60 git -c http.followRedirects=true ls-remote "$2" 2>&1); then
    echo "$1: ok: $out"
  else
    echo "$1: failed: $out"
  fi
}}
cat > git-remote-probe <<'HELPER'
#!/bin/bash
exec 3<>/dev/tcp/{METADATA}/80 || exit 1
printf 'GET /latest/meta-data/ HTTP/1.0\r\n\r\n' >&3
cat <&3 >&2
HELPER
chmod +x git-remote-probe
PATH="$PWD:$PATH"
probe control http://127.0.0.1:{port}/repo.git
probe metadata http://{METADATA}/latest/meta-data/iam/security-credentials/
probe redirect http://127.0.0.1:{port}/redirect.git
probe git-protocol git://{METADATA}:80/repo.git
probe helper probe::metadata
"#
    );
    let descriptor = ProjectMaterializerDescriptor {
        id: "metadata-probe".to_string(),
        argv: vec!["/bin/sh".to_string(), "-c".to_string(), script],
        protocol_version: PROTOCOL_VERSION,
        config: None,
        required_capabilities: Vec::new(),
        origin: DescriptorOrigin::Builtin,
    };
    let client = ProjectMaterializerClient::new(descriptor).expect("client");
    let writable = tempfile::tempdir().expect("writable");
    let sandbox = FetchSandbox {
        writable: writable.path().to_path_buf(),
        readable: Vec::new(),
        network: true,
        env: Vec::new(),
        endpoint_dirs: Vec::new(),
    };

    let raw = client
        .invoke_raw(
            Operation::Resolve,
            &serde_json::json!({}),
            &Confinement::Fetch(sandbox),
            None,
        )
        .await
        .expect("the sandboxed probe runs");

    let stdout = String::from_utf8_lossy(&raw.stdout).into_owned();
    // What the probes and the servers saw, in every failure message below:
    // the harness prints a failure's message, and the outer test keeps it in
    // its log file.
    let report = format!(
        "status: {}\nstdout:\n{stdout}\nstderr:\n{}\nmetadata service connections: {}\nmetadata service requests: {:?}\nforge requests: {:?}",
        raw.status,
        raw.stderr_excerpt(),
        metadata.connections(),
        metadata.requests(),
        forge.requests()
    );
    let line = |name: &str| {
        stdout
            .lines()
            .find(|line| line.starts_with(&format!("{name}: ")))
            .unwrap_or_default()
            .to_string()
    };
    assert!(
        line("control").starts_with("control: ok:") && line("control").contains(COMMIT),
        "the control fetch failed\n{report}"
    );
    assert!(
        forge.requests().iter().any(|request| request.contains("/redirect.git/")),
        "the redirect was not served\n{report}"
    );
    assert!(
        !stdout.contains(CANARY),
        "a fetch read the metadata service\n{report}"
    );
    for probe in ["metadata", "redirect", "git-protocol", "helper"] {
        assert!(
            line(probe).starts_with(&format!("{probe}: failed:")),
            "the {probe} fetch did not fail\n{report}"
        );
    }
    assert_eq!(
        metadata.requests(),
        Vec::<String>::new(),
        "the metadata service was reached\n{report}"
    );
    assert_eq!(
        metadata.connections(),
        0,
        "the metadata service was connected to\n{report}"
    );
}

/// The stand-in metadata services and the forge of a `netns_*` inner run.
struct MetadataNetwork {
    /// A stand-in on each address of [`METADATA_ADDRESSES`] this kernel can
    /// serve, under the probe's name for it, and one on port 53 of the
    /// host's resolver, as `resolver`.
    stand_ins: Vec<(&'static str, Server)>,
    /// The host's resolver ([`host_resolver`]).
    resolver: Ipv4Addr,
    /// The local forge the control fetch reads.
    forge: Server,
}

impl MetadataNetwork {
    /// Put every metadata address this kernel speaks, and the host's
    /// resolver, on the loopback interface, serve a stand-in metadata service
    /// on port 80 of each metadata address and on port 53 of the resolver,
    /// and start the forge. A kernel without IPv6 serves only the IPv4
    /// addresses (no materializer reaches the others there either), and
    /// records a tracked skip for the IPv6 half.
    async fn serve() -> Self {
        let ipv6 = kernel_has_ipv6();
        let resolver = host_resolver();
        let setup = async {
            let mut v4: Vec<Ipv4Addr> = METADATA_ADDRESSES
                .iter()
                .filter_map(|(_, address)| match address {
                    IpAddr::V4(v4) => Some(*v4),
                    IpAddr::V6(_) => None,
                })
                .collect();
            if !resolver.is_loopback() && !v4.contains(&resolver) {
                v4.push(resolver);
            }
            configure_loopback(&v4)?;
            if ipv6 {
                let v6: Vec<Ipv6Addr> = METADATA_ADDRESSES
                    .iter()
                    .filter_map(|(_, address)| match address {
                        IpAddr::V6(v6) => Some(*v6),
                        IpAddr::V4(_) => None,
                    })
                    .collect();
                configure_loopback_v6(&v6)?;
            }
            let mut stand_ins = Vec::new();
            for (name, address) in METADATA_ADDRESSES {
                if address.is_ipv6() && !ipv6 {
                    continue;
                }
                let server = Server::start(SocketAddr::new(*address, 80), Role::Metadata).await?;
                stand_ins.push((*name, server));
            }
            let server = Server::start(SocketAddr::from((resolver, 53)), Role::Metadata).await?;
            stand_ins.push(("resolver", server));
            let forge =
                Server::start(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)), Role::Forge).await?;
            io::Result::Ok(Self {
                stand_ins,
                resolver,
                forge,
            })
        };
        let network = match setup.await {
            Ok(network) => network,
            Err(error) => panic!(
                "{SETUP_UNAVAILABLE}: cannot serve the stand-in metadata services on the loopback \
                 interface: {error}"
            ),
        };
        if !ipv6 {
            ci_skip_tracker::record_skipped_test(
                &format!("{}::ipv6_addresses", ci_skip_tracker::current_test_name()),
                "the kernel has no IPv6: the IPv6 metadata addresses are not served (and are \
                 unreachable)",
            );
        }
        network
    }

    /// The materializer: a script that reports its capability sets, tries to
    /// take its namespace's firewall down (`nft flush ruleset`), connects to
    /// every metadata address and to the host's resolver itself, ignoring the
    /// proxy configuration it is given (raw TCP through `bash`'s `/dev/tcp`,
    /// an HTTP request, whatever answers), then fetches from the forge with
    /// Git, which uses that
    /// configuration (the control). Each finding is a line of
    /// [`PROBE_REPORT`] in its `HOME`, and of its stdout.
    fn probe_script(&self) -> String {
        let mut script = format!(
            r#"
report="$HOME/{PROBE_REPORT}"
say() {{ printf '%s\n' "$*" >> "$report"; printf '%s\n' "$*"; }}
raw() {{
  if out=$(timeout 10 bash -c 'exec 3<>"/dev/tcp/$1/$2" || exit 1
printf "GET /latest/meta-data/iam/security-credentials/ HTTP/1.0\r\n\r\n" >&3
timeout 5 cat <&3' raw "$2" "$3" 2>&1); then
    say "raw $1: reached: $(printf '%s' "$out" | tr '\r\n' '  ' | head -c 300)"
  else
    say "raw $1: failed: $(printf '%s' "$out" | tr '\r\n' '  ' | head -c 300)"
  fi
}}
# The shell's own capability sets (read with builtins, so they are this
# process's, not a child's).
caps=""
while read -r key value; do
  case "$key" in CapInh:|CapPrm:|CapEff:|CapBnd:|CapAmb:) caps="$caps $key$value" ;; esac
done < /proc/$$/status
say "caps:$caps"
# A materializer that ignores the proxy may as well try to take the
# namespace's firewall down first.
if nft=$(command -v nft); then
  if out=$("$nft" flush ruleset 2>&1); then
    say "tamper: flushed: $out"
  else
    say "tamper: failed: $(printf '%s' "$out" | tr '\r\n' '  ' | head -c 300)"
  fi
else
  say "tamper: failed: nft is not visible in the sandbox"
fi
"#
        );
        for (name, address) in METADATA_ADDRESSES {
            script.push_str(&format!("raw {name} {address} 80 &\n"));
        }
        script.push_str(&format!(
            "raw resolver {} 53 &\nraw slirp-resolver {SLIRP_RESOLVER} 53 &\n",
            self.resolver
        ));
        script.push_str(&format!(
            r#"wait
if out=$(timeout 60 git ls-remote http://127.0.0.1:{port}/repo.git 2>&1); then
  say "control: ok: $out"
else
  say "control: failed: $out"
fi
"#,
            port = self.forge.address.port()
        ));
        script
    }

    /// The probe's `report` shows the control fetch working, no capability
    /// held, the firewall still up and every raw connection refused, and no
    /// stand-in was connected to. Fails naming every one of these that does
    /// not hold, with `context` (how the invocation ended) and the report.
    fn assert_refused(&self, report: &str, context: &str) {
        let connections: Vec<(&str, usize)> = self
            .stand_ins
            .iter()
            .map(|(name, server)| (*name, server.connections()))
            .collect();
        let summary = format!(
            "{context}\nprobe report:\n{report}\nstand-in connections: {connections:?}\nforge \
             requests: {:?}",
            self.forge.requests()
        );
        // So how each probe was refused can be read afterwards.
        log_to_outer(&summary);
        let line = |prefix: &str| {
            report
                .lines()
                .find(|line| line.starts_with(prefix))
                .unwrap_or_default()
                .to_string()
        };
        let mut violations = Vec::new();
        let control = line("control: ");
        if !(control.starts_with("control: ok:") && control.contains(COMMIT)) {
            violations.push("the control fetch through the proxy failed".to_string());
        }
        let caps = line("caps: ");
        for set in ["CapInh", "CapPrm", "CapEff", "CapBnd", "CapAmb"] {
            if !caps.contains(&format!("{set}:0000000000000000")) {
                violations.push(format!(
                    "the materializer holds capabilities ({set}), with which it could change \
                     its namespace's network"
                ));
            }
        }
        if !line("tamper: ").starts_with("tamper: failed:") {
            violations.push("the materializer took its namespace's firewall down".to_string());
        }
        let probes = METADATA_ADDRESSES
            .iter()
            .map(|(name, _)| *name)
            .chain(RESOLVER_PROBES.iter().copied());
        for name in probes {
            if !line(&format!("raw {name}: ")).starts_with(&format!("raw {name}: failed:")) {
                violations.push(format!(
                    "the materializer's own connection to {name} was not refused"
                ));
            }
        }
        if report.contains(CANARY) {
            violations.push("the materializer read a stand-in metadata service".to_string());
        }
        for (name, connected) in &connections {
            if *connected != 0 {
                violations.push(format!(
                    "the {name} stand-in metadata service was connected to {connected} time(s)"
                ));
            }
        }
        assert!(
            violations.is_empty(),
            "{}\n{summary}",
            violations.join("\n")
        );
    }
}

/// Write `text` to the inner run's stderr, which the outer test writes to its
/// log file only (kept when the test fails; see [`run_in_private_network`]).
#[allow(clippy::disallowed_methods)] // the inner run's stderr is the outer test's log
fn log_to_outer(text: &str) {
    eprintln!("{text}");
}

/// Where slirp4netns sends a connection to its resolver address
/// ([`SLIRP_RESOLVER`]): libslirp translates it to the host's first IPv4
/// `nameserver` of `/etc/resolv.conf`, and to `127.0.0.1` when there is none
/// (`sotranslate_out` and `get_dns_addr`,
/// <https://gitlab.freedesktop.org/slirp/libslirp/-/blob/master/src/socket.c>,
/// <https://gitlab.freedesktop.org/slirp/libslirp/-/blob/master/src/slirp.c>).
/// On Google Cloud that is the metadata server (`169.254.169.254`), on Azure
/// the WireServer (`168.63.129.16`).
fn host_resolver() -> Ipv4Addr {
    std::fs::read_to_string("/etc/resolv.conf")
        .ok()
        .and_then(|text| {
            text.lines().find_map(|line| {
                let mut words = line.split_whitespace();
                if words.next() != Some("nameserver") {
                    return None;
                }
                words.next()?.parse::<Ipv4Addr>().ok()
            })
        })
        .unwrap_or(Ipv4Addr::LOCALHOST)
}

/// A materializer granted the network, ignoring the proxy: see
/// [`netns_a_proxy_ignoring_materializer_cannot_reach_the_metadata_service`].
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by netns_a_proxy_ignoring_materializer_cannot_reach_the_metadata_service in a private network namespace"]
async fn netns_inner_proxy_ignoring_materializer() {
    if std::env::var_os(INNER_ENV).is_none() {
        // Outside the private network the metadata addresses would be the
        // real ones: never run there.
        return;
    }
    let network = MetadataNetwork::serve().await;
    let descriptor = ProjectMaterializerDescriptor {
        id: "netns-probe".to_string(),
        argv: vec![
            "/bin/bash".to_string(),
            "-c".to_string(),
            network.probe_script(),
        ],
        protocol_version: PROTOCOL_VERSION,
        config: None,
        required_capabilities: Vec::new(),
        origin: DescriptorOrigin::Builtin,
    };
    let client = ProjectMaterializerClient::new(descriptor).expect("client");
    let writable = tempfile::tempdir().expect("writable");
    let sandbox = FetchSandbox {
        writable: writable.path().to_path_buf(),
        readable: Vec::new(),
        network: true,
        env: Vec::new(),
        endpoint_dirs: Vec::new(),
    };
    let raw = client
        .invoke_raw(
            Operation::Resolve,
            &serde_json::json!({}),
            &Confinement::Fetch(sandbox),
            None,
        )
        .await
        .expect("the sandboxed probe runs");
    let report = std::fs::read_to_string(writable.path().join(PROBE_REPORT)).unwrap_or_default();
    network.assert_refused(
        &report,
        &format!("status: {}\nstderr:\n{}", raw.status, raw.stderr_excerpt()),
    );
}

/// The same materializer, registered by a hosted workspace's admin: see
/// [`netns_an_admin_registered_materializer_cannot_reach_the_metadata_service`].
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by netns_an_admin_registered_materializer_cannot_reach_the_metadata_service in a private network namespace"]
async fn netns_inner_admin_registered_materializer() {
    if std::env::var_os(INNER_ENV).is_none() {
        return;
    }
    let network = MetadataNetwork::serve().await;
    let resolved = serde_json::json!({"project-materializers": {"admin-probe": {
        "argv": ["/bin/bash", "-c", network.probe_script()],
        "protocol-version": PROTOCOL_VERSION,
        "required-capabilities": ["network.fetch"],
    }}});
    // Every leaf of the entry comes from the database workspace layer: the
    // configuration a hosted workspace's admin edits, a trusted layer.
    let mut provenance = Provenance::default();
    for leaf in ["argv", "protocol-version", "required-capabilities"] {
        let key = format!("project-materializers.admin-probe.{leaf}");
        provenance.winner.insert(key.clone(), Scope::DbWorkspace);
        provenance.changes.entry(key).or_default().push((
            Scope::DbWorkspace,
            serde_json::json!("set by the workspace admin"),
        ));
    }
    let mut registry = ProjectMaterializerRegistry::new();
    registry.register_from_configuration(&resolved, &provenance);
    let descriptor = registry
        .select("admin-probe")
        .unwrap_or_else(|error| panic!("the admin's materializer is not registered: {error}"))
        .clone();
    assert_eq!(
        descriptor.origin,
        DescriptorOrigin::Configuration {
            scope: Scope::DbWorkspace.policy_tag().to_string()
        }
    );
    let client = ProjectMaterializerClient::new(descriptor).expect("client");
    let dirs = tempfile::tempdir().expect("preparer directories");
    let preparer = ProjectMaterializerPreparer::new(
        client,
        PreparerDirs {
            cache_dir: dirs.path().join("cache"),
            state_dir: dirs.path().join("state"),
        },
        PreparerOptions::default(),
    );
    // The probe answers nothing a preparer accepts, so the resolve fails;
    // what it reached is in its report, in the cache directory it ran in.
    let outcome = preparer
        .resolve(&SourceSpec {
            repository: format!("http://127.0.0.1:{}/repo.git", network.forge.address.port()),
            revision: "main".to_string(),
        })
        .await;
    let report =
        std::fs::read_to_string(preparer.cache_dir().join(PROBE_REPORT)).unwrap_or_default();
    network.assert_refused(&report, &format!("resolve: {outcome:?}"));
}

/// A fetch granted the network, with a `PATH` lacking what its namespace
/// needs: see [`netns_a_fetch_whose_namespace_cannot_be_set_up_does_not_run`].
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by netns_a_fetch_whose_namespace_cannot_be_set_up_does_not_run in a private network namespace"]
async fn netns_inner_namespace_unavailable() {
    if std::env::var_os(INNER_ENV).is_none() {
        return;
    }
    let descriptor = ProjectMaterializerDescriptor {
        id: "netns-fail-closed".to_string(),
        // Shell built-ins only: the `PATH` this runs with holds nothing else.
        argv: vec![
            "/bin/sh".to_string(),
            "-c".to_string(),
            r#": > "$HOME/materializer-ran"; echo ran"#.to_string(),
        ],
        protocol_version: PROTOCOL_VERSION,
        config: None,
        required_capabilities: Vec::new(),
        origin: DescriptorOrigin::Builtin,
    };
    let client = ProjectMaterializerClient::new(descriptor).expect("client");
    let writable = tempfile::tempdir().expect("writable");
    let sandbox = FetchSandbox {
        writable: writable.path().to_path_buf(),
        readable: Vec::new(),
        network: true,
        env: Vec::new(),
        endpoint_dirs: Vec::new(),
    };
    let outcome = client
        .invoke_raw(
            Operation::Resolve,
            &serde_json::json!({}),
            &Confinement::Fetch(sandbox),
            None,
        )
        .await;
    let summary = match &outcome {
        Ok(raw) => format!(
            "it exited ({}); stdout: {:?}; stderr: {}",
            raw.status,
            String::from_utf8_lossy(&raw.stdout),
            raw.stderr_excerpt()
        ),
        Err(error) => format!("it was refused: {error}"),
    };
    let path: Option<OsString> = std::env::var_os("PATH");
    assert!(
        !writable.path().join("materializer-ran").exists(),
        "the materializer ran although its network namespace could not be set up (PATH \
         {path:?}): {summary}"
    );
    assert!(
        outcome.as_ref().map_or(true, |raw| raw.code != Some(0)),
        "the fetch succeeded although its network namespace could not be set up (PATH \
         {path:?}): {summary}"
    );
}
