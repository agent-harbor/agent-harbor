---
title: Stackable Hooks Coordination ABI
status: Approved
last_updated: 2026-12-02
---

<!-- cspell:words dlsym dladdr linkonce interposer interposers replacee NODELETE NOLOAD Bsymbolic vDSO pclose ptid ctid getspecific setspecific LINKMAP -->

# Stackable Hooks Coordination ABI (version 1)

> **Status:** Approved, 2026-12-02, by the operator, Zahary Karadjov
> (proposed 2026-12-01; § 3a revised to per-participant busy depths before
> approval).
>
> This document pins the registry layouts that the `stackable-hooks` crate has
> shipped since v0.6.16, the "today" behaviour. Changes that version 1
> requires and that no build ships yet are marked **new**. Each **new** item
> changes `crates/stackable-hooks`; until it is implemented, today's crate does
> not conform to version 1 in that respect.

## Summary

Several libraries can hook the same C library functions in one process:

- Agent Harbor's command-trace shim and its AgentHarborFS interpose shim;
- a library from another project, such as a build tool's filesystem monitor
  that is preloaded into the commands it runs.

If each library interposes on its own, the loader chains them in load order.
Each library's internal calls then run the other libraries' hooks, the "real"
function may resolve to another library's hook, and the process can recurse
until its stack overflows. `crates/stackable-hooks/DESIGN.md` records these
failures for two copies of one library.

`stackable-hooks` avoids this with a shared registry: for each hooked function,
one canonical list of hook nodes, which every participating library registers
into. A dispatcher runs the list in priority order and then calls the real
function once.

Until now the registry has been an internal detail of the Rust crate. This
document makes it an ABI. A library **not** built from the Rust crate, for
example one written in Nim, can take part by implementing what is written here.

### Scope

- **Covered:** Linux with glibc (`LD_PRELOAD`), and macOS (`DYLD_INSERT_LIBRARIES`
  with `__DATA,__interpose`).
- **Not covered by version 1:** Windows (Detours,
  `crates/stackable-hooks/src/detours_windows.rs`). See "Open questions".
- **Internal to one library:** the copy election between two copies of **one**
  library (DESIGN.md "macOS: several copies of one library", and "Linux",
  items 2–3). A participant with a different install name or file is never a
  copy of another.
- **Outside the registry:** these symbols, which `exec_trampolines.rs` exports
  directly: `execl`, `execle`, `execlp`, `system`, `popen`, `pclose`,
  `wordexp`, `_IO_popen` and `__libc_system`. In version 1, a participant
  **must not** define them.

## Terms

| Term              | Meaning                                                                                                                                                          |
| ----------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Participant       | A shared library that registers hooks through this ABI. It must be preloaded **by absolute path**, or loaded with `dlopen` by absolute path.                     |
| Identity          | A participant's file name on Linux. Its install name (`LC_ID_DYLIB`) file name on macOS. Two loaded participants with one identity are **copies** of each other. |
| `F`               | A hooked C library function, named by its C symbol.                                                                                                              |
| Registry of `F`   | The `Shared_F` instance that all participants use (§ 1).                                                                                                         |
| Dispatcher of `F` | The code the loader routes calls of `F` to (§ 3).                                                                                                                |

## 1. The registry of a hooked function

Every participant that hooks `F` defines a data symbol named `__STACKABLE_SHARED_F`,
with default visibility and external linkage, laid out in C as:

```c
typedef struct Node_F Node_F;
struct Node_F {
    Node_F  *next;      /* next node; NULL ends the list */
    R      (*hook)(Node_F *self, /* F's parameters, § 2 */ ...);
    int32_t  priority;  /* lower runs first */
};                      /* padded to pointer alignment by the C compiler */

typedef struct {
    pthread_mutex_t lock;  /* serialises writers; PTHREAD_MUTEX_INITIALIZER */
    Node_F         *head;  /* first node, or NULL */
    void           *real;  /* cached address of the real F, or NULL */
} Shared_F;
```

**The canonical instance.** A participant finds the registry with
`dlsym(RTLD_DEFAULT, "__STACKABLE_SHARED_F")`. If that returns `NULL`, it uses its
own. All participants therefore share the instance of the first object, in
global search order, that defines the symbol.

