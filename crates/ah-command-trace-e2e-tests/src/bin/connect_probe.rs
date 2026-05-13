// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::io::Write;
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

fn main() -> std::io::Result<()> {
    let mut args = std::env::args().skip(1);
    let addr = args
        .next()
        .expect("usage: connect_probe <socket-addr> <payload>")
        .parse::<SocketAddr>()
        .expect("socket address must be host:port");
    let payload = args.next().expect("usage: connect_probe <socket-addr> <payload>");

    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(3))?;
    stream.set_nodelay(true)?;
    stream.write_all(payload.as_bytes())?;
    stream.flush()?;
    Ok(())
}
