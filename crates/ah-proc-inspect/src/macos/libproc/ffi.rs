// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `<sys/proc_info.h>` declarations the `libc` crate does not bind.
//!
//! `libc` already provides `proc_pidinfo`, `proc_pidfdinfo`,
//! `proc_listchildpids`, `proc_pid_rusage`, `proc_taskallinfo`,
//! `proc_threadinfo`, `proc_fdinfo`, `vinfo_stat` and `vnode_info_path`. It
//! does not provide the per-descriptor result structures of
//! `proc_pidfdinfo` (vnode-with-path, socket and pipe), the short BSD info
//! record, nor a few flavour constants. They are declared here, field for
//! field, from the macOS SDK header
//! (`MacOSX.sdk/usr/include/sys/proc_info.h`, also published with XNU:
//! <https://github.com/apple-oss-distributions/xnu/blob/main/bsd/sys/proc_info.h>).
//!
//! Every structure carries a compile-time size assertion against the value
//! the SDK's `sizeof` reports on Apple Silicon and x86_64 (the layouts are
//! identical on both: all fields are fixed-width and the structures are
//! naturally aligned), so a transcription mistake fails the build instead of
//! misreading kernel memory.
//!
//! None of these flavours requires an entitlement: XNU's
//! `proc_pidinfo_internal` / `proc_pidfdinfo` only require that the caller
//! has the same effective uid as the target (or is root), except for
//! `PROC_PIDT_SHORTBSDINFO`, which any caller may read.

#![allow(non_camel_case_types)]

use libc::{c_char, c_int, vinfo_stat, vnode_info_path};

/// `PROC_PIDLISTTHREADS`: the target's threads as `cthread_self` handles.
pub const PROC_PIDLISTTHREADS: c_int = 6;

/// `PROC_PIDLISTTHREADIDS`: the target's threads as 64-bit thread ids (the
/// value `pthread_threadid_np` returns and `sample(1)` prints as
/// `Thread_<id>`). Defined in XNU's `proc_info_private.h`, not in the public
/// SDK header; supported since macOS 10.13. When a kernel rejects it the
/// inspector falls back to [`PROC_PIDLISTTHREADS`].
pub const PROC_PIDLISTTHREADIDS: c_int = 28;

/// `PROC_PIDTHREADID64INFO`: `proc_threadinfo` for a thread named by its
/// 64-bit thread id.
pub const PROC_PIDTHREADID64INFO: c_int = 15;

/// `PROC_PIDT_SHORTBSDINFO`: `proc_bsdshortinfo`, readable for any user's
/// process.
pub const PROC_PIDT_SHORTBSDINFO: c_int = 13;

/// `proc_pidfdinfo` flavour: `vnode_fdinfowithpath`.
pub const PROC_PIDFDVNODEPATHINFO: c_int = 2;

/// `proc_pidfdinfo` flavour: `socket_fdinfo`.
pub const PROC_PIDFDSOCKETINFO: c_int = 3;

/// `proc_pidfdinfo` flavour: `pipe_fdinfo`.
pub const PROC_PIDFDPIPEINFO: c_int = 6;

/// `socket_info::soi_kind`: an Internet-domain socket (`pri_in` is valid).
pub const SOCKINFO_IN: c_int = 1;
/// `socket_info::soi_kind`: a TCP socket (`pri_tcp` is valid).
pub const SOCKINFO_TCP: c_int = 2;
/// `socket_info::soi_kind`: a Unix-domain socket (`pri_un` is valid).
pub const SOCKINFO_UN: c_int = 3;

/// `in_sockinfo::insi_vflag` bit: the addresses are IPv4 (`INI_IPV4`).
pub const INI_IPV4: u8 = 0x1;
/// `in_sockinfo::insi_vflag` bit: the addresses are IPv6 (`INI_IPV6`).
pub const INI_IPV6: u8 = 0x2;

/// `vnode_info::vi_type` values (`enum vtype`, `<sys/vnode.h>`).
pub const VREG: c_int = 1;
/// A character device (`VCHR`) — terminals are character devices.
pub const VCHR: c_int = 4;
/// A named pipe (`VFIFO`).
pub const VFIFO: c_int = 7;