**Registering a node.** A participant registers each hook as one `Node_F`.
It does this from a load-time constructor. Registration:

1. Take `lock`.
2. If `head` is `NULL`, or `node->priority <= head->priority`: set
   `node->next = head`, then publish `node` as `head`.
3. Otherwise walk from `head` while `current->next` is not `NULL` and
   `current->next->priority < node->priority`. Then set
   `node->next = current->next`, and publish `node` as `current->next`.
4. Release `lock`.

The list runs in ascending priority. Among equal priorities, a node registered
later runs **before** the ones already there.

The following priorities are reserved:

| Priority    | Reserved for                                                                             |
| ----------- | ---------------------------------------------------------------------------------------- |
| `0`         | the default                                                                              |
| `1000`      | the propagation hooks (§ 5)                                                              |
| `INT32_MAX` | the pass-through stub nodes that every Agent Harbor participant registers on Linux (§ 6) |

**Publication (new).** Dispatchers walk the list without taking `lock`.

- **Today:** both the store that links a node and the loads that walk the list
  are plain memory accesses. A node registered while another thread
  dispatches (a participant loaded with `dlopen` into a running process) can
  be seen before its `next` field is.
- **Version 1:** the linking store is a **release** store. Every load of `head`
  and `next` on a walk is an **acquire** load. This is the rule the propagation
  registry already follows (§ 5).

Nodes are never removed, and never modified once linked.

**Lifetime (new).** A participant that registers anything must stay mapped for
the life of the process. A preloaded library is never unloaded.

- **Today:** `DESIGN.md` says a participant loaded with `dlopen` reopens itself
  with `RTLD_NOLOAD | RTLD_NODELETE` before it registers anything, but no code
  does this. A `dlclose` of such a participant leaves dangling nodes.
- **Version 1:** every participant does this before its first registration.

**The real function.** `real` caches the address of the real `F` (§ 4). A
participant that finds it `NULL` resolves it, and stores the address with a
release store. It never stores the address of any participant's definition.

## 2. Hook prototypes

A node's `hook` is called with the C calling convention, as
`R hook(Node_F *self, P1, …, Pn)`. `R` and `P1…Pn` are `F`'s return and
parameter types from the platform's C headers. Every participant that hooks
`F` uses the same prototype, because nodes from different participants share
one list.

A variadic `F` takes the fixed prototype below instead:

| `F`                  | Fixed prototype (after `Node_F *self`)                                                      | Note                                                                      |
| -------------------- | ------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------- |
| `open`, `open64`     | `const char *path, int flags, int mode`                                                     | `mode_t` is promoted to `int` through `...`                               |
| `openat`, `openat64` | `int dirfd, const char *path, int flags, int mode`                                          | as above                                                                  |
| `fcntl`              | `int fd, int cmd, unsigned long arg`                                                        | the argument is an `int` or a pointer, and `int` would truncate a pointer |
| `clone` (Linux)      | `int (*fn)(void *), void *stack, int flags, void *arg, pid_t *ptid, void *tls, pid_t *ctid` | glibc's full argument list                                                |

A variadic function that version 1 does not list cannot be hooked through this
ABI.

**macOS on arm64** passes variadic arguments on the stack. Both directions
therefore use assembly shims:

- **Entry:** the Rust crate's `__stackable_variadic_dispatch_F` loads the
  argument from `[sp]` before it branches to the dispatcher.
- **Exit:** a call of the real `F` passes the argument back as a stack
  variadic, through `__stackable_call_macos_variadic_{open,openat,fcntl}`.

A foreign participant does the same in both directions.

## 3. Dispatch and the chain

The loader routes each call of `F` to exactly one dispatcher. § 6 says which
one, per platform. The dispatcher:

