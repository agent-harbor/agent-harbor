// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Connects to `<socket-addr>` (through `connect(2)` or, with `--connectx`,
//! macOS `connectx(2)`) and writes `<payload>`, so the connect-redirect tests
//! can observe what the command-trace shim does to the call.
//!
//! With `--resolve`, `<socket-addr>` is `<host>:<port>` instead: the probe
//! resolves the host through `getaddrinfo(3)` (Rust's `ToSocketAddrs`), as a
//! client that dials a provider by name does, and connects to the resolved
//! addresses in order until one connect succeeds. It names each resolved
//! address on stderr (`connect_probe: resolved=<addr>`).
//!
//! Before anything else can fail, the probe reports how long the connect call
//! itself took on stderr, as one line starting with [`CONNECT_REPORT_PREFIX`]:
//!
//! ```text
//! connect_probe: connect_elapsed_us=<microseconds> outcome=<ok|ErrorKind>
//! ```
//!
//! A test that has to tell a refusal decided inside the hook from a network
//! timeout reads that duration instead of timing the whole process, whose
//! start-up under `DYLD_INSERT_LIBRARIES`/`LD_PRELOAD` can take seconds on a
//! loaded host and says nothing about the connect.

use std::io::Write;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

/// Prefix of the stderr line that reports the connect's duration.
const CONNECT_REPORT_PREFIX: &str = "connect_probe: connect_elapsed_us=";

/// The probe's own connect timeout. A connect that reaches the network and
/// gets no answer fails with `TimedOut` after this long.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);

fn main() -> std::io::Result<()> {
    const USAGE: &str =
        "usage: connect_probe [--connectx] [--resolve] <socket-addr|host:port> <payload>";
    let mut use_connectx = false;
    let mut resolve = false;
    let mut positional = Vec::new();
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--connectx" if positional.is_empty() => use_connectx = true,
            "--resolve" if positional.is_empty() => resolve = true,
            _ => positional.push(arg),
        }
    }
    let mut args = positional.into_iter();
    let target = args.next().expect(USAGE);
    let payload = args.next().expect(USAGE);
    let addrs: Vec<SocketAddr> = if resolve {
        let resolved: Vec<SocketAddr> = target.to_socket_addrs()?.collect();
        for addr in &resolved {
            eprintln!("connect_probe: resolved={addr}");
        }
        resolved
    } else {
        vec![target.parse::<SocketAddr>().expect("socket address must be host:port")]
    };

    let started = Instant::now();
    let connected = connect_first(&addrs, use_connectx);
    let elapsed = started.elapsed();
    let outcome = match &connected {
        Ok(_) => "ok".to_string(),
        Err(error) => format!("{:?}", error.kind()),
    };
    eprintln!(
        "{CONNECT_REPORT_PREFIX}{} outcome={outcome}",
        elapsed.as_micros()
    );
    let mut stream = connected?;
    stream.set_nodelay(true)?;
    stream.write_all(payload.as_bytes())?;
    stream.flush()?;
    Ok(())
}

/// Connects to each address in turn, as a client does with the answers of a
/// name lookup, and returns the first connection, or the last error.
fn connect_first(addrs: &[SocketAddr], use_connectx: bool) -> std::io::Result<TcpStream> {
    let mut last_error = std::io::Error::new(
        std::io::ErrorKind::NotFound,
        "the name resolved to no address",
    );
    for addr in addrs {
        match connect_stream(*addr, use_connectx) {
            Ok(stream) => return Ok(stream),
            Err(error) => last_error = error,
        }
    }
    Err(last_error)
}

fn connect_stream(addr: SocketAddr, use_connectx: bool) -> std::io::Result<TcpStream> {
    if use_connectx {
        return connect_stream_with_connectx(addr);
    }
    TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT)
}

#[cfg(not(target_os = "macos"))]
fn connect_stream_with_connectx(_addr: SocketAddr) -> std::io::Result<TcpStream> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "--connectx is only supported on macOS",
    ))
}

#[cfg(target_os = "macos")]
fn connect_stream_with_connectx(addr: SocketAddr) -> std::io::Result<TcpStream> {
    use std::os::unix::io::FromRawFd;
    use std::ptr;

    let family = match addr {
        SocketAddr::V4(_) => libc::AF_INET,
        SocketAddr::V6(_) => libc::AF_INET6,
    };
    let fd = unsafe { libc::socket(family, libc::SOCK_STREAM, 0) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }

    let (storage, storage_len) = sockaddr_storage_from_addr(addr);
    let endpoints = libc::sa_endpoints_t {
        sae_srcif: 0,
        sae_srcaddr: ptr::null(),
        sae_srcaddrlen: 0,
        sae_dstaddr: &storage as *const libc::sockaddr_storage as *const libc::sockaddr,
        sae_dstaddrlen: storage_len,
    };

    let result = unsafe {
        libc::connectx(
            fd,
            &endpoints,
            libc::SAE_ASSOCID_ANY,
            0,
            ptr::null(),
            0,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    if result != 0 {
        let error = std::io::Error::last_os_error();
        unsafe {
            libc::close(fd);
        }
        return Err(error);
    }

    let stream = unsafe { TcpStream::from_raw_fd(fd) };
    stream.set_read_timeout(Some(CONNECT_TIMEOUT))?;
    stream.set_write_timeout(Some(CONNECT_TIMEOUT))?;
    Ok(stream)
}

#[cfg(target_os = "macos")]
fn sockaddr_storage_from_addr(addr: SocketAddr) -> (libc::sockaddr_storage, libc::socklen_t) {
    use std::mem;

    let mut storage: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
    match addr {
        SocketAddr::V4(addr) => {
            let sockaddr = unsafe {
                &mut *(&mut storage as *mut libc::sockaddr_storage as *mut libc::sockaddr_in)
            };
            sockaddr.sin_len = mem::size_of::<libc::sockaddr_in>() as u8;
            sockaddr.sin_family = libc::AF_INET as _;
            sockaddr.sin_port = addr.port().to_be();
            sockaddr.sin_addr = libc::in_addr {
                s_addr: u32::from(*addr.ip()).to_be(),
            };
            (
                storage,
                mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
            )
        }
        SocketAddr::V6(addr) => {
            let sockaddr = unsafe {
                &mut *(&mut storage as *mut libc::sockaddr_storage as *mut libc::sockaddr_in6)
            };
            sockaddr.sin6_len = mem::size_of::<libc::sockaddr_in6>() as u8;
            sockaddr.sin6_family = libc::AF_INET6 as _;
            sockaddr.sin6_port = addr.port().to_be();
            sockaddr.sin6_flowinfo = addr.flowinfo();
            sockaddr.sin6_addr = libc::in6_addr {
                s6_addr: addr.ip().octets(),
            };
            sockaddr.sin6_scope_id = addr.scope_id();
            (
                storage,
                mem::size_of::<libc::sockaddr_in6>() as libc::socklen_t,
            )
        }
    }
}
