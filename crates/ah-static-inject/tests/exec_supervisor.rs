// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SBI-M4a proof: the external ptrace execve-supervisor catches a static
//! (LD_PRELOAD-immune) target's `execve` at syscall-entry and, per a pluggable
//! mock policy, either lets it proceed unchanged (`Local`) or substitutes a
//! different program image with the original argv forwarded (`Route`).
//!
//! Most fixtures are freestanding, statically-linked, `-nostdlib -no-pie`
//! binaries with NO PT_INTERP — the exact class LD_PRELOAD cannot touch — so
//! the only way to catch their exec is a syscall-level trap. The de-thread
//! regression additionally uses a normally linked pthread launcher because the
//! Nix environment intentionally does not ship static glibc archives.
//!
//! Like SBI-M2/M3, `ah` is the *parent* of the tracee (fork + `PTRACE_TRACEME`),
//! which is permitted even under `yama/ptrace_scope=1`. Legacy proof scenarios
//! retain their host gates; lifecycle regressions require ptrace and fail when
//! the environment cannot exercise their assertions.
//!
//! The scenarios:
//!   * `route_substitutes_exec` — policy returns `Route{substitute,…}`; the
//!     substitute runs with the original argv forwarded, ORIGINAL never runs,
//!     exit 0.
//!   * `local_lets_original_run` — policy returns `Local`; the ORIGINAL exec
//!     proceeds unchanged and its exit code propagates.
//!   * `multi_exec_is_recaught` — the routed substitute execs *again*; the
//!     tracer stays attached and the second exec is caught (proving robustness
//!     across execs).
//!   * `forked_child_exec_is_supervised` — the target forks a child which
//!     execs; the supervisor multiplexes both tasks, catches the child's exec,
//!     and neither deadlocks nor leaks.
//!   * `post_exec_fork_inherits_scratch_without_child_mmap` — after a successful
//!     exec, a seccomp-confined image forks a command child; routing succeeds
//!     without injecting `mmap` into the child's startup stop.
//!   * `permission_denied_surfaces_loud_error` — the loud classification
//!     contract used for the ACP fallback.

#![cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
// reason: host-gated integration test; eprintln! emits skip reasons and captured
// child output so the SBI-M4a supervise proof is visible under --nocapture.
#![allow(clippy::disallowed_methods)]

use ah_process_output::ReliableOutput;
use std::ffi::CString;
use std::fs;
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ah_static_inject::{ExecDecision, ExecEvent, ExecSupervisor, StaticInjectError};

// ---------------------------------------------------------------------------
// Fixtures (freestanding, static, no PT_INTERP). Kept in-test so the proof is
// self-contained and does not depend on the throwaway spike tree.
// ---------------------------------------------------------------------------

/// Common freestanding preamble: raw syscall stubs + a naked `_start` that
/// hands the entry stack pointer to `start_main` without clobbering %rsp.
#[cfg(target_arch = "x86_64")]
const PREAMBLE: &str = r#"
static long sys_write(long fd, const char *buf, long n){
  long r;
  __asm__ volatile("syscall":"=a"(r):"a"(1),"D"(fd),"S"(buf),"d"(n):"rcx","r11","memory");
  return r;
}
static long sys_execve(const char *p, char *const av[], char *const ev[]){
  long r;
  __asm__ volatile("syscall":"=a"(r):"a"(59),"D"(p),"S"(av),"d"(ev):"rcx","r11","memory");
  return r;
}
static long sys_fork(void){
  /* clone(SIGCHLD, 0, 0, 0, 0) == a plain fork. */
  long r;
  __asm__ volatile("syscall":"=a"(r):"a"(56),"D"(17),"S"(0),"d"(0):"rcx","r11","memory");
  return r;
}
static long sys_wait4(long pid,int*st,long opt){
  long r; register long r10 __asm__("r10")=0;
  __asm__ volatile("syscall":"=a"(r):"a"(61),"D"(pid),"S"(st),"d"(opt),"r"(r10):"rcx","r11","memory");
  return r;
}
static void sys_exit(int code){
  __asm__ volatile("syscall"::"a"(60),"D"((long)code));
  __builtin_unreachable();
}
static unsigned long slen(const char*s){unsigned long n=0;while(s[n])n++;return n;}
__attribute__((used,noreturn)) static void start_main(unsigned long*sp);
__asm__(".globl _start\n.type _start,@function\n_start:\n"
        "  xor %rbp,%rbp\n  mov %rsp,%rdi\n  and $-16,%rsp\n  call start_main\n");
"#;

/// aarch64 sibling of the freestanding preamble. Same symbols / `start_main`
/// contract, but raw syscalls go through `svc #0` with the nr in `x8` and args
/// in `x0..x5` (asm-generic numbers: write=64, execve=221, clone=220,
/// wait4=260, exit=93), and `_start` hands the entry stack pointer to
/// `start_main` in `x0` (AAPCS64 first arg) without clobbering `sp`.
#[cfg(target_arch = "aarch64")]
const PREAMBLE: &str = r#"
static long sys_write(long fd, const char *buf, long n){
  register long x8 __asm__("x8")=64;
  register long x0 __asm__("x0")=fd;
  register long x1 __asm__("x1")=(long)buf;
  register long x2 __asm__("x2")=n;
  __asm__ volatile("svc #0":"+r"(x0):"r"(x8),"r"(x1),"r"(x2):"memory");
  return x0;
}
static long sys_execve(const char *p, char *const av[], char *const ev[]){
  register long x8 __asm__("x8")=221;
  register long x0 __asm__("x0")=(long)p;
  register long x1 __asm__("x1")=(long)av;
  register long x2 __asm__("x2")=(long)ev;
  __asm__ volatile("svc #0":"+r"(x0):"r"(x8),"r"(x1),"r"(x2):"memory");
  return x0;
}
static long sys_fork(void){
  /* clone(SIGCHLD, 0, 0, 0, 0) == a plain fork. */
  register long x8 __asm__("x8")=220;
  register long x0 __asm__("x0")=17;
  register long x1 __asm__("x1")=0;
  register long x2 __asm__("x2")=0;
  register long x3 __asm__("x3")=0;
  register long x4 __asm__("x4")=0;
  __asm__ volatile("svc #0":"+r"(x0):"r"(x8),"r"(x1),"r"(x2),"r"(x3),"r"(x4):"memory");
  return x0;
}
static long sys_wait4(long pid,int*st,long opt){
  register long x8 __asm__("x8")=260;
  register long x0 __asm__("x0")=pid;
  register long x1 __asm__("x1")=(long)st;
  register long x2 __asm__("x2")=opt;
  register long x3 __asm__("x3")=0;
  __asm__ volatile("svc #0":"+r"(x0):"r"(x8),"r"(x1),"r"(x2),"r"(x3):"memory");
  return x0;
}
static void sys_exit(int code){
  register long x8 __asm__("x8")=93;
  register long x0 __asm__("x0")=(long)code;
  __asm__ volatile("svc #0"::"r"(x8),"r"(x0));
  __builtin_unreachable();
}
static unsigned long slen(const char*s){unsigned long n=0;while(s[n])n++;return n;}
__attribute__((used,noreturn)) static void start_main(unsigned long*sp);
__asm__(".globl _start\n.type _start,%function\n_start:\n"
        "  mov x0, sp\n  bl start_main\n");
