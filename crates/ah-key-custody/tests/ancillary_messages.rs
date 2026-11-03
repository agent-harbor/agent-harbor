// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Real Linux ancillary-message regression coverage for both glibc and musl.
//!
//! No socket or libc structure is mocked. The kernel attaches credentials and
//! pidfds to real Unix-stream messages and installs SCM_RIGHTS descriptors. A
//! passed socket's peer changes from WouldBlock to EOF only when all received
//! copies have been closed, so descriptor cleanup cannot pass vacuously. These
//! tests also run in the focused Nix musl check, compiling the production sys
//! module against musl's different msghdr/cmsghdr field widths.

#![cfg(target_os = "linux")]

mod support;

use std::io::{self, BufRead as _, BufReader, Read as _, Write as _};
use std::os::fd::{AsFd as _, AsRawFd as _, RawFd};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use ah_key_custody::linux::sys;
use ah_key_custody::{RefusalCode, Response};
use support::{TestBroker, TestLog};

fn send_rights(socket: &UnixStream, descriptors: &[RawFd], bytes: &[u8]) {
    let payload_size = std::mem::size_of_val(descriptors);
    // SAFETY: CMSG_SPACE computes storage for this small descriptor array.
    let space = unsafe { libc::CMSG_SPACE(payload_size as libc::c_uint) } as usize;
    // u64 allocation meets cmsghdr alignment on both supported Linux ABIs.
    let mut control = vec![0u64; space.div_ceil(std::mem::size_of::<u64>())];
    let mut iov = libc::iovec {
        iov_base: bytes.as_ptr().cast_mut().cast(),
        iov_len: bytes.len(),
    };
    // SAFETY: zero is a valid empty msghdr; every buffer remains live through sendmsg.
    let mut header: libc::msghdr = unsafe { std::mem::zeroed() };
    header.msg_iov = &mut iov;
    header.msg_iovlen = 1;
    header.msg_control = control.as_mut_ptr().cast();
    header.msg_controllen = space as _;
    // SAFETY: control has CMSG_SPACE(payload_size) bytes with header alignment.
    unsafe {
        let cmsg = libc::CMSG_FIRSTHDR(&header);
        assert!(
            !cmsg.is_null(),
            "the send buffer must contain a control header"
        );
        (*cmsg).cmsg_level = libc::SOL_SOCKET;
        (*cmsg).cmsg_type = libc::SCM_RIGHTS;
        (*cmsg).cmsg_len = libc::CMSG_LEN(payload_size as libc::c_uint) as _;
        std::ptr::copy_nonoverlapping(
            descriptors.as_ptr().cast::<u8>(),
            libc::CMSG_DATA(cmsg),
            payload_size,
        );
        assert_eq!(
            libc::sendmsg(socket.as_raw_fd(), &header, libc::MSG_NOSIGNAL),
            bytes.len() as isize,
            "sendmsg: {}",
            io::Error::last_os_error()
        );
    }
}

fn assert_identity(segment: &sys::ReceivedSegment, log: &mut TestLog) {
    let credentials = segment.credentials.as_ref().expect("kernel credentials");
    log.record(format!(
        "credentials: pid={} uid={} gid={}; control_truncated={}",
        credentials.pid, credentials.uid, credentials.gid, segment.control_truncated
    ));
    assert_eq!(
        credentials.pid,
        std::process::id() as libc::pid_t,
        "{}",
        log.context()
    );
    // SAFETY: geteuid/getegid cannot fail.
    unsafe {
        assert_eq!(credentials.uid, libc::geteuid(), "{}", log.context());
        assert_eq!(credentials.gid, libc::getegid(), "{}", log.context());
    }
    let pidfd = segment.pidfd.as_ref().expect("kernel pidfd").as_ref().expect("valid pidfd");
    assert!(sys::pidfd_alive(pidfd.as_fd()), "{}", log.context());
    assert_eq!(
        sys::pidfd_pid(pidfd.as_fd()).expect("pidfd fdinfo"),
        Some(credentials.pid),
        "{}",
        log.context()
    );
    // SAFETY: pidfd is an open descriptor, and F_GETFD takes no third argument.
    let flags = unsafe { libc::fcntl(pidfd.as_raw_fd(), libc::F_GETFD) };
    assert!(flags >= 0, "F_GETFD must succeed {}", log.context());
    assert_ne!(
        flags & libc::FD_CLOEXEC,
        0,
        "pidfd must be close-on-exec {}",
        log.context()
    );
}