/// `TH_FLAGS_IDLE`: the thread is the kernel's idle thread for its CPU.
pub const TH_FLAGS_IDLE: c_int = 0x2;

/// `mach_timebase_info_data_t` (`<mach/mach_time.h>`): the ratio converting
/// Mach absolute time units to nanoseconds. Declared here because the `libc`
/// binding is deprecated in favour of the `mach2` crate, which this crate
/// does not otherwise need.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct mach_timebase_info {
    pub numer: u32,
    pub denom: u32,
}

unsafe extern "C" {
    /// `kern_return_t mach_timebase_info(mach_timebase_info_t info)`
    /// (libSystem): <https://developer.apple.com/documentation/kernel/1462446-mach_timebase_info>.
    pub fn mach_timebase_info(info: *mut mach_timebase_info) -> c_int;
}

/// `struct proc_fileinfo` — the common header of every `*_fdinfo` result.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct proc_fileinfo {
    pub fi_openflags: u32,
    pub fi_status: u32,
    pub fi_offset: i64,
    pub fi_type: i32,
    pub fi_guardflags: u32,
}

/// `struct vnode_fdinfowithpath` — `PROC_PIDFDVNODEPATHINFO`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct vnode_fdinfowithpath {
    pub pfi: proc_fileinfo,
    pub pvip: vnode_info_path,
}

/// `struct sockbuf_info` — one direction of a socket's buffer.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct sockbuf_info {
    /// Bytes currently queued (`sb_cc`).
    pub sbi_cc: u32,
    pub sbi_hiwat: u32,
    pub sbi_mbcnt: u32,
    pub sbi_mbmax: u32,
    pub sbi_lowat: u32,
    pub sbi_flags: i16,
    pub sbi_timeo: i16,
}

/// `struct in4in6_addr` — an IPv4 address in an IPv6-sized slot.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct in4in6_addr {
    pub i46a_pad32: [u32; 3],
    /// `struct in_addr`, network byte order.
    pub i46a_addr4: [u8; 4],
}

/// The address union of `in_sockinfo` (`ina_46` / `ina_6`).
#[repr(C)]
#[derive(Clone, Copy)]
pub union in_sockinfo_addr {
    pub ina_46: in4in6_addr,
    /// `struct in6_addr`, network byte order.
    pub ina_6: [u8; 16],
}

/// `insi_v4` of `in_sockinfo`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct in_sockinfo_v4 {
    pub in4_tos: u8,
}

/// `insi_v6` of `in_sockinfo`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct in_sockinfo_v6 {
    pub in6_hlim: u8,
    pub in6_cksum: c_int,
    pub in6_ifindex: u16,
    pub in6_hops: i16,
}

/// `struct in_sockinfo` — an Internet-domain socket's addresses.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct in_sockinfo {
    /// Foreign port, network byte order in the low 16 bits.
    pub insi_fport: c_int,
    /// Local port, network byte order in the low 16 bits.
    pub insi_lport: c_int,
    pub insi_gencnt: u64,
    pub insi_flags: u32,
    pub insi_flow: u32,
    /// [`INI_IPV4`] / [`INI_IPV6`].
    pub insi_vflag: u8,
    pub insi_ip_ttl: u8,
    pub rfu_1: u32,
    pub insi_faddr: in_sockinfo_addr,
    pub insi_laddr: in_sockinfo_addr,
    pub insi_v4: in_sockinfo_v4,
    pub insi_v6: in_sockinfo_v6,
}

/// `TSI_T_NTIMERS`.
pub const TSI_T_NTIMERS: usize = 4;

/// `struct tcp_sockinfo` — a TCP socket: addresses plus connection state.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct tcp_sockinfo {
    pub tcpsi_ini: in_sockinfo,
    /// `TSI_S_*` (see [`tsi_state`]).
    pub tcpsi_state: c_int,
    pub tcpsi_timer: [c_int; TSI_T_NTIMERS],
    pub tcpsi_mss: c_int,
    pub tcpsi_flags: u32,
    pub rfu_1: u32,
    pub tcpsi_tp: u64,
}