"#;

/// `fake_agent`: stands in for grok. Raw-execs a shell tool (argv[1] is the
/// shell path) with the ORIGINAL command argv.
const FAKE_AGENT: &str = r#"
static void start_main(unsigned long*sp){
  long argc=(long)sp[0]; char**argv=(char**)&sp[1];
  char**envp=(char**)&sp[1+argc+1];
  const char b[]="[fake_agent] about to execve the shell tool\n";
  sys_write(2,b,sizeof(b)-1);
  if(argc<2){ const char e[]="[fake_agent] need shell path\n"; sys_write(2,e,sizeof(e)-1); sys_exit(2);}
  const char*shell=argv[1];
  static char a0[]="FAKESHELL"; static char a1[]="-c";
  static char a2[]="printf ORIGINAL > /tmp/sbi_orig_marker; echo ORIGINAL-COMMAND-RAN";
  char*shell_argv[]={a0,a1,a2,0};
  long r=sys_execve(shell,shell_argv,envp);
  const char em[]="[fake_agent] execve returned (failed, not substituted)\n";
  sys_write(2,em,sizeof(em)-1); (void)r; sys_exit(3);
}
"#;

/// `fake_shell`: the ORIGINAL program. Prints a distinctive marker + argv, then
/// exits with a fixed nonzero code (7) so the Local test can prove the ORIGINAL
/// exit code propagates through the supervisor.
const FAKE_SHELL: &str = r#"
static void start_main(unsigned long*sp){
  long argc=(long)sp[0]; char**argv=(char**)&sp[1];
  const char m[]="[fake_shell] ORIGINAL shell tool ran; argv:";
  sys_write(1,m,sizeof(m)-1);
  for(long i=0;i<argc;i++){sys_write(1," [",2);sys_write(1,argv[i],(long)slen(argv[i]));sys_write(1,"]",1);}
  sys_write(1,"\n",1); sys_exit(7);
}
"#;

/// `substitute`: stands in for `ah agent record --passthrough`. Prints a
/// distinctive marker + the forwarded argv, then exits 0.
const SUBSTITUTE: &str = r#"
static void start_main(unsigned long*sp){
  long argc=(long)sp[0]; char**argv=(char**)&sp[1];
  const char m[]="[substitute] SUBSTITUTE ran; forwarded argv:";
  sys_write(1,m,sizeof(m)-1);
  for(long i=0;i<argc;i++){sys_write(1," [",2);sys_write(1,argv[i],(long)slen(argv[i]));sys_write(1,"]",1);}
  sys_write(1,"\n",1); sys_exit(0);
}
"#;

/// `substitute_reexec`: like `substitute` but execs argv[1] again (a SECOND
/// exec) to prove the tracer stays attached across the rewritten exec. If
/// argv[1] is missing it exits 0.
const SUBSTITUTE_REEXEC: &str = r#"
static void start_main(unsigned long*sp){
  long argc=(long)sp[0]; char**argv=(char**)&sp[1];
  char**envp=(char**)&sp[1+argc+1];
  const char m[]="[substitute_reexec] ran; will re-exec argv[1]; argv:";
  sys_write(1,m,sizeof(m)-1);
  for(long i=0;i<argc;i++){sys_write(1," [",2);sys_write(1,argv[i],(long)slen(argv[i]));sys_write(1,"]",1);}
  sys_write(1,"\n",1);
  if(argc<2) sys_exit(0);
  static char n0[]="SECOND"; char*av[]={n0,0};
  sys_execve(argv[1],av,envp);
  const char e[]="[substitute_reexec] second execve failed\n"; sys_write(2,e,sizeof(e)-1);
  sys_exit(9);
}
"#;

/// `forker`: forks a child; the child execs argv[1] (a shell tool), the parent
/// waits for it and exits with the child's exit code. Exercises the multi-task
/// clone/fork path.
const FORKER: &str = r#"
static void start_main(unsigned long*sp){
  long argc=(long)sp[0]; char**argv=(char**)&sp[1];
  char**envp=(char**)&sp[1+argc+1];
  const char b[]="[forker] forking a child that will exec\n";
  sys_write(2,b,sizeof(b)-1);
  if(argc<2){ const char e[]="[forker] need tool path\n"; sys_write(2,e,sizeof(e)-1); sys_exit(2);}
  long pid=sys_fork();
  if(pid==0){
    static char c0[]="CHILD"; char*av[]={c0,0};
    sys_execve(argv[1],av,envp);
    const char e[]="[forker-child] execve failed\n"; sys_write(2,e,sizeof(e)-1); sys_exit(4);
  }
  int st=0; sys_wait4(pid,&st,0);
  const char d[]="[forker] child reaped\n"; sys_write(2,d,sizeof(d)-1);
  /* propagate the child's exit code (low 8 bits of the wait status >> 8). */
  int code=(st>>8)&0xff;
  sys_exit(code);
}
"#;

/// Executes argv[1] as a new image and forwards argv[2]. The extra exec is
/// essential: it proves the supervisor replaces scratch after an address-space
/// transition before the new image starts creating children.
const EXEC_ARG: &str = r#"
static void start_main(unsigned long*sp){
  long argc=(long)sp[0]; char**argv=(char**)&sp[1];
  char**envp=(char**)&sp[1+argc+1];
  if(argc<3){ const char e[]="[exec_arg] need image and tool paths\n"; sys_write(2,e,sizeof(e)-1); sys_exit(2);}
  static char a0[]="POSTEXEC-FORKER"; char*av[]={a0,argv[2],0};
  sys_execve(argv[1],av,envp);
  const char e[]="[exec_arg] execve failed\n"; sys_write(2,e,sizeof(e)-1); sys_exit(3);
}
"#;

/// Installs a seccomp filter that rejects mmap from this low-address static
/// image, then forks a child which execs argv[1]. Since this image starts after
/// `EXEC_ARG` successfully execs, the child route can only work when post-exec
/// scratch was allocated before seccomp and propagated to the fork child. The
/// instruction-pointer field comes from Linux's `seccomp_data` ABI:
/// <https://www.kernel.org/doc/html/latest/userspace-api/seccomp_filter.html>.
const MMAP_DENY_FORKER: &str = r#"
struct sock_filter { unsigned short code; unsigned char jt; unsigned char jf; unsigned int k; };
struct sock_fprog { unsigned short len; struct sock_filter *filter; };

#define PR_SET_NO_NEW_PRIVS 38
#define SECCOMP_SET_MODE_FILTER 1
#define SECCOMP_RET_ERRNO 0x00050000U
#define SECCOMP_RET_ALLOW 0x7fff0000U

