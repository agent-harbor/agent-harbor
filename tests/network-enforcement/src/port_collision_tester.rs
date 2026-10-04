// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Same-port probe: `port_collision_tester <port> <hold-seconds>`.
//!
//! Binds TCP and UDP on `127.0.0.1:<port>`, prints `bound`, holds both for
//! `<hold-seconds>`, then checks that a TCP connection and a UDP datagram to
//! the port reach *these* sockets (a unique token round-trips). Exit 0 on
//! success, 1 if either bind fails or the token comes back wrong.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::time::Duration;
use tracing::error;

fn run(port: u16, hold: u64) -> std::io::Result<bool> {
    let tcp = TcpListener::bind(("127.0.0.1", port))?;
    let udp = UdpSocket::bind(("127.0.0.1", port))?;
    // The orchestrator waits for this line before starting the second job.
    let mut out = std::io::stdout().lock();
    out.write_all(b"bound\n")?;
    out.flush()?;
    drop(out);
    std::thread::sleep(Duration::from_secs(hold));
    let token = format!("tok-{}", std::process::id());
    let mut client = TcpStream::connect(("127.0.0.1", port))?;
    let (mut server, _) = tcp.accept()?;
    client.write_all(token.as_bytes())?;
    let mut buf = vec![0u8; token.len()];
    server.read_exact(&mut buf)?;
    let tcp_ok = buf == token.as_bytes();
    let sender = UdpSocket::bind(("127.0.0.1", 0))?;
    sender.send_to(token.as_bytes(), ("127.0.0.1", port))?;
    udp.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut ubuf = [0u8; 64];
    let n = udp.recv(&mut ubuf)?;
    Ok(tcp_ok && &ubuf[..n] == token.as_bytes())
}

fn main() {
    tracing_subscriber::fmt::init();
    let mut args = std::env::args().skip(1);
    let port: u16 = args.next().and_then(|p| p.parse().ok()).unwrap_or(0);
    let hold: u64 = args.next().and_then(|h| h.parse().ok()).unwrap_or(0);
    if port == 0 {
        error!("usage: port_collision_tester <port> <hold-seconds>");
        std::process::exit(64);
    }
    match run(port, hold) {
        Ok(true) => std::process::exit(0),
        Ok(false) => {
            error!(port, "token crossed to another listener");
            std::process::exit(1);
        }
        Err(e) => {
            error!(port, error = %e, "same-port probe failed");
            std::process::exit(1);
        }
    }
}