/// Size of `struct un_sockinfo`, the largest member of `soi_proto`.
///
/// `un_sockinfo` is `{ uint64_t unsi_conn_so; uint64_t unsi_conn_pcb;
/// union { struct sockaddr_un ua_sun; char ua_dummy[SOCK_MAXADDRLEN]; }
/// unsi_addr, unsi_caddr; }` — 8 + 8 + 255 + 255 bytes, padded to 528. It is
/// read as raw bytes ([`UN_SOCKINFO_ADDR_OFFSET`]) rather than declared,
/// because only the two embedded `sockaddr_un` paths are used.
pub const UN_SOCKINFO_SIZE: usize = 528;

/// Offset of `unsi_addr` (the local `sockaddr_un`) inside `un_sockinfo`.
pub const UN_SOCKINFO_ADDR_OFFSET: usize = 16;

/// Offset of `unsi_caddr` (the peer's `sockaddr_un`) inside `un_sockinfo`.
pub const UN_SOCKINFO_CADDR_OFFSET: usize = 16 + SOCK_MAXADDRLEN;

/// `SOCK_MAXADDRLEN` (`<sys/socket.h>`).
pub const SOCK_MAXADDRLEN: usize = 255;

/// The protocol-specific union of `socket_info` (`soi_proto`).
#[repr(C)]
#[derive(Clone, Copy)]
pub union socket_info_proto {
    pub pri_in: in_sockinfo,
    pub pri_tcp: tcp_sockinfo,
    /// `pri_un` and the other (unused) members, as raw bytes.
    pub raw: [u8; UN_SOCKINFO_SIZE],
}

/// `struct socket_info`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct socket_info {
    pub soi_stat: vinfo_stat,
    pub soi_so: u64,
    pub soi_pcb: u64,
    /// `SOCK_STREAM`, `SOCK_DGRAM`, ...
    pub soi_type: c_int,
    /// `IPPROTO_TCP`, `IPPROTO_UDP`, ...
    pub soi_protocol: c_int,
    /// `AF_INET`, `AF_INET6`, `AF_UNIX`, ...
    pub soi_family: c_int,
    pub soi_options: i16,
    pub soi_linger: i16,
    pub soi_state: i16,
    pub soi_qlen: i16,
    pub soi_incqlen: i16,
    pub soi_qlimit: i16,
    pub soi_timeo: i16,
    pub soi_error: u16,
    pub soi_oobmark: u32,
    pub soi_rcv: sockbuf_info,
    pub soi_snd: sockbuf_info,
    /// [`SOCKINFO_IN`], [`SOCKINFO_TCP`], [`SOCKINFO_UN`], ...
    pub soi_kind: c_int,
    pub rfu_1: u32,
    pub soi_proto: socket_info_proto,
}

/// `struct socket_fdinfo` — `PROC_PIDFDSOCKETINFO`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct socket_fdinfo {
    pub pfi: proc_fileinfo,
    pub psi: socket_info,
}

/// `struct pipe_info`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct pipe_info {
    /// `vst_size` is the number of bytes buffered in the pipe.
    pub pipe_stat: vinfo_stat,
    /// Kernel identity of this end.
    pub pipe_handle: u64,
    /// Kernel identity of the other end (0 once it is closed).
    pub pipe_peerhandle: u64,
    pub pipe_status: c_int,
    pub rfu_1: c_int,
}

/// `struct pipe_fdinfo` — `PROC_PIDFDPIPEINFO`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct pipe_fdinfo {
    pub pfi: proc_fileinfo,
    pub pipeinfo: pipe_info,
}

/// `MAXCOMLEN`.
pub const MAXCOMLEN: usize = 16;