#if defined(__x86_64__)
#define SYS_MMAP 9
static long sys_prctl_no_new_privs(void){
  long r; register long r10 __asm__("r10")=0; register long r8 __asm__("r8")=0;
  __asm__ volatile("syscall":"=a"(r):"a"(157),"D"(PR_SET_NO_NEW_PRIVS),"S"(1),"d"(0),"r"(r10),"r"(r8):"rcx","r11","memory");
  return r;
}
static long sys_seccomp_filter(struct sock_fprog *program){
  long r;
  __asm__ volatile("syscall":"=a"(r):"a"(317),"D"(SECCOMP_SET_MODE_FILTER),"S"(0),"d"(program):"rcx","r11","memory");
  return r;
}
static long sys_mmap_probe(void){
  long r; register long r10 __asm__("r10")=0x22; register long r8 __asm__("r8")=-1;
  register long r9 __asm__("r9")=0;
  __asm__ volatile("syscall":"=a"(r):"a"(SYS_MMAP),"D"(0),"S"(4096),"d"(3),"r"(r10),"r"(r8),"r"(r9):"rcx","r11","memory");
  return r;
}
#elif defined(__aarch64__)
#define SYS_MMAP 222
static long sys_prctl_no_new_privs(void){
  register long x8 __asm__("x8")=167; register long x0 __asm__("x0")=PR_SET_NO_NEW_PRIVS;
  register long x1 __asm__("x1")=1; register long x2 __asm__("x2")=0;
  register long x3 __asm__("x3")=0; register long x4 __asm__("x4")=0;
  __asm__ volatile("svc #0":"+r"(x0):"r"(x8),"r"(x1),"r"(x2),"r"(x3),"r"(x4):"memory");
  return x0;
}
static long sys_seccomp_filter(struct sock_fprog *program){
  register long x8 __asm__("x8")=277; register long x0 __asm__("x0")=SECCOMP_SET_MODE_FILTER;
  register long x1 __asm__("x1")=0; register long x2 __asm__("x2")=(long)program;
  __asm__ volatile("svc #0":"+r"(x0):"r"(x8),"r"(x1),"r"(x2):"memory");
  return x0;
}
static long sys_mmap_probe(void){
  register long x8 __asm__("x8")=SYS_MMAP; register long x0 __asm__("x0")=0;
  register long x1 __asm__("x1")=4096; register long x2 __asm__("x2")=3;
  register long x3 __asm__("x3")=0x22; register long x4 __asm__("x4")=-1;
  register long x5 __asm__("x5")=0;
  __asm__ volatile("svc #0":"+r"(x0):"r"(x8),"r"(x1),"r"(x2),"r"(x3),"r"(x4),"r"(x5):"memory");
  return x0;
}
#endif

static int deny_future_mmap(void){
  struct sock_filter filter[]={
    {0x20,0,0,0},
    {0x15,0,3,SYS_MMAP},
    /* seccomp_data.instruction_pointer high word: static fixture == zero. */
    {0x20,0,0,12},
    {0x15,0,1,0},
    {0x06,0,0,SECCOMP_RET_ERRNO|1},
    {0x06,0,0,SECCOMP_RET_ALLOW}
  };
  struct sock_fprog program={(unsigned short)(sizeof(filter)/sizeof(filter[0])),filter};
  if(sys_prctl_no_new_privs()<0) return -1;
  if(sys_seccomp_filter(&program)<0) return -2;
  return 0;
}

static void start_main(unsigned long*sp){
  long argc=(long)sp[0]; char**argv=(char**)&sp[1];
  char**envp=(char**)&sp[1+argc+1];
  if(argc<2){ const char e[]="[mmap_deny_forker] need tool path\n"; sys_write(2,e,sizeof(e)-1); sys_exit(2);}
  if(deny_future_mmap()!=0){ const char e[]="[mmap_deny_forker] seccomp failed\n"; sys_write(2,e,sizeof(e)-1); sys_exit(5);}
  if(sys_mmap_probe()!=-1){ const char e[]="[mmap_deny_forker] mmap negative control failed\n"; sys_write(2,e,sizeof(e)-1); sys_exit(7);}
  long pid=sys_fork();
  if(pid==0){
    static char c0[]="MMAP-DENIED-CHILD"; char*av[]={c0,0};
    sys_execve(argv[1],av,envp);
    const char e[]="[mmap_deny_forker-child] execve failed\n"; sys_write(2,e,sizeof(e)-1); sys_exit(6);
  }
  int st=0; sys_wait4(pid,&st,0);
  if((st&0x7f)!=0) sys_exit(128+(st&0x7f));
  sys_exit((st>>8)&0xff);
}
"#;

/// PIE substitute for the mmap-denial regression. Its high load address lets
/// the inherited seccomp filter distinguish legitimate post-route scratch
/// setup from forbidden injection in the low-address static forker image.
const DYNAMIC_SUBSTITUTE: &str = r#"
#include <string.h>
#include <unistd.h>
int main(int argc, char **argv) {
  static const char marker[]="[dynamic_substitute] SUBSTITUTE ran; argv0=MMAP-DENIED-CHILD\n";
  if (argc != 1 || strcmp(argv[0], "MMAP-DENIED-CHILD") != 0) return 8;
  return write(1,marker,sizeof(marker)-1)==(ssize_t)(sizeof(marker)-1)?0:7;
}
"#;

/// Denies `execve` with ENOSYS. On x86_64 this is a decisive entry/exit
/// classifier regression because the syscall's genuine exit value equals the
/// value historically used as the entry-stop heuristic.
const EXECVE_ENOSYS: &str = r#"
struct sock_filter { unsigned short code; unsigned char jt; unsigned char jf; unsigned int k; };
struct sock_fprog { unsigned short len; struct sock_filter *filter; };

#define PR_SET_NO_NEW_PRIVS 38
#define SECCOMP_SET_MODE_FILTER 1
#define SECCOMP_RET_ERRNO 0x00050000U
#define SECCOMP_RET_ALLOW 0x7fff0000U
#define ENOSYS_VALUE 38

#if defined(__x86_64__)
#define EXECVE_NR 59
static long sys_prctl_no_new_privs(void){
  long r; register long r10 __asm__("r10")=0; register long r8 __asm__("r8")=0;
  __asm__ volatile("syscall":"=a"(r):"a"(157),"D"(PR_SET_NO_NEW_PRIVS),"S"(1),"d"(0),"r"(r10),"r"(r8):"rcx","r11","memory");
  return r;
}
static long sys_seccomp_filter(struct sock_fprog *program){
  long r;
  __asm__ volatile("syscall":"=a"(r):"a"(317),"D"(SECCOMP_SET_MODE_FILTER),"S"(0),"d"(program):"rcx","r11","memory");
  return r;
}
#elif defined(__aarch64__)
#define EXECVE_NR 221
static long sys_prctl_no_new_privs(void){
  register long x8 __asm__("x8")=167; register long x0 __asm__("x0")=PR_SET_NO_NEW_PRIVS;
  register long x1 __asm__("x1")=1; register long x2 __asm__("x2")=0;
  register long x3 __asm__("x3")=0; register long x4 __asm__("x4")=0;
  __asm__ volatile("svc #0":"+r"(x0):"r"(x8),"r"(x1),"r"(x2),"r"(x3),"r"(x4):"memory");
  return x0;
}
static long sys_seccomp_filter(struct sock_fprog *program){
  register long x8 __asm__("x8")=277; register long x0 __asm__("x0")=SECCOMP_SET_MODE_FILTER;
  register long x1 __asm__("x1")=0; register long x2 __asm__("x2")=(long)program;
  __asm__ volatile("svc #0":"+r"(x0):"r"(x8),"r"(x1),"r"(x2):"memory");
  return x0;
}
#endif

