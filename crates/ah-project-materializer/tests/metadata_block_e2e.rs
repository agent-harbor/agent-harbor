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
//! A host that cannot make that private network, or cannot configure it,
//! records a tracked skip (`ci_skip_tracker`) instead.

#![cfg(target_os = "linux")]

use ah_process_output::ReliableOutput as _;
use ah_project_materializer::client::{Confinement, FetchSandbox, ProjectMaterializerClient};
use ah_project_materializer::protocol::{Operation, PROTOCOL_VERSION};
use ah_project_materializer::registry::{DescriptorOrigin, ProjectMaterializerDescriptor};
use std::ffi::CStr;
use std::io::{self, Write as _};
use std::net::{Ipv4Addr, SocketAddr};
use std::os::unix::process::CommandExt as _;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// The test that runs inside the private network.
const INNER: &str = "metadata_service_in_a_private_network";
/// Set for the inner run only.
const INNER_ENV: &str = "AH_MATERIALIZER_METADATA_PRIVATE_NETWORK";
/// The cloud instance-metadata address.
const METADATA: Ipv4Addr = Ipv4Addr::new(169, 254, 169, 254);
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
    let log_path = std::env::temp_dir().join(format!(
        "ah-project-materializer-metadata-e2e-{}.log",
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
            INNER,
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(INNER_ENV, "1");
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
        "the fetch in the private network failed ({}); log: {} ({size} bytes)",
        output.status,
        log_path.display()
    );
    let _ = std::fs::remove_file(&log_path);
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

/// Bring the loopback interface up and give it `address` too (as the
/// alias `lo:1`), so a server can listen there.
fn configure_loopback(address: Ipv4Addr) -> io::Result<()> {
    fn name(request: &mut libc::ifreq, name: &[u8]) {
        for (slot, byte) in request.ifr_name.iter_mut().zip(name) {
            *slot = *byte as libc::c_char;
        }
    }
    fn check(result: libc::c_int) -> io::Result<()> {
        if result < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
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
            check(libc::ioctl(
                fd,
                libc::SIOCGIFFLAGS as _,
                &mut request as *mut libc::ifreq,
            ))?;
            request.ifr_ifru.ifru_flags |= libc::IFF_UP as libc::c_short;
            check(libc::ioctl(
                fd,
                libc::SIOCSIFFLAGS as _,
                &mut request as *mut libc::ifreq,
            ))?;

            let mut request: libc::ifreq = std::mem::zeroed();
            name(&mut request, b"lo:1");
            let inet =
                std::ptr::addr_of_mut!(request.ifr_ifru.ifru_addr).cast::<libc::sockaddr_in>();
            (*inet).sin_family = libc::AF_INET as libc::sa_family_t;
            (*inet).sin_addr.s_addr = u32::from(address).to_be();
            check(libc::ioctl(
                fd,
                libc::SIOCSIFADDR as _,
                &mut request as *mut libc::ifreq,
            ))
        })();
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
        configure_loopback(METADATA)?;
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
