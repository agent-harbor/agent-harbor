---
title: Stackable Hooks Coordination ABI
status: Proposed
last_updated: 2026-12-01
---

<!-- cspell:words dlsym dladdr linkonce interposer interposers replacee NODELETE NOLOAD -->

# Stackable Hooks Coordination ABI (version 1)

> **Status:** Proposed, 2026-12-01. Not approved. It pins the layouts the
> `stackable-hooks` crate has shipped since v0.6.16 and adds one symbol
> (`__STACKABLE_ABI_VERSION`) and a conformance suite. Nothing here is
> implemented beyond what `crates/stackable-hooks` already does, except where
> a section says **new**.

## Summary

Several libraries can hook the same C library functions in one process: Agent
Harbor's command-trace shim and AgentHarborFS interpose shim, and a library
from another project, such as a build tool's filesystem monitor preloaded into
the commands it runs. When each library interposes a function on its own, the
loader chains them in load order. Then each library's own internal calls run
the other libraries' hooks, the real function may be resolved to another
library's hook, and the process can recurse until its stack overflows.
`crates/stackable-hooks/DESIGN.md` records these failures for two copies of
one library.

`stackable-hooks` avoids this with a shared registry: per hooked function, one
canonical list of hook nodes that every participating library registers into,
and one dispatcher that runs the list in priority order and then calls the real
function once. So far the registry's layout has been an internal detail of the
Rust crate. This document makes it an ABI. A library that is **not** built from
the Rust crate, for example one written in Nim, can then take part by
implementing exactly what is written here. Each library's hooks then run once
per call, in priority order, and the real function is reached once.

### Scope

- Linux with glibc (`LD_PRELOAD`) and macOS (`DYLD_INSERT_LIBRARIES`,
  `__DATA,__interpose`).
- Windows (Detours, `crates/stackable-hooks/src/detours_windows.rs`) is **not**
  covered by version 1; see "Open questions".
- The copy election between two copies of **one** library on macOS
  (`__DATA,__stk_copy_role`, DESIGN.md "macOS: several copies of one library")
  is internal to that library. A participant with a different install name is
  never a copy, and stays active beside it. Version 1 does not make the copy
  election part of the ABI.

## Terms

- **Participant**: a shared library loaded into a process that registers hooks
  through this ABI.
- **Hooked function** `F`: a C library function, named by its C symbol (`open`,
  `execve`, `write`, …).
- **Registry of `F`**: the `Shared_F` structure (§ 1) whose instance all
  participants use.
- **Dispatcher of `F`**: the code that the platform's loader routes calls of `F`
  to, which walks the registry (§ 3).
- **Hook prototype of `F`**: the C prototype of `F`, with a node pointer added in
  front (§ 2).

## 1. The registry of a hooked function

Every participant that hooks `F` defines, with default visibility and external
linkage, a data symbol named `__STACKABLE_SHARED_F` with this C layout:

```c
typedef struct Node_F Node_F;

struct Node_F {
    Node_F  *next;      /* next node, lower priority; NULL ends the list */
    R      (*hook)(Node_F *self, /* F's parameters, § 2 */ ...);
    int32_t  priority;  /* lower runs first */
};                      /* padded to pointer alignment, as a C compiler pads it */

typedef struct {
    pthread_mutex_t lock;  /* serialises writers */
    Node_F         *head;  /* first node, or NULL */
    void           *real;  /* cached address of the real F, or NULL */
} Shared_F;
```

`pthread_mutex_t` is the platform's type, statically initialised with
`PTHREAD_MUTEX_INITIALIZER`. `head` and `real` start as `NULL`.

**The canonical instance.** A participant finds the registry it uses with
`dlsym(RTLD_DEFAULT, "__STACKABLE_SHARED_F")`. If that returns `NULL`, it uses
its own instance. All participants therefore use the instance of the first
object, in the loader's global search order, that defines the symbol. A
participant resolves the canonical instance once per function and may cache it.
On Linux the Rust crate places the instance in a `.gnu.linkonce.b.*` section.
This is not part of the ABI: only the symbol's name and layout are.