static int deny_execve_with_enosys(void){
  struct sock_filter filter[]={
    {0x20,0,0,0},
    {0x15,0,1,EXECVE_NR},
    {0x06,0,0,SECCOMP_RET_ERRNO|ENOSYS_VALUE},
    {0x06,0,0,SECCOMP_RET_ALLOW}
  };
  struct sock_fprog program={(unsigned short)(sizeof(filter)/sizeof(filter[0])),filter};
  if(sys_prctl_no_new_privs()<0) return -1;
  if(sys_seccomp_filter(&program)<0) return -2;
  return 0;
}

static void start_main(unsigned long*sp){
  long argc=(long)sp[0]; char**argv=(char**)&sp[1];
  char**envp=(char**)&sp[1+argc+1];
  if(argc<2) sys_exit(2);
  if(deny_execve_with_enosys()!=0) sys_exit(3);
  static char a0[]="DENIED-EXEC"; char*av[]={a0,0};
  long result=sys_execve(argv[1],av,envp);
  if(result!=-ENOSYS_VALUE) sys_exit(4);
  const char marker[]="[execve_enosys] denied routed exec returned once\n";
  sys_write(1,marker,sizeof(marker)-1);
  sys_exit(0);
}
"#;

/// A pthread process whose non-leader worker execs a tool. Linux de-threads the
/// process during that exec, removing the original leader and sibling task
/// between ptrace stops. This is the reduced form of Grok's multi-threaded
/// native-TUI command execution.
const THREADED_EXECER: &str = r#"
#include <pthread.h>
#include <unistd.h>

static void *exec_worker(void *opaque) {
  char *program = (char *)opaque;
  char *argv[] = { "THREAD-EXEC", 0 };
  execv(program, argv);
  _exit(91);
}

int main(int argc, char **argv) {
  if (argc < 2) return 90;
  pthread_t worker;
  if (pthread_create(&worker, 0, exec_worker, argv[1]) != 0) return 92;
  if (pthread_join(worker, 0) != 0) return 93;
  return 94;
}
"#;

fn ptrace_scope() -> i32 {
    fs::read_to_string("/proc/sys/kernel/yama/ptrace_scope")
        .ok()
        .and_then(|s| s.trim().parse::<i32>().ok())
        .unwrap_or(0)
}

/// Build one freestanding static fixture from `PREAMBLE + body`. Returns its
/// path, or `None` (with a printed skip reason) if `cc` is unavailable.
fn build_fixture(dir: &Path, name: &str, body: &str) -> Option<PathBuf> {
    let src = dir.join(format!("{name}.c"));
    let bin = dir.join(name);
    let mut full = String::from("/* SPDX-License-Identifier: AGPL-3.0-only */\n");
    full.push_str(PREAMBLE);
    full.push_str(body);
    fs::write(&src, full).expect("write fixture source");

    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".to_string());
    let out = Command::new(&cc)
        .args([
            "-static",
            "-nostdlib",
            "-no-pie",
            "-fno-stack-protector",
            "-O0",
            "-o",
        ])
        .arg(&bin)
        .arg(&src)
        .reliable_output();
    let log = unique_test_log(&format!("{name}-fixture-build"));
    match out {
        Ok(o) if o.status.success() => {
            fs::write(
                &log,
                format!(
                    "command={cc} -static -nostdlib -no-pie -fno-stack-protector -O0 -o {} {}\nstatus={}\n\n--- stdout ---\n{}\n\n--- stderr ---\n{}\n",
                    bin.display(),
                    src.display(),
                    o.status,
                    String::from_utf8_lossy(&o.stdout),
                    String::from_utf8_lossy(&o.stderr)
                ),
            )
            .expect("write static fixture build log");
            Some(bin)
        }
        Ok(o) => {
            fs::write(
                &log,
                format!(
                    "command={cc} -static -nostdlib -no-pie -fno-stack-protector -O0 -o {} {}\nstatus={}\n\n--- stdout ---\n{}\n\n--- stderr ---\n{}\n",
                    bin.display(),
                    src.display(),
                    o.status,
                    String::from_utf8_lossy(&o.stdout),
                    String::from_utf8_lossy(&o.stderr)
                ),
            )
            .expect("write failed static fixture build log");
            eprintln!(
                "SKIP: could not build fixture {name} with {cc}; log={} size={} bytes",
                log.display(),
                fs::metadata(&log).map(|metadata| metadata.len()).unwrap_or(0)
            );
            None
        }
        Err(e) => {
            fs::write(&log, format!("command={cc}\nerror={e}\n"))
                .expect("write unavailable compiler log");
            eprintln!(
                "SKIP: C compiler {cc} not runnable; log={} size={} bytes",
                log.display(),
                fs::metadata(&log).map(|metadata| metadata.len()).unwrap_or(0)
            );
            None
        }
    }
}

fn unique_test_log(name: &str) -> PathBuf {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock should be after epoch")
        .as_nanos();
    let dir =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/ah-static-inject");
    fs::create_dir_all(&dir).expect("create ah-static-inject test log directory");
    dir.join(format!("{name}-{}-{timestamp}.log", std::process::id()))
}

fn build_threaded_exec_fixture(dir: &Path) -> PathBuf {
    let src = dir.join("threaded_execer.c");
    let bin = dir.join("threaded_execer");
    fs::write(&src, THREADED_EXECER).expect("write threaded exec fixture source");

    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".to_string());
    let output = Command::new(&cc)
        .args(["-pthread", "-O0", "-o"])
        .arg(&bin)
        .arg(&src)
        .reliable_output()
        .expect("run C compiler for threaded exec fixture");
    let log = unique_test_log("threaded-exec-fixture-build");
    fs::write(
        &log,
        format!(
            "command={cc} -pthread -O0 -o {} {}\nstatus={}\n\n--- stdout ---\n{}\n\n--- stderr ---\n{}\n",
            bin.display(),
            src.display(),
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
    )
    .expect("write threaded exec fixture build log");
    assert!(
        output.status.success(),
        "failed to build threaded exec fixture; log={} size={} bytes",
        log.display(),
        fs::metadata(&log).map(|metadata| metadata.len()).unwrap_or(0)
    );
    bin
}

fn build_dynamic_substitute_fixture(dir: &Path) -> PathBuf {
    let src = dir.join("dynamic_substitute.c");
    let bin = dir.join("dynamic_substitute");
    fs::write(&src, DYNAMIC_SUBSTITUTE).expect("write dynamic substitute fixture source");

    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".to_string());
    let output = Command::new(&cc)
        .args(["-fPIE", "-pie", "-O0", "-o"])
        .arg(&bin)
        .arg(&src)
        .reliable_output()
        .expect("run C compiler for dynamic substitute fixture");
    let log = unique_test_log("dynamic-substitute-fixture-build");
    fs::write(
        &log,
        format!(
            "command={cc} -fPIE -pie -O0 -o {} {}\nstatus={}\n\n--- stdout ---\n{}\n\n--- stderr ---\n{}\n",
            bin.display(),
            src.display(),
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
    )
    .expect("write dynamic substitute fixture build log");
    assert!(
        output.status.success(),
        "failed to build PIE substitute fixture; log={} size={} bytes",
        log.display(),
        fs::metadata(&log).map(|metadata| metadata.len()).unwrap_or(0)
    );
    bin
}

fn assert_no_pt_interp(bin: &Path) {
    if let Ok(out) = Command::new("readelf").arg("-l").arg(bin).reliable_output() {
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            !text.contains("INTERP") && !text.to_lowercase().contains("interpreter"),
            "fixture unexpectedly has a PT_INTERP (dynamic):\n{text}"
        );
    }
}

/// pipe() helper returning owned fds.
fn make_pipe() -> (OwnedFd, OwnedFd) {
    let mut fds = [0i32; 2];
    let rc = unsafe { libc::pipe(fds.as_mut_ptr()) };
    assert_eq!(rc, 0, "pipe() failed");
    unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) }
}