/// `struct proc_bsdshortinfo` — `PROC_PIDT_SHORTBSDINFO`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct proc_bsdshortinfo {
    pub pbsi_pid: u32,
    pub pbsi_ppid: u32,
    pub pbsi_pgid: u32,
    /// `SIDL`, `SRUN`, `SSLEEP`, `SSTOP`, `SZOMB`.
    pub pbsi_status: u32,
    pub pbsi_comm: [c_char; MAXCOMLEN],
    pub pbsi_flags: u32,
    pub pbsi_uid: u32,
    pub pbsi_gid: u32,
    pub pbsi_ruid: u32,
    pub pbsi_rgid: u32,
    pub pbsi_svuid: u32,
    pub pbsi_svgid: u32,
    pub pbsi_rfu: u32,
}

/// The `TSI_S_*` TCP states of `tcp_sockinfo::tcpsi_state`
/// (`<sys/proc_info.h>`; the BSD `TCPS_*` numbering).
pub mod tsi_state {
    pub const CLOSED: i32 = 0;
    pub const LISTEN: i32 = 1;
    pub const SYN_SENT: i32 = 2;
    pub const SYN_RECEIVED: i32 = 3;
    pub const ESTABLISHED: i32 = 4;
    pub const CLOSE_WAIT: i32 = 5;
    pub const FIN_WAIT_1: i32 = 6;
    pub const CLOSING: i32 = 7;
    pub const LAST_ACK: i32 = 8;
    pub const FIN_WAIT_2: i32 = 9;
    pub const TIME_WAIT: i32 = 10;
}

// Size checks against the SDK's `sizeof` (macOS 26 SDK, arm64; identical on
// x86_64). A mismatch is a transcription error and must fail the build.
const _: () = assert!(std::mem::size_of::<proc_fileinfo>() == 24);
const _: () = assert!(std::mem::size_of::<vnode_fdinfowithpath>() == 1200);
const _: () = assert!(std::mem::size_of::<sockbuf_info>() == 24);
const _: () = assert!(std::mem::size_of::<in4in6_addr>() == 16);
const _: () = assert!(std::mem::size_of::<in_sockinfo>() == 80);
const _: () = assert!(std::mem::offset_of!(in_sockinfo, insi_faddr) == 32);
const _: () = assert!(std::mem::offset_of!(in_sockinfo, insi_laddr) == 48);
const _: () = assert!(std::mem::size_of::<tcp_sockinfo>() == 120);
const _: () = assert!(std::mem::offset_of!(tcp_sockinfo, tcpsi_state) == 80);
const _: () = assert!(std::mem::size_of::<socket_info>() == 768);
const _: () = assert!(std::mem::offset_of!(socket_info, soi_type) == 152);
const _: () = assert!(std::mem::offset_of!(socket_info, soi_rcv) == 184);
const _: () = assert!(std::mem::offset_of!(socket_info, soi_snd) == 208);
const _: () = assert!(std::mem::offset_of!(socket_info, soi_kind) == 232);
const _: () = assert!(std::mem::offset_of!(socket_info, soi_proto) == 240);
const _: () = assert!(std::mem::size_of::<socket_fdinfo>() == 792);
const _: () = assert!(std::mem::size_of::<pipe_info>() == 160);
const _: () = assert!(std::mem::size_of::<pipe_fdinfo>() == 184);
const _: () = assert!(std::mem::size_of::<proc_bsdshortinfo>() == 64);
const _: () = assert!(std::mem::size_of::<libc::proc_threadinfo>() == 112);
const _: () = assert!(std::mem::size_of::<libc::proc_taskallinfo>() == 232);
// `proc_pid_rusage` takes no buffer size: an undersized `rusage_info_v4`
// would let the kernel write past it, so its size is pinned too.
const _: () = assert!(std::mem::size_of::<libc::rusage_info_v4>() == 296);
const _: () = assert!(std::mem::offset_of!(libc::rusage_info_v4, ri_diskio_bytesread) == 144);
const _: () = assert!(std::mem::offset_of!(libc::rusage_info_v4, ri_logical_writes) == 232);
const _: () = assert!(std::mem::size_of::<libc::proc_fdinfo>() == 8);
const _: () = assert!(std::mem::size_of::<mach_timebase_info>() == 8);