**Registering a node.** A participant registers each hook as one `Node_F` that
it owns. It does this from a load-time constructor, before its first hooked call
can be dispatched to that hook. Registration:

1. take `lock`;
2. if `head` is `NULL`, or the new node's `priority` is less than or equal to
   `head->priority`, set `node->next = head` and then `head = node`;
3. otherwise walk from `head` while `current->next` is not `NULL` and
   `current->next->priority < node->priority`, then set
   `node->next = current->next` and then `current->next = node`;
4. release `lock`.

So the list runs in ascending priority. Among equal priorities, a node
registered later runs **before** the ones already there. That is today's order,
and version 1 pins it. Default priority is `0`. Priority `1000` is reserved for
the propagation hooks (§ 5).

**Nodes are never removed and never modified after they are linked.** A
participant that registers anything stays loaded for the life of the process.
A preloaded library is never unloaded. A participant loaded with `dlopen`
reopens itself with `RTLD_NOLOAD | RTLD_NODELETE` before it registers.
Dispatchers walk the list without taking `lock`, so a writer fills in a node
completely before the single store that links it.

**The real function.** `real` caches the address of the real `F` (§ 4). A
participant that finds it `NULL` resolves it and stores the result. Two
participants that race store the same value. A participant never stores the
address of a participant's hook or dispatcher there.

## 2. Hook prototypes

A node's `hook` is called with the C calling convention as
`R hook(Node_F *self, P1 p1, …, Pn pn)`. `R` and `P1…Pn` are `F`'s return and
parameter types from the platform's C headers. Every participant that hooks `F`
uses the same prototype, because nodes from different participants share one
list.

A variadic `F` takes a fixed prototype instead. The variadic tail becomes the
parameter below, which every participant uses whether or not the call passed it.
The dispatcher reads the tail the way the platform's calling convention passes
it. On macOS arm64, where variadic arguments go on the stack, the Rust crate's
`__stackable_variadic_dispatch_F` trampolines load the argument from `[sp]`
before branching to the dispatcher.

| `F`                     | Fixed prototype (after `Node_F *self`)                                | Why                                                             |
| ----------------------- | --------------------------------------------------------------------- | --------------------------------------------------------------- |
| `open`, `open64`        | `const char *path, int flags, int mode`                               | `mode_t` is promoted to `int` through `...`                     |
| `openat`, `openat64`    | `int dirfd, const char *path, int flags, int mode`                    | as above                                                        |
| `fcntl`                 | `int fd, int cmd, unsigned long arg`                                  | the argument is an `int` or a pointer; `int` truncates pointers |

A function that version 1 does not list here and that is variadic cannot be
hooked through this ABI until a later version adds it.

## 3. Dispatch and the chain

The platform's loader routes each call of `F` to exactly one dispatcher (§ 6
says which one on each platform). The dispatcher:

1. gets the canonical registry;
2. if hooks are not yet enabled in its library, or the current thread is already
   inside a hook of its library (its re-entry guard, below), or `head` is
   `NULL`: calls the real `F` and returns its result;
3. otherwise raises its re-entry guard, calls `head->hook(head, args…)`, lowers
   the guard, and returns the hook's result.

A hook continues the chain by calling its `self->next->hook(self->next, args…)`,
or the real `F` when `self->next` is `NULL`. A hook may also return without
continuing, and may change the arguments it passes on.

**Re-entry guard.** Each participant keeps its own per-thread hook depth. The
dispatcher raises its own library's depth around the chain. When a hook
continues the chain, its library lowers its own depth by one for the length of
that call, so the rest of the chain still runs. This has two consequences that
every participant has to handle:

- A participant's internal calls of a hooked function, made from inside its
  hook (opening its daemon's socket, writing a log line), are routed to the
  dispatcher like any other call. They skip the chain **only** when the
  dispatching library's guard is raised at that moment. Whether it is depends on
  which library dispatched and on where in the chain the call was made.
  **Each participant protects its own hooks** against its own internal calls,
  with its own per-thread guard checked at the top of each of its hooks.
- **A participant may see another participant's internal calls.** For example,
  a filesystem monitor's hooks may observe the command-trace shim connecting to
  its daemon's socket. A participant that must tell those calls apart identifies
  them by their target. Version 1 shares no cross-library "inside a hook" flag.
  Agent Harbor names its own daemon endpoint and libraries to other monitors
  through the environment instead (see `specs/Command-Execution-Tracing.md`
  and "Interaction with build-tool monitors" below).

A hook body that fails (in the Rust crate, a panic caught at the hook boundary)
calls the real `F` with the arguments it received and returns that result, so a
failing hook does not take the call down.

## 4. Resolving the real function

The real `F` is the first definition of `F`, in the loader's search order, that
does not belong to a participant. A participant's own definitions of `F`, its
dispatcher and the trampolines never count, whichever participant loaded first.

- **Linux:** with one participant loaded, `dlsym(RTLD_NEXT, "F")` from that
  participant. With several, skip every object that defines
  `__STACKABLE_SHARED_F` and take the first definition loaded after the last of
  them. The Rust crate walks glibc's link map (`dladdr1` with `RTLD_DL_LINKMAP`,
  then `dlsym` on each later object's `dlopen(RTLD_NOLOAD)` handle; DESIGN.md
  "Linux", item 2). An object counts as a participant when it exports
  `__STACKABLE_PROPAGATION_REGISTRY` (§ 5). The participant that owns the
  registry resolves `real` **in the constructor** that registers its first hook
  of `F`, not on the first call. A function the C library lacks stays
  unresolved, and its first call fails with `ENOSYS`. The reason is glibc's
  loader lock: DESIGN.md "Linux", item 2.
- **macOS:** follow the `__interpose` tuples. Each participant's tuple for `F`
  has a replacee bound with every earlier interposer applied. Starting from a
  participant's own tuple, keep replacing the replacee with that of the tuple
  whose replacement it is, while it lies in a participant. The first address
  outside a participant is the real `F`. With one participant loaded, scan the
  images for `_F` and skip the interpose trampolines (`resolve_by_scanning`).

## 5. The propagation registry

A participant that wants its library preloaded into child processes registers
its path in one process-wide list. Every participant exports, with default
visibility, a data symbol `__STACKABLE_PROPAGATION_REGISTRY`. This export is
also how other participants count it as a participant (§ 4):

```c
typedef struct PropagationNode PropagationNode;
struct PropagationNode {
    PropagationNode *next;
    const char      *library_path;  /* absolute, NUL-terminated, never freed */
    _Atomic bool     enabled;       /* one byte */
};
typedef struct {
    pthread_mutex_t            lock;  /* serialises writers */
    _Atomic(PropagationNode *) head;  /* same layout as PropagationNode * */
} PropagationRegistry;
```

- The canonical instance is the one `dlsym(RTLD_DEFAULT, …)` returns, as in § 1.
- A participant's node is private to it and **must not** be exported. An
  exported node is interposed like any other symbol, so a second copy links the
  first copy's node to itself and every walk loops (DESIGN.md "Propagation
  Registry").
- A writer takes `lock`, sets `node->next` to the current head, and publishes
  the node with a release store to `head`. If the node is already in the list,
  it is not inserted again. Readers load `head` with acquire, walk without the
  lock, and stop after 64 nodes.
- `library_path` is the participant's own file, from `dladdr` on one of its
  symbols. `enabled` is the participant's own choice and changes only by its
  own hand.