/// Spawn `target argv…` under the supervisor with fd 1 (stdout) redirected into
/// a pipe, drive it with `policy`, and return `(exit_code, routes,
/// exec_thread_records_pruned, captured stdout, recorded events)`. Returns
/// `None` if ptrace is denied (skip signal).
fn supervise_capture(
    target: &Path,
    argv: &[&str],
    mut policy: impl FnMut(&ExecEvent, &Arc<Mutex<Vec<ExecEvent>>>) -> ExecDecision,
) -> Option<(i32, u32, u32, String, Vec<ExecEvent>)> {
    let (read_fd, write_fd) = make_pipe();

    let cargv: Vec<CString> = argv.iter().map(|s| CString::new(*s).unwrap()).collect();
    let envp: Vec<CString> = Vec::new();

    // Redirect the child's fd 1 (stdout) into the pipe so we capture the
    // ORIGINAL/SUBSTITUTE markers. spawn_suspended only dups over fd 2, so we
    // instead spawn with a small wrapper: reuse the M2 spawn with stderr_fd =
    // None and dup fd 1 in-process is impossible post-fork; so we capture fd 2
    // markers by having fixtures write markers to fd 1. To capture fd 1 we set
    // the pipe write end as the child's fd 1 via a pre-exec: not exposed by the
    // M2 API. Simpler: point the fixtures' markers at fd 2 as well? They use
    // fd 1. Instead we dup the write end onto our own fd 1 is wrong.
    //
    // Pragmatic approach: temporarily connect the pipe write end to the child by
    // having spawn_suspended redirect fd 2, and capture only markers written to
    // fd 2. But ORIGINAL/SUBSTITUTE write to fd 1. So: run the target with fd 1
    // → pipe by dup2 in THIS process before spawn (the child inherits fd table
    // across fork+execve), saving/restoring our own fd 1.
    let saved_stdout = unsafe { libc::dup(1) };
    assert!(saved_stdout >= 0, "dup(1) failed");
    let rc = unsafe { libc::dup2(write_fd.as_raw_fd(), 1) };
    assert!(rc >= 0, "dup2 onto fd 1 failed");

    let events: Arc<Mutex<Vec<ExecEvent>>> = Arc::new(Mutex::new(Vec::new()));

    let result = (|| -> Result<(i32, u32, u32), StaticInjectError> {
        let mut sup = ExecSupervisor::spawn(target, &cargv, &envp)?;
        let ev = events.clone();
        let out = sup.run(&mut |e: &ExecEvent| {
            ev.lock().unwrap().push(e.clone());
            policy(e, &ev)
        })?;
        Ok((
            out.exit_code,
            out.routes_applied,
            out.exec_thread_records_pruned,
        ))
    })();

    // Restore our own stdout and close the child's write end so the read side
    // sees EOF.
    unsafe {
        libc::dup2(saved_stdout, 1);
        libc::close(saved_stdout);
    }
    drop(write_fd);

    let mut captured = String::new();
    {
        let mut f = fs::File::from(read_fd);
        let _ = f.read_to_string(&mut captured);
    }

    match result {
        Ok((code, routes, exec_thread_records_pruned)) => {
            let recorded = std::mem::take(&mut *events.lock().unwrap());
            eprintln!("captured child stdout:\n{captured}");
            Some((code, routes, exec_thread_records_pruned, captured, recorded))
        }
        Err(e) if e.is_permission_denied() => {
            eprintln!("SKIP: ptrace supervise denied on this host: {e}");
            None
        }
        Err(e) => panic!("supervise failed: {e}"),
    }
}

fn skip_if_no_ptrace() -> bool {
    if ptrace_scope() >= 2 {
        eprintln!(
            "SKIP: kernel.yama.ptrace_scope = {} (admin-only); the supervise proof \
             requires <= 1 (host-gated path).",
            ptrace_scope()
        );
        return true;
    }
    false
}

fn require_ptrace() {
    assert!(
        ptrace_scope() < 2,
        "kernel.yama.ptrace_scope={} prevents the required ptrace regression",
        ptrace_scope()
    );
}

// ---------------------------------------------------------------------------
// Route: the substitute runs with the original argv forwarded; ORIGINAL never
// runs; exit 0.
// ---------------------------------------------------------------------------
#[test]
fn route_substitutes_exec() {
    if skip_if_no_ptrace() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let (agent, shell, subst) = match (
        build_fixture(dir.path(), "fake_agent", FAKE_AGENT),
        build_fixture(dir.path(), "fake_shell", FAKE_SHELL),
        build_fixture(dir.path(), "substitute", SUBSTITUTE),
    ) {
        (Some(a), Some(s), Some(sub)) => (a, s, sub),
        _ => return,
    };
    assert_no_pt_interp(&agent);

    let _ = fs::remove_file("/tmp/sbi_orig_marker");
    let subst_path = fs::canonicalize(&subst).unwrap();

    let subst_for_policy = subst_path.clone();
    let out = supervise_capture(
        &agent,
        &[agent.to_str().unwrap(), shell.to_str().unwrap()],
        move |e, _| {
            // Route any exec whose original argv looks like the shell tool.
            ExecDecision::Route {
                program: subst_for_policy.clone(),
                // Forward the ORIGINAL argv (what grok wanted to run) so the
                // substitute (== ah agent record --passthrough) sees it.
                argv: e.argv.clone(),
            }
        },
    );
    let (code, routes, _exec_thread_records_pruned, captured, events) = match out {
        Some(v) => v,
        None => return, // skipped (permission)
    };

    assert!(routes >= 1, "expected at least one Route to be applied");
    assert!(
        !events.is_empty(),
        "policy never saw an exec event (supervisor missed the execve)"
    );
    assert!(
        captured.contains("[substitute] SUBSTITUTE ran"),
        "substitute did not run; captured: {captured:?}"
    );
    assert!(
        !captured.contains("[fake_shell] ORIGINAL"),
        "ORIGINAL shell tool ran despite Route; captured: {captured:?}"
    );
    // The forwarded argv (original shell argv) must be visible to the substitute.
    assert!(
        captured.contains("[FAKESHELL]") && captured.contains("[-c]"),
        "original argv not forwarded to substitute; captured: {captured:?}"
    );
    assert_eq!(code, 0, "substitute did not exit 0 (got {code})");
    assert!(
        !Path::new("/tmp/sbi_orig_marker").exists(),
        "ORIGINAL command side effect ran despite Route"
    );
}