1. **macOS only:** if its library is an inactive copy (DESIGN.md "Several
   copies"), it calls the real `F`, resolved and cached privately rather than
   in the registry, and returns.
2. Gets the canonical registry.
3. Calls the real `F` and returns if any of these holds:
   - its library's hooks are not yet enabled;
   - the current thread is inside a hook of **its** library (its re-entry
     guard, below);
   - `head` is `NULL`.
4. Otherwise it raises its re-entry guard, calls `head->hook(head, args…)`,
   lowers the guard, and returns the hook's result.

**Continuing the chain.** A hook continues the chain by calling
`self->next->hook(self->next, args…)`, or the real `F` when `self->next` is
`NULL`. A hook may return without continuing, and may change the arguments it
passes on. If the continuing library's hooks are disabled, the continuation
skips the rest of the chain and calls the real `F`.

**Enabling.** Each library has its own "enabled" flag, which its constructor
sets. The flag that counts is the **dispatching** library's. On Linux that is
the first-loaded participant, whose constructor typically runs last among the
preloads. Hooked calls made during the other participants' constructors
therefore bypass the chain. That is today's behaviour, and version 1 keeps it.

**Re-entry guard.** Each participant keeps its own per-thread hook depth:

- the dispatcher raises its library's depth around the chain;
- a hook that continues the chain lowers its library's depth by one for the
  length of that call, so the rest of the chain runs.

Two consequences follow, and every participant must handle them:

- **A participant protects its own hooks.** Its internal calls of a hooked
  function, made from inside its hook, reach a dispatcher like any other call.
  They skip the chain only when the dispatching library's guard is up at that
  moment. That depends on which library dispatched and on where in the chain
  the call was made. So each participant checks its own per-thread guard at
  the top of each of its hooks.
- **A participant sees other participants' internal calls.** A filesystem
  monitor's hooks will observe, for example, the command-trace shim opening
  its daemon's socket. Version 1 has no cross-library "inside a hook" flag.
  The monitor tells such calls apart by their target, through the variable in
  "Interaction with build-tool monitors".

**Failures.** A hook must not unwind across the C boundary. Agent Harbor's
release builds use `panic = "abort"`, so a failing Agent Harbor hook ends the
process. Its source has a `catch_unwind` fallback to the real function, but
that runs only in unwinding builds.

## 3a. The participant-busy depth (new)

A monitor must tell a participant's **own** work from the calls that the
participant **forwards** for the code it hooks. Checking whether "the
immediate caller is that participant's image" does not work: a hook forwards
the application's `write` from inside the participant's image. A stack walk
on every call costs too much.

The end state is a monitor that participates through this ABI and runs above
the other participants in the chain. Until then, version 1 gives **each participant its own** per-thread
depth, which it raises around its own work and lowers to zero across each
forward. While a participant's depth is non-zero, the thread is doing that
participant's own work. A monitor reads the depths of exactly the
participants it trusts, so a depth answers "is _this_ participant busy", not
only "is some participant busy".

**The depth (one per participant).** Every participant exports a data
symbol named `__STACKABLE_BUSY`, laid out as:

```c
typedef struct {
    pthread_once_t once;  /* PTHREAD_ONCE_INIT */
    pthread_key_t  key;   /* created once; the value is a uintptr_t depth */
} StackableBusy;
```

- **Each participant has its own instance and its own key.** Unlike the
  registries (§ 1, § 5), there is **no canonical instance**: a participant
  never looks this symbol up with `dlsym(RTLD_DEFAULT, …)`, and never raises
  another participant's depth.
- **A participant reaches its own instance without interposition.** On
  Linux, a reference from a library to its own exported symbol can bind to
  an earlier-loaded definition of the same name. So a participant accesses
  its instance through a non-interposable path: a hidden alias of the same
  storage, a symbol bound locally (`-Bsymbolic` for this symbol only, or
  protected visibility), or a pointer it captures at initialisation from its
  own handle (`dlsym` on `dlopen(<its own path>, RTLD_NOLOAD)`, as in § 7).
  On macOS, the two-level namespace already binds a participant to its own
  definition.
- **The depth** of the current thread is
  `(uintptr_t) pthread_getspecific(busy->key)`, after
  `pthread_once(&busy->once, create_key)` has created the key, with no
  destructor. A participant runs that `pthread_once` in its first
  constructor, before it raises its depth anywhere (see "For monitors" for
  a monitor that gets there first).
- **Why not a plain exported thread-local variable:** on macOS, `dlsym` of a
  thread-local returns its descriptor, not an address. A key behind a plain
  data symbol reads the same way on both platforms.
- **Copies of one library** each have their own instance. Each raises only
  its own. A monitor that trusts a library's path trusts every loaded copy
  of that file.

**Where a participant raises the depth by one,** and lowers it again on
every exit path:

- around each hook's own work, from entry until it forwards or returns;
- around its constructors and destructors;
- for the whole life of each thread it starts for itself;
- around any other code of its own that runs on an application thread.

**Forwarding (`call_next`, `call_real`, or a direct call that forwards).**
The participant saves the depth, sets it to **zero**, makes the call, and
restores the saved depth on return. The forwarded call is the application's
call, even when the participant changed its arguments.

- **What the stackable-hooks crate does:** its `call_next!` and `call_real!`
  macros do this, where they already adjust the re-entry guard (§ 3).
- **Direct forwards:** a hook that forwards by calling the function directly
  wraps that call the same way.
- **The exec case:** a successful `exec*` does not return, so it is forwarded
  at depth zero. A `vfork` child therefore never leaves its parent's thread
  with a raised depth.

**Rewrites.** When a hook replaces the application's call with a different
one, such as an `exec` of Agent Harbor's command relay instead of the target,
the replacement is still the application's call. The files it names that
belong to the participant are listed as `client` paths in the blessing below.

**Nesting.** The depth counts levels. Three things can stack on one thread:

- a participant's own call reaching another participant's hook;
- a participant's hook reached from its own work;
- a constructor that calls a hooked function.

Each raises and lowers it once. Only a forward sets it to zero.

**Signals.** An application signal handler can run while a participant is
busy. Its calls are the application's, so **every participant that raises
a depth** hooks `sigaction` and `signal` and installs each application handler
behind a wrapper of its own. The participants' `sigaction` hooks run in chain
order, so the wrappers nest, and each one zeroes only its own participant's
depth. Each wrapper:

1. saves the depth;
2. sets the depth to zero;
3. calls the handler;
4. restores the depth.

- **Handlers installed before the participant loaded** are wrapped by its
  constructor.
- **What the wrapper may do:** it calls only `pthread_getspecific` and
  `pthread_setspecific`, which glibc and libSystem implement without locks or
  allocation once the key and the thread's slot exist. A participant touches
  the slot in each thread it hooks before it raises the depth there.
- **`SIG_DFL` and `SIG_IGN`** are not wrapped.
- **Reading back:** `sigaction`'s old-action output reports the application's
  handler, not the wrapper.

**What the depth cannot cover.** The loader maps a participant and the
libraries it needs (`libgcc_s`, for example) before any of the participant's
code runs. A monitor attributes those loads through the participant's paths
in the blessing ("Interaction with build-tool monitors") and those
libraries' `DT_NEEDED` (Linux) or `LC_LOAD_DYLIB` (macOS) dependencies, not
through the depth.

**For monitors.** A monitor reads the depth of each participant it trusts,
and only those. For Agent Harbor's participants, those are the `client`
images of the blessing ("Interaction with build-tool monitors"). For each
such image, the monitor:

1. opens a handle with `dlopen(<path>, RTLD_NOLOAD)`;
2. looks up `__STACKABLE_BUSY` with `dlsym(handle, …)`, and confirms with
   `dladdr` that the instance it found is defined **in that image**
   (`dli_fname`, compared after `realpath`). A lookup through a handle
   searches the image and then its load-time dependencies, so for an image
   that exports no instance (older than version 1) it can return a
   dependency's, possibly another participant's. When the instance is not
   the image's own, the client is treated as having no depth (below);
3. makes sure the key exists before reading it: it calls
   `pthread_once(&busy->once, routine)` with a routine of its own that
   creates **that instance's** key (`pthread_key_create(&busy->key, NULL)`;
   `pthread_once` passes its routine no argument, so the monitor needs one
   routine per instance). A participant creates its own key the same way in
   its first constructor, before it raises its depth, so whichever side runs
   first creates the key exactly once. Nobody reads `busy->key` before the
   `pthread_once` on that instance has returned: a key not yet created could
   alias another library's;