#[test]
fn test_recvmsg_keeps_kernel_identity_and_closes_every_passed_descriptor() {
    let mut log =
        TestLog::new("test_recvmsg_keeps_kernel_identity_and_closes_every_passed_descriptor");
    let (sender, receiver) = UnixStream::pair().expect("message socket pair");
    sys::enable_per_message_credentials(receiver.as_raw_fd()).expect("per-message identity");
    let mut witnesses = Vec::new();
    let mut originals = Vec::new();
    for _ in 0..3 {
        let (witness, original) = UnixStream::pair().expect("descriptor witness pair");
        witness.set_nonblocking(true).expect("nonblocking witness");
        witnesses.push(witness);
        originals.push(original);
    }
    let descriptors = originals.iter().map(|socket| socket.as_raw_fd()).collect::<Vec<_>>();
    send_rights(&sender, &descriptors, b"kernel-identity-and-rights");
    drop(originals);
    for witness in &mut witnesses {
        assert_eq!(
            witness.read(&mut [0]).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
    }
    log.record("all three peers remain open while the kernel holds queued rights");
    let segment = sys::receive_segment(receiver.as_raw_fd(), 128).expect("receive message");
    assert_eq!(
        segment.bytes,
        b"kernel-identity-and-rights",
        "{}",
        log.context()
    );
    assert!(!segment.control_truncated, "{}", log.context());
    assert_identity(&segment, &mut log);
    for witness in &mut witnesses {
        assert_eq!(
            witness.read(&mut [0]).expect("received rights must be closed"),
            0,
            "{}",
            log.context()
        );
    }
    log.record("all three peers reached EOF after the production receiver closed SCM_RIGHTS");
}

#[test]
fn test_recvmsg_closes_delivered_rights_when_control_data_is_truncated() {
    let mut log =
        TestLog::new("test_recvmsg_closes_delivered_rights_when_control_data_is_truncated");
    let (sender, receiver) = UnixStream::pair().expect("message socket pair");
    sys::enable_per_message_credentials(receiver.as_raw_fd()).expect("per-message identity");
    let (mut witness, original) = UnixStream::pair().expect("descriptor witness pair");
    witness.set_nonblocking(true).expect("nonblocking witness");
    // Eighty rights exceed the production 256-byte control buffer. The kernel
    // closes discarded rights; the receiver must close every delivered one.
    send_rights(&sender, &[original.as_raw_fd(); 80], b"truncated-rights");
    drop(original);
    assert_eq!(
        witness.read(&mut [0]).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    let segment =
        sys::receive_segment(receiver.as_raw_fd(), 128).expect("receive truncated control");
    assert_eq!(segment.bytes, b"truncated-rights", "{}", log.context());
    assert!(
        segment.control_truncated,
        "truncation must be observable {}",
        log.context()
    );
    // MSG_CTRUNC explicitly means identity may be incomplete: Linux can emit
    // SCM_PIDFD after rights, beyond the available buffer. Full identity is
    // asserted in the untruncated test; here the contract is refusal plus no
    // leaked descriptors, not preservation of a control message that was cut.
    log.record(format!(
        "truncated identity: credentials={} pidfd={}",
        segment.credentials.is_some(),
        segment.pidfd.is_some()
    ));
    assert_eq!(
        witness.read(&mut [0]).expect("all delivered rights must be closed"),
        0,
        "{}",
        log.context()
    );
    log.record("MSG_CTRUNC was set and the peer reached EOF with no leaked rights");

    // Drive that refusal through the actual broker as well. No executable is
    // pinned: the expected outcome must be NoSenderIdentity from truncation,
    // before any executable-policy decision, rather than an ordinary NotPinned.
    let broker = TestBroker::start(&[], 1);
    let stream = UnixStream::connect(&broker.socket).expect("connect to broker");
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .expect("bounded broker read");
    let mut reader = BufReader::new(&stream);
    let mut line = String::new();
    reader.read_line(&mut line).expect("broker greeting");
    assert_eq!(
        line.trim(),
        ah_key_custody::protocol::GREETING,
        "{}",
        log.context()
    );
    let (mut broker_witness, broker_original) =
        UnixStream::pair().expect("broker descriptor witness");
    broker_witness.set_nonblocking(true).expect("nonblocking broker witness");
    send_rights(&stream, &[broker_original.as_raw_fd(); 80], b"MAC 01\n");
    drop(broker_original);
    line.clear();
    reader.read_line(&mut line).expect("broker refusal");
    log.record(format!("broker reply: {}", line.trim()));
    assert!(
        line.starts_with("REFUSED no-sender-identity"),
        "{}",
        log.context()
    );
    assert!(line.contains("truncated"), "{}", log.context());
    assert_eq!(
        broker_witness.read(&mut [0]).expect("broker must close every right"),
        0,
        "{}",
        log.context()
    );
    drop(reader);
    drop(stream);
    let outcomes = broker.finish();
    assert_eq!(outcomes.len(), 1, "{}", log.context());
    assert!(
        matches!(&outcomes[0].response, Response::Refused(refusal)
        if refusal.code == RefusalCode::NoSenderIdentity && refusal.detail.contains("truncated")),
        "{}",
        log.context()
    );
}

#[test]
fn test_recvmsg_does_not_invent_identity_without_per_message_credentials() {
    let mut log =
        TestLog::new("test_recvmsg_does_not_invent_identity_without_per_message_credentials");
    let (mut sender, receiver) = UnixStream::pair().expect("message socket pair");
    sender.write_all(b"plain-stream").expect("write plain message");
    let segment = sys::receive_segment(receiver.as_raw_fd(), 128).expect("receive plain message");
    assert_eq!(segment.bytes, b"plain-stream", "{}", log.context());
    assert!(segment.credentials.is_none(), "{}", log.context());
    assert!(segment.pidfd.is_none(), "{}", log.context());
    assert!(!segment.control_truncated, "{}", log.context());
    log.record("ordinary stream data had neither credentials nor a pidfd");
}