// ---------------------------------------------------------------------------
// Local: the original exec proceeds unchanged; ORIGINAL runs; exit code (7)
// propagated.
// ---------------------------------------------------------------------------
#[test]
fn local_lets_original_run() {
    if skip_if_no_ptrace() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let (agent, shell) = match (
        build_fixture(dir.path(), "fake_agent", FAKE_AGENT),
        build_fixture(dir.path(), "fake_shell", FAKE_SHELL),
    ) {
        (Some(a), Some(s)) => (a, s),
        _ => return,
    };

    let out = supervise_capture(
        &agent,
        &[agent.to_str().unwrap(), shell.to_str().unwrap()],
        |_e, _| ExecDecision::Local,
    );
    let (code, routes, _exec_thread_records_pruned, captured, events) = match out {
        Some(v) => v,
        None => return,
    };

    assert_eq!(routes, 0, "no Route should have been applied");
    assert!(!events.is_empty(), "policy never saw the exec");
    assert!(
        captured.contains("[fake_shell] ORIGINAL shell tool ran"),
        "ORIGINAL did not run under Local; captured: {captured:?}"
    );
    assert!(
        !captured.contains("[substitute]"),
        "substitute ran despite Local; captured: {captured:?}"
    );
    assert_eq!(
        code, 7,
        "ORIGINAL exit code (7) not propagated (got {code})"
    );
}

// ---------------------------------------------------------------------------
// Multi-exec robustness: the routed substitute execs AGAIN; the tracer stays
// attached and the second exec is caught too.
// ---------------------------------------------------------------------------
#[test]
fn multi_exec_is_recaught() {
    if skip_if_no_ptrace() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let (agent, shell, subst_reexec, second) = match (
        build_fixture(dir.path(), "fake_agent", FAKE_AGENT),
        build_fixture(dir.path(), "fake_shell", FAKE_SHELL),
        build_fixture(dir.path(), "substitute_reexec", SUBSTITUTE_REEXEC),
        build_fixture(dir.path(), "substitute", SUBSTITUTE),
    ) {
        (Some(a), Some(s), Some(r), Some(sec)) => (a, s, r, sec),
        _ => return,
    };
    let reexec_path = fs::canonicalize(&subst_reexec).unwrap();
    let second_path = fs::canonicalize(&second).unwrap();

    // First exec (fake_agent → shell) routes to substitute_reexec with the
    // path of `second` as argv[1]; substitute_reexec then execs `second`. The
    // supervisor must catch BOTH execs.
    let reexec_for_policy = reexec_path.clone();
    let second_for_policy = second_path.clone();
    let out = supervise_capture(
        &agent,
        &[agent.to_str().unwrap(), shell.to_str().unwrap()],
        move |e, _| {
            // If this is the agent's exec of the shell, route to the re-execing
            // substitute (handing it `second` to exec). Otherwise leave it.
            if e.argv.first().map(|s| s.as_str()) == Some("FAKESHELL") {
                ExecDecision::Route {
                    program: reexec_for_policy.clone(),
                    argv: vec![
                        reexec_for_policy.to_string_lossy().into_owned(),
                        second_for_policy.to_string_lossy().into_owned(),
                    ],
                }
            } else {
                // The substitute_reexec's own second exec of `second`: let it
                // proceed (Local) — but seeing it at all proves re-catch.
                ExecDecision::Local
            }
        },
    );
    let (code, routes, _exec_thread_records_pruned, captured, events) = match out {
        Some(v) => v,
        None => return,
    };

    assert!(
        events.len() >= 2,
        "expected the supervisor to catch >=2 execs (agent's + substitute's re-exec); saw {}: {:?}",
        events.len(),
        events.iter().map(|e| &e.argv).collect::<Vec<_>>()
    );
    assert_eq!(routes, 1, "exactly one Route (the first exec)");
    assert!(
        captured.contains("[substitute_reexec] ran"),
        "the re-execing substitute did not run; captured: {captured:?}"
    );
    assert!(
        captured.contains("[substitute] SUBSTITUTE ran"),
        "the second exec's image did not run; captured: {captured:?}"
    );
    // The second exec was caught as an event with argv0 "SECOND".
    assert!(
        events.iter().any(|e| e.argv.first().map(|s| s.as_str()) == Some("SECOND")),
        "the substitute's SECOND exec was not re-caught; events: {:?}",
        events.iter().map(|e| &e.argv).collect::<Vec<_>>()
    );
    assert_eq!(code, 0, "final image did not exit 0 (got {code})");
}

// ---------------------------------------------------------------------------
// clone/fork child: the target forks a child which execs; the supervisor must
// multiplex both tasks, catch the child's exec, and not deadlock/leak.
// ---------------------------------------------------------------------------
#[test]
fn forked_child_exec_is_supervised() {
    if skip_if_no_ptrace() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let (forker, shell, subst) = match (
        build_fixture(dir.path(), "forker", FORKER),
        build_fixture(dir.path(), "fake_shell", FAKE_SHELL),
        build_fixture(dir.path(), "substitute", SUBSTITUTE),
    ) {
        (Some(f), Some(s), Some(sub)) => (f, s, sub),
        _ => return,
    };
    let subst_path = fs::canonicalize(&subst).unwrap();

    let subst_for_policy = subst_path.clone();
    let out = supervise_capture(
        &forker,
        &[forker.to_str().unwrap(), shell.to_str().unwrap()],
        move |e, _| {
            // Route the forked child's exec of the shell to the substitute.
            ExecDecision::Route {
                program: subst_for_policy.clone(),
                argv: e.argv.clone(),
            }
        },
    );
    let (code, routes, _exec_thread_records_pruned, captured, events) = match out {
        Some(v) => v,
        None => return,
    };

    // The forked child performed the exec (argv0 "CHILD"); the supervisor must
    // have caught it and routed it.
    assert!(
        events.iter().any(|e| e.argv.first().map(|s| s.as_str()) == Some("CHILD")),
        "the forked child's exec was not caught (supervisor missed the clone/fork \
         task); events: {:?}",
        events.iter().map(|e| &e.argv).collect::<Vec<_>>()
    );
    assert!(routes >= 1, "the child's exec should have been routed");
    assert!(
        captured.contains("[substitute] SUBSTITUTE ran"),
        "substitute (in the forked child) did not run; captured: {captured:?}"
    );
    assert!(
        !captured.contains("[fake_shell] ORIGINAL"),
        "ORIGINAL ran in the forked child despite Route; captured: {captured:?}"
    );
    // The forker propagates the child's exit code; the substitute exits 0.
    assert_eq!(
        code, 0,
        "forker did not exit with the child's code 0 (got {code})"
    );
}