4. caches the instance's address and key.

**A client loaded later.** An image loaded with `dlopen` after the monitor
initialised is found neither at initialisation nor in a loader callback
(`dl_iterate_phdr` callers and dyld's add-image callback run under the
loader lock, where `dlopen` is not allowed). The monitor resolves such a
client lazily, on the first hooked call after the image appears, by the
steps above. Until then, the client's work counts as the application's.
That is conservative (nothing of the application's is hidden), but it costs
the attribution the blessing exists for.

On each hooked call, it reads those keys' values with `pthread_getspecific`,
which is one call per trusted image. An event raised while a trusted
participant's depth is non-zero is that participant's own work. Every other
event is the application's, including an event raised while an untrusted
participant is busy: what such a participant does is attributed to the
application, which is the conservative side for a monitor that records the
application's inputs. A trusted image that exports no `__STACKABLE_BUSY`
(older than version 1) has no depth to read, and the monitor treats its
calls as the application's. This is the same refusal § 7 makes.

## 4. Resolving the real function

The real `F` is the first definition of `F`, in the loader's search order,
that belongs to no participant.

**Linux:**

- **One participant loaded:** `dlsym(RTLD_NEXT, "F")` from it.
- **Several participants loaded:**
  - Skip every object that defines `__STACKABLE_SHARED_F`, and take the first
    definition loaded after the **last** of them. To find it, walk glibc's
    link map: `dladdr1` with `RTLD_DL_LINKMAP`, then `dlsym` on each later
    object's `dlopen(RTLD_NOLOAD)` handle (DESIGN.md "Linux", item 2).
  - The number of participants is counted **once**, in a constructor, as the
    objects that export `__STACKABLE_PROPAGATION_REGISTRY` (§ 5). The main
    program and the vDSO are excluded. A participant loaded later with
    `dlopen` is not counted.
- **When `real` is resolved:** the participant whose registry is the canonical
  one resolves `real` in the constructor that registers its first hook of `F`,
  because glibc's loader lock makes a first-call resolution deadlock-prone
  (DESIGN.md "Linux", item 2).
- **A function the C library lacks** stays unresolved. Its first call aborts
  the process, except where a hook checks for the function first and answers
  `ENOSYS`: `execveat`, `pidfd_spawn` and `pidfd_spawnp` do.

**macOS:**

- **Today:** a participant that is alone among its copies scans the images for
  `_F` and skips its own image's trampolines. With copies, it follows the
  `__interpose` tuples back through **copies of itself only**.
  - When an **earlier participant of another identity** interposes `F`, the
    walk stops at that participant's dispatcher and treats it as the real
    function. A scan can stop at another image's interposer too.
- **Version 1 (new):** walk back through **every** participant's tuple. A
  participant is any `MH_DYLIB` image that has a non-empty `__interpose`
  section and exports `__STACKABLE_PROPAGATION_REGISTRY`. Start from the
  participant's own tuple. While the replacee lies in a participant, replace
  it with that participant's tuple's replacee for `F`. The first address
  outside every participant is the real `F`. Without this rule, a second
  participant's dispatcher is called as "real" and runs the chain again.

## 5. The propagation registry

A participant that wants itself preloaded into child processes registers its
path in one process-wide list. Every participant exports a data symbol named
`__STACKABLE_PROPAGATION_REGISTRY`, with default visibility, even if it never
links a node. Exporting it is what counts the participant as one (§ 4).

```c
typedef struct PropagationNode PropagationNode;
struct PropagationNode {
    PropagationNode *next;
    const char      *library_path;  /* dladdr's dli_fname; never freed */
    _Atomic bool     enabled;       /* one byte */
};
typedef struct {
    pthread_mutex_t            lock;  /* serialises writers */
    _Atomic(PropagationNode *) head;  /* same layout as PropagationNode * */
} PropagationRegistry;
```

**The list:**

- The canonical instance is the one `dlsym(RTLD_DEFAULT, …)` returns.
- A participant's node is private to it and **must not** be exported. An
  exported node is interposed: a second copy links the first copy's node to
  itself, and every walk loops (DESIGN.md "Propagation Registry").
- **Writers** take `lock`, skip a node already in the list, set `node->next` to
  the head, and publish the node with a release store to `head`.
- **Readers** load `head` with acquire, walk without the lock, and stop after
  64 nodes.
- An inactive copy (macOS) links no node.

**The propagation hooks** run at priority `1000`:

- **On both platforms:** `execve`, `execv`, `execvp`, `posix_spawn`,
  `posix_spawnp`.
- **On Linux also:** `execvpe`, `execveat`, `fexecve`, `pidfd_spawn`,
  `pidfd_spawnp`.

**The child's preload variable:**

- **Some node enabled:** the child keeps every existing entry of its preload
  variable, unchanged and in order. Each enabled path is appended unless an
  entry names it already (`specs/Command-Execution-Tracing.md`, "Runtime
  Modes").
- **No node enabled:** the hooks **strip every registered path**, enabled or
  not, from the child's preload variable. A foreign participant that links a
  disabled node is therefore removed from the children of a process in which
  nothing propagates.
- **Rule for foreign participants:** one that does its own propagation links
  **no** node. It still exports the registry symbol.
- **Leave marker:** a child marked to leave the session loses every registered
  path, unless the process is armed (`AH_CMDTRACE_DISABLE_AUTO_PROPAGATION`;
  `specs/Command-Execution-Tracing.md` § 8).
- **Armed processes:** in an armed process the environment is rebuilt through
  `latched_env`. Pinned variable groups are restored, `LD_AUDIT` is dropped, and
  an exec the rebuild cannot allocate for is refused with `ENOMEM`. These are
  Agent Harbor's own rules. A foreign participant's exec hooks must leave
  those variables alone.

**`vfork` children.** An `exec*` hook can run in the child of a `vfork`, which
shares its parent's memory. There a hook allocates nothing from the heap, takes
no lock, and makes only async-signal-safe calls. This applies to every
participant's exec hooks. Today, the stripping path above allocates; it is a
known gap (DESIGN.md "`vfork` Considerations").

## 6. Platform specifics

### Linux (glibc)

For each hooked `F`, a participant exports these symbols with default
visibility:

| Symbol                                                              | Meaning                                                                          |
| ------------------------------------------------------------------- | -------------------------------------------------------------------------------- |
| `F`                                                                 | its definition of `F`; it calls `__stackable_dispatch_F`                         |
| `__STACKABLE_SHARED_F`                                              | its registry instance (§ 1)                                                      |
| `__stackable_dispatch_F(args…)`                                     | the dispatcher (§ 3)                                                             |
| `__stackable_get_shared_F(void) → Shared_F *`                       | the canonical registry                                                           |
| `__stackable_call_real_F(Shared_F *, args…)`                        | resolves `real` if it is `NULL` (§ 4), then calls it                             |
| `__stackable_call_next_F(Node_F *self, args…)`                      | runs `self->next`, or `head` when `self` is `NULL`, or the real `F` past the end |
| `__stackable_register_dynamic_F(int32_t priority, hook) → Node_F *` | allocates a node and registers it (§ 1)                                          |

**Which participant's helper runs is not guaranteed.**

- ELF interposition binds a call that goes through the PLT or GOT to the
  **first** loaded definition.
- A participant's calls to its own helpers may be inlined, or bound locally.
  Agent Harbor's release builds use thin LTO with one codegen unit.

So every participant's helpers must behave **identically**, and the only state
they share is the registries, reached through `dlsym`.

**What a foreign participant must not do:** link with `-Bsymbolic`, give these
symbols hidden or protected visibility, or rely on semantic interposition
being off. Any of these makes its first-bound definitions unreachable to the
others.

**Stub hooks.** Every Agent Harbor participant registers a pass-through stub
node at `INT32_MAX` on each of: `getpid`, `fork`, `clone`, `write`, `writev`,
`dup`, `dup2`, `dup3`, `close`, `fcntl`, `sendmsg`, `wait`, `waitpid`, `wait4`,
`waitid`, `exit`, `_exit`. It therefore exports `F` and the registry for each
of them.

**The later-copy rule** (DESIGN.md "Linux", item 3). A participant that finds,
on the first call of its `F` while several participants are counted, that an
object **earlier** in the link map defines `__STACKABLE_SHARED_F`, passes every
call of its own `F` straight to the real `F`. It caches that decision
privately. A call reaching a later participant's `F` was bound there as some
earlier participant's "real" function, and that participant's dispatcher has
already run the chain.

### macOS

**Interposing.** Each participant that hooks `F` places one
`{replacement, replacee}` tuple in `__DATA,__interpose`. The replacement is
its dispatcher, or its variadic entry shim (§ 2). dyld chains the tuples in
load order:

- every image's calls reach the participant loaded **last**;
- each participant's own calls reach an earlier one.

**Shared state.** Every dispatcher runs the same canonical registry. The
registries (§ 1, § 5) are shared through `dlsym(RTLD_DEFAULT, …)`.

**Exported symbols.** A participant exports `__STACKABLE_SHARED_F`,
`__stackable_dispatch_F`, `__stackable_get_shared_F` and
`__stackable_call_real_F`. On arm64 it also exports the variadic shims of § 2.
It does **not**:

- export `__stackable_call_next_F`;
- define `__stackable_register_dynamic_F`;
- define `F` itself.

dyld's two-level namespace binds each participant to its own helpers. So
"register through another participant's `register_dynamic`" is a Linux-only
option.

## 7. Versions (new)

Every participant exports a read-only 32-bit unsigned integer named
`__STACKABLE_ABI_VERSION`, with default visibility. Its value is the version of
this document that the participant implements: `1`.

**The check.** From its first constructor, before it registers any node or
propagation entry, a participant checks every **other** loaded participant
whose identity differs from its own. Copies of itself are the copy election's
concern. To find them, it:

1. enumerates the objects that export `__STACKABLE_PROPAGATION_REGISTRY`
   (`dl_iterate_phdr` on Linux; dyld's image list on macOS);
2. reads each one's `__STACKABLE_ABI_VERSION` through that object's own handle:
   `dlsym` on its `dlopen(path, RTLD_NOLOAD)` handle. It never uses
   `RTLD_DEFAULT`, which would return the first definition only.

If every other participant reports its own version, it proceeds. If any
reports another version, **or none** (an Agent Harbor build from before
version 1, whose behaviour is not pinned), it **refuses**.

**A refusing participant:**

- registers no node and links no propagation node;
- **forwards** each call of its definitions to the next definition in load
  order: its own tuple's replacee on macOS, `dlsym(RTLD_NEXT)` on Linux. It
  never calls the real function directly, so a refusal never takes the other
  participants' hooks out of the path, even when the refusing participant is
  the dispatcher every call reaches;
- writes one line to standard error, naming its path, its version and the
  other participant's path and version;
- reports the refusal to its own host through its own channel. A monitor can,
  for example, fail the action it watches. No exported query function is
  defined, because on Linux one would be interposed to the first loaded
  participant's.

**When the version changes:** with any change to a layout, a symbol name or a
rule in §§ 1–6. A participant implements exactly one version.

## 8. Conformance suite (new)

**Contents.** `tests/stackable-hooks-conformance` holds:

- a test program;
- two reference participants built from the Rust crate: `ref-a`, and `ref-v2`,
  which reports version `2`.

**Running it.** `just test-stackable-hooks-conformance <library>` runs every
check against a library under test (`LUT`). With no argument, it runs against
a second identity of `ref-a`.

**What the `LUT` hooks.** Through this ABI, it hooks `write`, `open`, `openat`,
`fcntl`, `close`, `execve` and `posix_spawn`, with the priorities and behaviour
that the `STACKABLE_CONFORMANCE_*` variables set.

**Platforms.** Linux (glibc, x86_64 and aarch64), and macOS (arm64).

**Load orders.** Each check runs three times: with the `LUT` loaded before
`ref-a`, loaded after it, and loaded with `dlopen`. The suite prints one line
per check per load order.

| Check                     | Passes when                                                                                                                                                                                         |
| ------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| C1 one registry           | `ref-a` and the `LUT` use the same `Shared_F` for each function in the set                                                                                                                          |
| C2 order                  | with priorities −1, 0, 0 and 1 interleaved across the two libraries, each hook runs exactly once per call, in § 1's order                                                                           |
| C3 chain across libraries | a `LUT` hook's continuation reaches `ref-a`'s next node, and the reverse                                                                                                                            |
| C4 real once              | the real function runs exactly once per call, and `real` names neither participant (on macOS this fails today, § 4)                                                                                 |
| C5 own re-entry           | a hook that calls its own function internally neither recurses nor observes its own call                                                                                                            |
| C6 foreign re-entry       | `ref-a`'s internal call from its hook reaches the `LUT`'s hook at most once, and never recurses (§ 3)                                                                                               |
| C7 lifetime               | a `LUT` loaded with `dlopen` stays mapped after `dlclose`, and its nodes stay valid (fails today, § 1)                                                                                              |
| C8 propagation            | a child started with `execve` or `posix_spawn` loads each enabled participant exactly once, with the parent's other preload entries kept in order; a participant that links no node is not stripped |
| C9 vfork child            | `vfork` followed by `execve`, with both participants' exec hooks, completes and propagates, under an allocator that aborts if called in the child                                                   |
| C10 threads               | eight threads calling the set while a `LUT` is loaded with `dlopen`: no lost node and no crash, and each hook runs once per call after it is linked                                                 |
| C11 version               | `ref-v2` beside `ref-a`, in both orders: `ref-v2` refuses (one diagnostic line, none of its hooks runs) and `ref-a`'s hooks still run once per call                                                 |

| C12 busy depth | the `LUT` reads `ref-a`'s own depth (through `ref-a`'s handle, § 3a "For monitors") in its hooks, and `ref-a`'s depth stays zero while the `LUT` itself is busy. While `ref-a` is doing its own work (a hook's internal `open`, its constructor's `getenv`, a thread it starts), the `LUT` sees a non-zero depth. When `ref-a` forwards the application's `write` or `open`, including a rewritten `execve`, it sees zero. An application signal handler that runs while `ref-a` is busy sees zero, and after the handler returns `ref-a`'s depth is what it was. `vfork` + `execve` leaves the parent's depth at zero |

**Expected results today.** C4 (macOS), C7, C11 and C12 fail on today's crate. C10
may fail on aarch64. Each check fails on a participant that breaks the rule it
names.

## Interaction with build-tool monitors

A build tool's filesystem monitor that participates through this ABI sees the
calls Agent Harbor's shims make from inside their hooks (§ 3). Agent Harbor
names its own daemon endpoint and libraries to such a monitor through one
environment variable, which the monitor reads in its own namespace.

In every sandbox and session it starts, Agent Harbor sets:

`REPRO_MONITOR_BLESSED_DAEMON=endpoint=unix:<absolute socket path>;client=<absolute library path>[;client=…]`

- The endpoint is the command-trace socket (`AH_CMDTRACE_SOCKET`).
- There is one `client` entry for each library Agent Harbor preloads.
- Agent Harbor guarantees that these paths contain neither `;` nor `=`.

The variable's grammar and the monitor's checks belong to the monitor's own
specification.

## Open questions

1. **Windows.** The Detours backend has its own registry
   (`detours_windows.rs`). Agent Harbor sandboxes on Windows are now in scope
   for CI runners. This document does not decide whether a foreign monitor on
   Windows coordinates through a version-1 equivalent there.
2. **A shared re-entry flag.** § 3's second consequence makes every monitor
   filter the other participants' internal calls by target. A version 2 could
   export one per-thread "inside any participant's hook" depth instead. It is
   not proposed now, because it changes the dispatch rule for Agent Harbor's
   shims as well.

## References

- `crates/stackable-hooks/DESIGN.md`: the implementation's design, with the
  failure history behind each rule. Its "Library lifetime" paragraph describes
  `RTLD_NODELETE` pinning that the code does not do (§ 1).
- `specs/Command-Execution-Tracing.md`: "Runtime Modes", "Several copies of
  the shim", § 8 "Propagation Cannot Be Escaped".
- glibc `dlsym(3)`, `RTLD_NEXT` / `RTLD_DEFAULT`:
  <https://man7.org/linux/man-pages/man3/dlsym.3.html>; `dl_iterate_phdr(3)`:
  <https://man7.org/linux/man-pages/man3/dl_iterate_phdr.3.html>
- dyld interposing (`__DATA,__interpose`): Apple's dyld source,
  <https://github.com/apple-oss-distributions/dyld>