- The propagation hooks (`execve`, `execveat`, `execvpe`, `posix_spawn`,
  `posix_spawnp`, priority `1000`) add every enabled path that the child's
  preload variable does not already name. They keep the existing entries
  unchanged and in their order (`specs/Command-Execution-Tracing.md`, "Runtime
  Modes"). A participant that does its own propagation keeps its node disabled
  and leaves the list alone.
- An `exec*` hook can run in the child of a `vfork`, which shares its parent's
  memory. In that case a hook allocates nothing from the heap, takes no lock,
  and makes only async-signal-safe calls (DESIGN.md "`vfork` Considerations").
  This applies to every participant's exec hooks, not only to propagation.

## 6. Platform specifics

### Linux (glibc)

For each hooked `F`, a participant that provides a dispatcher exports, with
default visibility:

| Symbol                                                         | Meaning                                                                                  |
| -------------------------------------------------------------- | ---------------------------------------------------------------------------------------- |
| `F`                                                            | its definition of `F`; calls `__stackable_dispatch_F`                                     |
| `__stackable_dispatch_F(args…)`                                | the dispatcher (§ 3)                                                                     |
| `__stackable_get_shared_F(void) → Shared_F *`                  | the canonical registry (§ 1)                                                             |
| `__stackable_call_real_F(Shared_F *, args…)`                   | resolves `real` if `NULL` (§ 4), then calls it                                           |
| `__stackable_call_next_F(Node_F *self, args…)`                 | runs `self->next` (or `head` when `self` is `NULL`), or the real `F` past the list's end |
| `__stackable_register_dynamic_F(int32_t priority, hook) → Node_F *` | allocates a node and registers it (§ 1)                                                  |

ELF interposition binds every object's references to these names to the
**first** loaded object that defines them. So the first participant's
dispatcher, resolver and helpers serve every participant, including a foreign
one loaded later. A foreign participant's definitions, when it loads first, in
turn serve Agent Harbor's shims. That is why all of them are ABI and not only
the registry. A participant may also define no dispatcher at all, and register
only through `__stackable_register_dynamic_F` of a participant that does.

When a later participant's exported `F` is reached as a function that an
earlier, older participant resolved as "real", it passes the call straight to
the real `F` and does not dispatch again (DESIGN.md "Linux", item 3).

### macOS

Each participant that hooks `F` places one `{replacement, replacee}` tuple in
`__DATA,__interpose`, with its dispatcher (or variadic trampoline) as the
replacement. dyld chains the tuples in load order. Every image's calls reach the
participant loaded **last**, and each participant's own calls reach an earlier
one. Each participant's dispatcher therefore runs the **same** canonical
registry, and the real function is found as in § 4. The helper functions are
exported as on Linux, but dyld's two-level namespace binds each participant to
its own helpers. Only the registry symbols (§ 1, § 5) are shared, through
`dlsym(RTLD_DEFAULT, …)`.

## 7. The version symbol (new)

Every participant exports, with default visibility, a read-only 32-bit unsigned
integer named `__STACKABLE_ABI_VERSION`, whose value is the version of this
document it implements: `1`.

From its first constructor, before it registers any node or propagation entry,
a participant reads the canonical value with
`dlsym(RTLD_DEFAULT, "__STACKABLE_ABI_VERSION")`:

- **equal** to its own: it proceeds;
- **absent**, and some loaded object exports `__STACKABLE_PROPAGATION_REGISTRY`:
  an Agent Harbor participant from v0.6.16 up to the release that adds this
  symbol, whose layouts are version 1's. It proceeds;
- **absent**, and no object exports the propagation registry: it is the first
  participant. It proceeds;
- **different**: it **refuses**. It registers no node and no propagation entry.
  Its dispatchers call the real function, as an inactive copy's do. It writes
  one line to standard error naming both versions and its own path, and reports
  the refusal through `stackable_hooks_abi_refused()` (a new exported function
  returning `1` after a refusal, `0` otherwise). A foreign participant provides
  the same function, so that its host tool can turn a refusal into a failure of
  the action it monitors.

The version changes with any change to a layout, a symbol name or a rule in
§§ 1–6. A participant implements exactly one version.

## 8. Conformance suite (new)

`tests/stackable-hooks-conformance` holds a test program and two reference
participants built from the Rust crate: `ref-a`, and `ref-v2`, a build that
reports version `2`. `just test-stackable-hooks-conformance <library>` runs
every check against a library under test (`LUT`), and with no argument against
`ref-a` itself. The `LUT` hooks the reference function set (`write`, `open`,
`openat`, `fcntl`, `close`, `execve`, `posix_spawn`) through this ABI, with the
priorities and behaviour the suite tells it through `STACKABLE_CONFORMANCE_*`
variables. The suite prints one line per check per load order. It runs
on Linux (glibc, x86_64 and aarch64) and on macOS (arm64). Each check runs with
the `LUT` loaded **before** and **after** `ref-a`, and once more with the `LUT`
loaded by `dlopen`:

| Check                     | Passes when                                                                                                                        |
| ------------------------- | ---------------------------------------------------------------------------------------------------------------------------------- |
| C1 one registry           | `ref-a` and the `LUT` resolve the same `Shared_F` for every function in the set                                                    |
| C2 order                  | with priorities interleaved across the two (−1, 0, 0, 1), the hooks run once each, in § 1's order, for each load order             |
| C3 chain across libraries | a `LUT` hook's continuation reaches `ref-a`'s next node, and the reverse                                                           |
| C4 real once              | the real function runs exactly once per call; `real` names neither participant                                                    |
| C5 own re-entry           | a hook that calls the same function internally does not recurse, and its own call is not observed by its own hook                 |
| C6 foreign re-entry       | `ref-a`'s internal call from its hook is observed by the `LUT` at most once and never recurses (§ 3, second consequence)           |
| C7 lifetime               | a `dlopen`ed `LUT` stays mapped after `dlclose`, and its nodes stay valid                                                          |
| C8 propagation            | a child started with `execve` and with `posix_spawn` loads each enabled participant exactly once, with the parent's other preload entries kept in their order |
| C9 vfork child            | `vfork` + `execve` with both participants' exec hooks completes and propagates, under a heap allocator that aborts on use in the child |
| C10 threads               | eight threads calling the set while a `LUT` is `dlopen`ed: no lost node, no crash, each hook runs once per call after it is linked |
| C11 version               | `ref-v2` beside `ref-a` refuses (one diagnostic line, `stackable_hooks_abi_refused() == 1`, no hook of it runs), in both orders   |

The suite is the test for this document: each check fails on a participant that
breaks the rule it names. C11 fails today, because no participant exports the
version symbol yet.

## Interaction with build-tool monitors

A build tool's filesystem monitor that participates through this ABI sees the
calls that Agent Harbor's shims make from inside their hooks (§ 3). Agent Harbor
names its own daemon endpoint and its libraries to such a monitor through one
environment variable. A monitor reads it in its own namespace. In every sandbox
and session it starts, Agent Harbor sets
`REPRO_MONITOR_BLESSED_DAEMON=endpoint=unix:<absolute socket path>;client=<absolute library path>[;client=…]`.
The endpoint is the command-trace socket (`AH_CMDTRACE_SOCKET`), and there is
one `client` for each library Agent Harbor preloads. The variable's grammar and
the monitor's checks belong to the monitor's own specification. Agent Harbor
guarantees that its paths contain neither `;` nor `=`.

## Open questions

1. **Windows.** The Detours backend has its own registry (`detours_windows.rs`).
   Agent Harbor sandboxes on Windows are now in scope for CI runners. Whether a
   foreign monitor on Windows coordinates through a version 1 equivalent there is
   not decided here.
2. **A shared re-entry flag.** § 3's second consequence makes every monitor
   filter the other participants' internal calls by target. A version 2 could
   export one per-thread "inside any participant's hook" depth instead. This is
   not proposed now, because it changes the dispatch rule for Agent Harbor's
   shims too.

## References

- `crates/stackable-hooks/DESIGN.md`: the implementation's design, with the
  failure history behind each rule.
- `specs/Command-Execution-Tracing.md`: "Runtime Modes", "Several copies of
  the shim", § 8 "Propagation Cannot Be Escaped".
- glibc `dlsym(3)`, `RTLD_NEXT` / `RTLD_DEFAULT`:
  <https://man7.org/linux/man-pages/man3/dlsym.3.html>
- dyld interposing (`__DATA,__interpose`): Apple's `dyld` source, `dyld-*/src`,
  <https://github.com/apple-oss-distributions/dyld>