// ---------------------------------------------------------------------------
// Post-exec child scratch: a new image may create threads immediately. Scratch
// must exist before that startup and be inherited, never injected at a child's
// initial stop.
// ---------------------------------------------------------------------------
#[test]
fn post_exec_fork_inherits_scratch_without_child_mmap() {
    require_ptrace();
    let log = unique_test_log("post-exec-fork-inherited-scratch");
    fs::write(&log, "test started\n").expect("create post-exec scratch test log");

    let dir = tempfile::tempdir().expect("tempdir");
    let launcher = build_fixture(dir.path(), "exec_arg", EXEC_ARG).expect("build exec launcher");
    let forker = build_fixture(dir.path(), "mmap_deny_forker", MMAP_DENY_FORKER)
        .expect("build mmap-denying forker");
    let original =
        build_fixture(dir.path(), "fake_shell", FAKE_SHELL).expect("build original fixture");
    let substitute = build_dynamic_substitute_fixture(dir.path());
    let substitute = fs::canonicalize(substitute).expect("canonicalize substitute fixture");

    let routed_program = substitute.clone();
    let supervised = catch_unwind(AssertUnwindSafe(|| {
        supervise_capture(
            &launcher,
            &[
                launcher.to_str().unwrap(),
                forker.to_str().unwrap(),
                original.to_str().unwrap(),
            ],
            move |event, _| {
                if event.argv.first().map(String::as_str) == Some("MMAP-DENIED-CHILD") {
                    ExecDecision::Route {
                        program: routed_program.clone(),
                        argv: event.argv.clone(),
                    }
                } else {
                    ExecDecision::Local
                }
            },
        )
    }));

    let panic_message = supervised.as_ref().err().map(|payload| {
        payload
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| payload.downcast_ref::<&str>().map(|message| (*message).to_owned()))
            .unwrap_or_else(|| "non-string panic payload".to_owned())
    });
    let successful = supervised.as_ref().ok().and_then(|result| result.as_ref());
    fs::write(
        &log,
        format!(
            "panic={panic_message:?}\noutcome={successful:#?}\nseccomp=deny-mmap-from-static-image-after-first-exec\n"
        ),
    )
    .expect("write post-exec scratch test log");

    let out = supervised.unwrap_or_else(|_| {
        panic!(
            "supervisor failed after the fixture denied child mmap injection; log={} size={} bytes",
            log.display(),
            fs::metadata(&log).map(|metadata| metadata.len()).unwrap_or(0)
        )
    });
    let (code, routes, exec_thread_records_pruned, captured, events) =
        out.expect("ptrace supervisor is required for this regression");

    fs::write(
        &log,
        format!(
            "exit_code={code}\nroutes={routes}\nexec_thread_records_pruned={exec_thread_records_pruned}\nevents={events:#?}\nseccomp=deny-mmap-from-static-image-after-first-exec\n\n--- captured stdout ---\n{captured}\n"
        ),
    )
    .expect("write complete post-exec scratch test log");

    assert_eq!(
        code,
        0,
        "routed child must exit successfully; log={}",
        log.display()
    );
    assert_eq!(
        routes,
        1,
        "only the confined child's exec should be routed; log={}",
        log.display()
    );
    assert_eq!(
        exec_thread_records_pruned,
        0,
        "fork routing should not prune thread records; log={}",
        log.display()
    );
    assert_eq!(
        events.len(),
        2,
        "launcher and child exec must both be observed; log={}",
        log.display()
    );
    assert_eq!(
        events[0].argv.first().map(String::as_str),
        Some("POSTEXEC-FORKER"),
        "the address-space transition must precede the confined child; log={}",
        log.display()
    );
    assert_eq!(
        events[1].argv.first().map(String::as_str),
        Some("MMAP-DENIED-CHILD"),
        "the confined child exec was not observed; log={}",
        log.display()
    );
    assert!(
        captured.contains("[dynamic_substitute] SUBSTITUTE ran; argv0=MMAP-DENIED-CHILD"),
        "the confined child was not routed with its exact argv; log={}",
        log.display()
    );
    assert!(
        !captured.contains("[fake_shell] ORIGINAL"),
        "the original executable escaped routing; log={}",
        log.display()
    );
}

// ---------------------------------------------------------------------------
// Failed exec classification: a real -ENOSYS result is an exit stop on both
// architectures, not a second entry stop. Routed scratch ownership must be
// released there without re-running policy or mutating the failed call again.
// ---------------------------------------------------------------------------
#[test]
fn seccomp_enosys_failed_exec_is_not_reclassified_as_entry() {
    require_ptrace();
    let log = unique_test_log("seccomp-enosys-failed-exec-classification");
    fs::write(&log, "test started\n").expect("create failed-exec classification log");

    let dir = tempfile::tempdir().expect("tempdir");
    let denied = build_fixture(dir.path(), "execve_enosys", EXECVE_ENOSYS)
        .unwrap_or_else(|| panic!("build ENOSYS fixture; log={}", log.display()));
    let original = build_fixture(dir.path(), "fake_shell", FAKE_SHELL)
        .unwrap_or_else(|| panic!("build denied exec target; log={}", log.display()));
    let routed_program = fs::canonicalize(&original).expect("canonicalize denied exec target");

    let supervised = catch_unwind(AssertUnwindSafe(|| {
        supervise_capture(
            &denied,
            &[denied.to_str().unwrap(), original.to_str().unwrap()],
            move |event, _| ExecDecision::Route {
                program: routed_program.clone(),
                argv: event.argv.clone(),
            },
        )
    }));
    let panic_message = supervised.as_ref().err().map(|payload| {
        payload
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| payload.downcast_ref::<&str>().map(|message| (*message).to_owned()))
            .unwrap_or_else(|| "non-string panic payload".to_owned())
    });
    let successful = supervised.as_ref().ok().and_then(|result| result.as_ref());
    fs::write(
        &log,
        format!(
            "panic={panic_message:?}\noutcome={successful:#?}\nseccomp=execve-returns-enosys\n"
        ),
    )
    .expect("write failed-exec classification outcome");

    let out = supervised.unwrap_or_else(|_| {
        panic!(
            "supervisor misclassified the failed routed exec; log={} size={} bytes",
            log.display(),
            fs::metadata(&log).map(|metadata| metadata.len()).unwrap_or(0)
        )
    });
    let (code, routes, exec_thread_records_pruned, captured, events) =
        out.expect("ptrace supervisor is required for this regression");
    fs::write(
        &log,
        format!(
            "exit_code={code}\nroutes={routes}\nexec_thread_records_pruned={exec_thread_records_pruned}\nevents={events:#?}\nseccomp=execve-returns-enosys\n\n--- captured stdout ---\n{captured}\n"
        ),
    )
    .expect("write complete failed-exec classification log");

    assert_eq!(
        code,
        0,
        "denied exec did not return ENOSYS to its caller; log={}",
        log.display()
    );
    assert_eq!(
        routes,
        1,
        "failed exec route was applied more than once; log={}",
        log.display()
    );
    assert_eq!(
        exec_thread_records_pruned,
        0,
        "single-threaded failed exec pruned task records; log={}",
        log.display()
    );
    assert_eq!(
        events.len(),
        1,
        "failed exec exit was reclassified as entry; log={}",
        log.display()
    );
    assert_eq!(
        events[0].argv.first().map(String::as_str),
        Some("DENIED-EXEC"),
        "policy did not observe the exact denied argv; log={}",
        log.display()
    );
    assert!(
        captured.contains("[execve_enosys] denied routed exec returned once"),
        "failed exec did not resume its original caller exactly once; log={}",
        log.display()
    );
}

