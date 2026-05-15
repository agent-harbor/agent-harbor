// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::io::Write;
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

fn main() -> std::io::Result<()> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let use_connectx = matches!(args.first().map(String::as_str), Some("--connectx"));
    if use_connectx {
        let _ = args.remove(0);
    }
    let mut args = args.into_iter();
    let addr = args
        .next()
        .expect("usage: connect_probe [--connectx] <socket-addr> <payload>")
        .parse::<SocketAddr>()
        .expect("socket address must be host:port");
    let payload = args.next().expect("usage: connect_probe [--connectx] <socket-addr> <payload>");

    let mut stream = connect_stream(addr, use_connectx)?;
    stream.set_nodelay(true)?;
    stream.write_all(payload.as_bytes())?;
    stream.flush()?;
    Ok(())
}

fn connect_stream(addr: SocketAddr, use_connectx: bool) -> std::io::Result<TcpStream> {
    if use_connectx {
        return connect_stream_with_connectx(addr);
    }
    TcpStream::connect_timeout(&addr, Duration::from_secs(3))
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
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    stream.set_write_timeout(Some(Duration::from_secs(3)))?;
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