// ---------------------------------------------------------------------------
// Non-leader thread exec: Linux de-threads the process and can remove a sibling
// between its ptrace stop and the supervisor's register/continue operation.
// ---------------------------------------------------------------------------
#[test]
fn non_leader_thread_exec_survives_dethread_races() {
    require_ptrace();
    let dir = tempfile::tempdir().expect("tempdir");
    let threaded = build_threaded_exec_fixture(dir.path());
    let substitute =
        build_fixture(dir.path(), "substitute", SUBSTITUTE).expect("build substitute fixture");
    let substitute = fs::canonicalize(substitute).expect("canonicalize substitute fixture");

    let routed_program = substitute.clone();
    let out = supervise_capture(
        &threaded,
        &[threaded.to_str().unwrap(), substitute.to_str().unwrap()],
        move |event, _| ExecDecision::Route {
            program: routed_program.clone(),
            argv: event.argv.clone(),
        },
    );
    let (code, routes, exec_thread_records_pruned, captured, events) =
        out.expect("ptrace supervisor should be available");
    let log = unique_test_log("non-leader-thread-exec");
    fs::write(
        &log,
        format!(
            "exit_code={code}\nroutes={routes}\nexec_thread_records_pruned={exec_thread_records_pruned}\nevents={events:#?}\n\n--- captured stdout ---\n{captured}\n"
        ),
    )
    .expect("write non-leader thread exec log");

    assert_eq!(
        code,
        0,
        "routed non-leader exec must propagate the substitute's success; log={} size={} bytes",
        log.display(),
        fs::metadata(&log).map(|metadata| metadata.len()).unwrap_or(0)
    );
    assert_eq!(
        routes,
        1,
        "the worker exec must be routed exactly once; log={}",
        log.display()
    );
    assert_eq!(
        exec_thread_records_pruned,
        1,
        "the worker exec must prune exactly one obsolete thread record; log={}",
        log.display()
    );
    assert!(
        events
            .iter()
            .any(|event| event.argv.first().map(String::as_str) == Some("THREAD-EXEC")),
        "the worker thread's exec was not observed; log={}",
        log.display()
    );
    assert!(
        captured.contains("[substitute] SUBSTITUTE ran"),
        "the routed substitute did not run; log={}",
        log.display()
    );
}

#[test]
fn policy_unwind_reaps_entire_traced_tree_without_blocking() {
    require_ptrace();
    let dir = tempfile::tempdir().expect("tempdir");
    let forker = build_fixture(dir.path(), "forker", FORKER).expect("build forker fixture");
    let original =
        build_fixture(dir.path(), "fake_shell", FAKE_SHELL).expect("build shell fixture");
    let forker = fs::canonicalize(forker).expect("canonicalize forker fixture");
    let original = fs::canonicalize(original).expect("canonicalize shell fixture");
    let argv = [
        CString::new(forker.to_str().unwrap()).unwrap(),
        CString::new(original.to_str().unwrap()).unwrap(),
    ];
    let mut supervisor =
        ExecSupervisor::spawn(&forker, &argv, &[]).expect("spawn forked tracee tree");
    let root_pid = supervisor.root_pid();
    let exec_pid = Arc::new(Mutex::new(None));
    let policy_exec_pid = Arc::clone(&exec_pid);

    let unwind = catch_unwind(AssertUnwindSafe(|| {
        let _ = supervisor.run(&mut |event: &ExecEvent| {
            *policy_exec_pid.lock().unwrap() = Some(event.pid);
            panic!("intentional policy unwind for teardown regression");
        });
    }));
    assert!(unwind.is_err(), "policy callback should have unwound");
    let child_pid = exec_pid
        .lock()
        .unwrap()
        .expect("forked child exec should reach the policy callback");

    let started = Instant::now();
    drop(supervisor);
    let drop_elapsed = started.elapsed();
    let root_path = PathBuf::from(format!("/proc/{root_pid}"));
    let child_path = PathBuf::from(format!("/proc/{child_pid}"));
    let root_existed_after_drop = root_path.exists();
    let child_existed_after_drop = child_path.exists();

    // A killed fork descendant may briefly be an orphan zombie after its
    // immediate parent is reaped. PID 1 owns that final reap, so require
    // bounded convergence rather than pretending it is synchronous with Drop.
    let reap_deadline = Instant::now() + Duration::from_secs(1);
    while (root_path.exists() || child_path.exists()) && Instant::now() < reap_deadline {
        std::thread::sleep(Duration::from_millis(1));
    }
    let total_elapsed = started.elapsed();
    let root_exists = root_path.exists();
    let child_exists = child_path.exists();
    let log = unique_test_log("policy-unwind-teardown");
    fs::write(
        &log,
        format!(
            "root_pid={root_pid}\nchild_pid={child_pid}\ndrop_elapsed={drop_elapsed:?}\ntotal_elapsed={total_elapsed:?}\nroot_existed_after_drop={root_existed_after_drop}\nchild_existed_after_drop={child_existed_after_drop}\nroot_exists={root_exists}\nchild_exists={child_exists}\n"
        ),
    )
    .expect("write policy unwind teardown log");

    assert!(
        drop_elapsed < Duration::from_secs(3),
        "traced-tree cleanup exceeded its hard bound; log={}",
        log.display()
    );
    assert!(
        !root_exists && !child_exists,
        "traced processes survived supervisor teardown; log={}",
        log.display()
    );
}

// ---------------------------------------------------------------------------
// Permission-denied: the loud classification contract used for the ACP
// fallback (reuses the M2 negative-test pattern).
// ---------------------------------------------------------------------------
#[test]
fn permission_denied_surfaces_loud_error() {
    let err = StaticInjectError::PermissionDenied {
        context: "ptrace PTRACE_SETOPTIONS".into(),
        errno: 1,
        detail: "Operation not permitted".into(),
    };
    assert!(err.is_permission_denied());
    let msg = format!("{err}");
    assert!(
        msg.contains("DENIED") && msg.contains("fall back to ACP"),
        "loud permission error must instruct ACP fallback; got: {msg}"
    );

    let other = StaticInjectError::ExecStopMissing("child exited".into());
    assert!(!other.is_permission_denied());
}
