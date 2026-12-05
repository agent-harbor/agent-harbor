<!-- cspell:ignore LINKMAP NOLOAD replacee replacees spawnattr setflags -->

# stackable-hooks Design Document

This document describes the implementation details and design rationales behind
stackable-hooks.

## Overview

stackable-hooks is a process-level function interposition library that provides:

- Stackable hook dispatch (multiple libraries hooking the same function)
- Per-library auto-propagation to child processes
- Cross-platform support (macOS and Linux)

The library evolved from the original redhook concept but has diverged significantly
with our own implementations for macOS stackable dispatch and auto-propagation.

## Architecture

### Platform-Specific Backends

The library uses different mechanisms on different platforms:

#### macOS (`dyld_insert_libraries.rs`)

On macOS, we use the dyld interposition mechanism via `__DATA,__interpose` sections:

1. **Interpose Entries**: Each hook creates a static interpose entry in `__DATA,__interpose`
   marked with `#[used]` to prevent dead-stripping by the linker.

2. **Shared Registry**: All libraries share a single registry per hooked function via
   the `canonical_symbol` mechanism. This uses `dlsym(RTLD_DEFAULT)` to find the
   canonical instance of a symbol across all loaded libraries.

3. **Dispatch Function**: One library wins the dyld interpose slot and becomes the
   "dispatcher". The dispatcher traverses the shared hook registry and calls each
   registered hook in priority order before finally calling the real system function.

4. **Symbol Resolution**: Uses `NSLookupSymbolInImage` and `_dyld_image_count` to
   scan through loaded images and find the original system function, skipping any
   interpose trampolines.

**Key Benefits:**

- Deterministic ordering, by the rule of § Priority System
- Only one actual interpose needed (the dispatcher)

##### Dispatcher Selection Mechanism

A crucial detail of the macOS implementation is that **all libraries carry dispatcher logic**,
but only one library's dispatcher actually intercepts calls:

1. **Code Generation**: When multiple libraries hook the same function (e.g., `write`), each
   library's `hook!` macro generates:
   - A static interpose entry: `__stackable_interpose_write` in `__DATA,__interpose`
   - A dispatcher function: `__stackable_dispatch_write`
   - A shared state symbol: `__STACKABLE_SHARED_write`
   - A registration function that runs during library initialization

2. **OS-Level Selection**: When the process starts and libraries are loaded, macOS dyld
   examines all `__DATA,__interpose` sections across all loaded libraries. For each
   hooked function, dyld picks **one** library's interpose entry to actually intercept
   calls to that function. The selection is typically based on load order (first loaded
   wins), but is ultimately determined by OS components and not under application control.

3. **Finding the Canonical State**: All libraries (both winner and non-winners) need to
   coordinate through a shared hook registry. This is accomplished via `canonical_symbol()`:

   ```rust
   canonical_symbol("__STACKABLE_SHARED_write\0", &mut __STACKABLE_SHARED_write)
   ```

   This function uses `dlsym(RTLD_DEFAULT, symbol_name)` to search across all loaded
   libraries and return the **first** instance of the symbol found in the global namespace.
   Since all libraries export the same symbol name, they all get a pointer to the same
   instance (whichever library was loaded first).

4. **Shared Registry**: Because all libraries use `canonical_symbol()` to get the shared
   state, they all see the same:
   - Hook registry (linked list of hook nodes)
   - Lock protecting the registry
   - Cached pointer to the real function

5. **Hook Registration**: During library initialization, each library:
   - Calls `canonical_symbol()` to get the shared state
   - Locks the registry
   - Adds its hook node to the linked list
   - Unlocks the registry

   This happens **regardless of whether that library won the interpose slot**.

6. **Dispatch Flow**: When a hooked function is called:
   - OS dyld redirects the call to the winning library's dispatcher
   - The dispatcher calls `canonical_symbol()` to get the shared state
   - It traverses the hook registry (which contains hooks from **all** libraries)
   - It calls each registered hook in priority order
   - Finally, it calls the real system function

**Example with 3 libraries:**

- Library A, B, C all hook `write` with different priorities
- All three generate identical dispatcher structure
- macOS dyld picks Library A's interpose entry (assuming A loaded first)
- All three libraries call `canonical_symbol()` and get Library A's shared state
- B and C register their hooks in A's registry during initialization
- When `write` is called, Library A's dispatcher runs
- Library A's dispatcher traverses the registry and calls hooks from A, B, and C in priority order

This design ensures that:

- No coordination between libraries is needed at compile time
- Libraries can be loaded in any order
- All hooks execute regardless of which library won the interpose slot
- The hook execution order follows the rule of § Priority System

#### macOS: several copies of one library

The scheme above is for **different** libraries. Two copies of **one**
library (two files of the same build, or two builds of it, such as an agent
given a command-trace shim by its launcher and another by the propagation
of an outer session's shim) do not work under it, because of how dyld
chains interposers of the same function:

- each copy's `__interpose` replacee is bound with every earlier copy's
  interposing applied, so the first copy's replacee is the real function
  and each later copy's is the previous copy's dispatcher;
- every image's calls reach the copy loaded **last**, and a copy's own
  calls (which dyld does not interpose with its own tuples) reach another
  copy's dispatcher;
- a lookup of the real function by scanning the images
  (`resolve_by_scanning`) is interposed the same way, so it returned the
  other copy's dispatcher, which both copies then cached as "real".

`HOOK_DEPTH` is per copy, so a hook's own libc call (the spawn hook's probe
of the target image, which `posix_spawn`s) ran the other copy's dispatcher
with a depth of zero, whose hook made the same call back into the first
copy, until the stack overflowed (issue
`2026-11-08-on-macos-live-anti-halting-concludes-an-mcp-server-and-misses-an-acp-agents-stall`,
resolved and removed; see the history of `issues/`).

So exactly one copy is active:

1. **Role** (`copy_role`, decided once in a constructor): the copies of a
   library are the loaded `MH_DYLIB` images that interpose something,
   export `__STACKABLE_PROPAGATION_REGISTRY` and have the same install-name
   file name (`LC_ID_DYLIB`) as this one. With one, this copy is `Alone`
   and nothing below applies. Otherwise the last loaded one is `Active`
   (it is where every other image's calls arrive) and the others are
   `Inactive`. Another library built on stackable-hooks has a different
   install name and keeps its hooks. Each copy keeps its role in a cell of
   its own, one `AtomicU8` in a section of its own, `__DATA,__stk_copy_role`,
   which another copy reads with `getsectiondata` on that copy's image (as
   it reads the `__interpose` tuples): no symbol lookup, so stripping the
   symbols does not hide it, and `#[used]` keeps it through dead stripping
   and LTO. `__DATA` stays writable for the life of the process (dyld makes
   `__DATA_CONST` read-only after binding, not `__DATA`), and every access
   to the cell, by its own copy or another, is atomic, so the cell is shared
   memory between images as a `static` atomic is between threads. The
   section's name is its layout contract: a different layout takes a
   different name. A copy that finds another copy already decided `Alone`
   or `Active` is `Inactive` whatever the load order: that is a copy loaded
   with `dlopen` after the process started. The copies loaded with the
   process are all in dyld's image list before any of them decides, so
   among them the rule is the load order alone; a copy loaded later finds
   the active one already decided and defers to it, rather than making a
   second active copy as the image list alone would. Whatever calls dyld
   routes to the late copy reach the real function past the copies, as an
   inactive copy's do (3), so the active copy's hooks run once per call and
   their own libc calls never re-enter them. An image without the section
   is a copy built before it: its role is unknown, so it is never read as
   decided and never claimed (below); it is counted by load order alone, as
   every copy was before the roles were shared.
2. **Inactive copies pass calls through**: they register no hook nodes and no
   propagation node, and their dispatchers call the real function at once
   (resolved as in 3, cached in the copy itself). The active copy's own
   calls reach them and so reach the real function, exactly as a single
   copy's own calls do. `this_copy_is_active()` lets the library built on
   stackable-hooks skip its own initialisation in an inactive copy (the
   command-trace shim's recorder connection and self-report).
3. **The real function**: with several copies, `resolve_original` starts
   from the copy's own tuple's replacee and, while that lies in a copy of
   the library, replaces it with the replacee of that copy's tuple whose
   replacement it is (`resolve_past_copies`). With one copy it scans as
   before.

4. **A copy deciding while another is loaded** (`copy_election::elect`):
   a role read from the image list and the other cells is stale the moment
   it is read. A copy that looked before a second copy was listed (and so
   would be `Alone`) and a second copy, loaded with `dlopen` on another
   thread, that looks before the first has set its cell (and so would be
   `Active`, the last loaded) both ran their hooks. The cells close that
   window with compare-and-swap and no waiting:
   - a cell is set exactly once, from undecided, and never changes again;
   - a copy that would run its hooks beside others first **claims** every
     copy loaded before it that is still undecided, setting that copy's
     cell from undecided to `Inactive`; a claim that finds the cell already
     `Alone` or `Active` means that copy decided first, and the claimer is
     `Inactive`;
   - a copy then sets its own cell from undecided to its decision; if a
     later copy claimed it first, the claim is its role.

   Of two copies that would both run their hooks, the later-loaded one
   always sees the earlier one (it was listed before the later one's code
   could run) and claims it, so both race on the earlier copy's one cell,
   where exactly one compare-and-swap wins: either the earlier copy decided
   first and the later yields, or the later claimed first and the earlier
   adopts `Inactive`. The copy loaded last is claimed by no one, so after
   every copy has decided exactly one runs its hooks. Copies loaded
   together decide as before (the later copy claims only what the earlier
   would have decided anyway). In the race itself the late copy can win;
   the launch copy then passes calls through, and the hooks see only the
   calls dyld routes to the late copy (dyld does not rebind the images
   already loaded to a `dlopen`ed image's interposers), which loses tracing
   for the rest but never crashes. The window is open only to a thread that
   loads a copy before the launch copy has set its cell, which it does in
   its constructor (or in a hooked call made before it): a thread started
   by an earlier initializer. That is code of the process's own running
   before `main`, which can make its system calls directly anyway, so the
   trade-off gives a process no way out of tracing it lacks already
   (`specs/Command-Execution-Tracing.md`, "Several copies of the shim").

   No copy waits for another, deliberately. A "deciding" marker that other
   copies honour would make a copy that meets it either wait or guess.
   Waiting can deadlock: a copy loaded with `dlopen` runs its constructor
   on the `dlopen`ing thread with dyld's loader lock held, while the copy it
   would wait for may itself be blocked entering dyld (its election calls
   `dladdr` and reads the image list, which take that lock). Guessing
   either leaves two copies active or none. A claim instead settles the
   other copy's role on the spot, and a copy that is claimed while it
   decides adopts the claim when its own compare-and-swap fails. Two
   threads of one copy deciding at once race the same way on its own cell,
   and the loser adopts the winner's role. The unit tests in
   `copy_election.rs` play these orderings, and a threaded case runs
   four copies each deciding at once with the copies loaded up to it.

**Limitations:** copies older than this guard do not take part (an older
copy beside a current one still runs its hooks: loaded after the current one
it is harmless, since the current one is then an inactive pass-through, but
loaded before it the two still overflow the stack); a copy built before the
role section (`__stk_copy_role`, including the builds that exported the
role as the symbol `__STACKABLE_COPY_ROLE` instead) has no role a current
copy can read or claim, so a current copy loaded beside it with `dlopen` is
elected by load order and both run their hooks, as before; only code in the
older copy could change either. The role is per library, not per symbol, so
a symbol hooked only by an inactive copy (a different build that hooks
more) is not hooked. The crash with an older copy loaded first was measured
on macOS 26 with a C program spawning `/bin/zsh` (2026-11-08); it does not
arise from Agent Harbor's own launches, which never `dlopen` the shim and,
by the launcher rule in `specs/Command-Execution-Tracing.md`, hand a child
the shim its parent already runs.
`ah-command-trace-shim/tests/stacked_shim_copies_macos.rs` covers two
inserted copies in either order, a copy loaded with `dlopen`, and a stand-in
for a copy built before the role section (a C library with the shim's
install name and no section), inserted before and after the shim.

#### Linux (`ld_preload.rs`)

On Linux with glibc, we use the classic `LD_PRELOAD` mechanism, with the
same shared registry as macOS:

1. **Dispatcher**: each library exports the hooked symbol, whose body calls
   `__stackable_dispatch_<symbol>`. The dispatcher, the registry
   (`__STACKABLE_SHARED_<symbol>`) and the helper functions are exported with
   default visibility, so when several copies are loaded ordinary ELF
   interposition binds every copy's calls to the **first** copy's
   definitions, and every copy registers its hooks in that one registry
   (`canonical_symbol()`). Each copy registers its own nodes, so with two
   copies of the same library every hook body runs twice per call (two
   `CommandStart` events from two command-trace shims, for example); the
   real function is reached once.

2. **The real function**: the registry caches one pointer to the real
   function, resolved with `dlsym(RTLD_NEXT)` from the first copy. With a
   second copy loaded, that is the second copy's exported hook, whose body
   calls the first copy's dispatcher again, and the process recurses until
   its stack overflows. `resolve_original` therefore skips every object that
   defines the symbol's registry and takes the first definition loaded after
   the **last** copy, walking glibc's link map (`dladdr1` with
   `RTLD_DL_LINKMAP`, then `dlsym` on each later object's
   `dlopen(RTLD_NOLOAD)` handle; glibc's `link_map` of a preloaded object is
   not a usable handle, because its own search list is empty). An unrelated
   library interposing the symbol between two copies is skipped with them.
   Whether other copies are loaded at all is decided once, in a constructor,
   by counting the objects that export `__STACKABLE_PROPAGATION_REGISTRY`;
   with one copy the resolution is `dlsym(RTLD_NEXT)` alone, as before.

   The copy that owns the registry resolves it **in the constructor that
   registers its hook**, not on the hook's first call
   (`preresolve_original`). `dlsym` (and `dladdr1`/`dlopen(RTLD_NOLOAD)`)
   take glibc's `GL(dl_load_lock)`, which `dlopen` holds for the whole of a
   library's constructors: a thread such a constructor starts and waits for
   (LTTng-UST's listener threads, loaded by CoreCLR) deadlocked on its first
   call to a function no thread had called before, and a child forked while
   another thread held the lock never sees it released. A constructor runs
   with the lock free (copies loaded at start-up) or held by its own thread
   (a copy loaded with `dlopen`; the lock is recursive). A function the C
   library lacks is left unresolved there (the lookup's `dlerror` message
   is discarded), and its first call fails as before. A copy whose registry
   is an earlier copy's leaves it to that copy's resolver (see the
   limitations below).

3. **A later copy's exported hook**: the resolver that runs is the first
   copy's (`__stackable_call_real_<symbol>` is interposed like the
   dispatcher). When the first copy is an older library without the
   resolver above (an installed shim older than the one a test or a
   nested launch preloads on top of it), its `dlsym(RTLD_NEXT)` still finds
   a later copy's exported hook. That hook then passes the call straight to
   the real function (resolved as in 2 and cached in the copy itself, not in
   the shared registry) instead of calling the dispatcher: ELF interposition
   binds callers of the symbol to an earlier definition, so the call reached
   it as an earlier copy's real function, and that copy's dispatcher has
   already run the shared hook chain. A copy decides this for each symbol,
   on the first call while other copies are loaded: it is a later copy when
   an object loaded before it (in link-map order) defines the symbol's
   registry. Which definition wins `dlsym(RTLD_DEFAULT)` is not asked: an
   unrelated interposer, or the main program, ahead of an older copy wins
   it while the older copy's resolver still lands on the later copy. An
   earlier library that interposes the symbol without being a
   stackable-hooks copy does not count, so this copy's hooks still run
   under it. With one copy loaded the hook dispatches as before, after one
   atomic load.

**Limitations:**

- Two older copies loaded before a current one still recurse between
  themselves (the second older copy's hook calls the first one's
  dispatcher), and a copy older than v0.6.16 is not counted at all (it
  exports no `__STACKABLE_PROPAGATION_REGISTRY`). Only code in the older
  copies could change either. A current copy could pre-seed the cached real
  function in the shared registry (its layout is shared, and an older
  `call_real` resolves only while it is null), which would stop the
  recursion, but it would not make the process run: two copies older than
  0d108c7e86 also link the shared propagation registry into a cycle in
  their own `execve` code (measured on aarch64 NixOS, 2026-11-09: two such
  copies with a current one loaded last die of `SIGSEGV`, and with the
  current one between them a child's first `execve` exhausts a 1 GiB
  address space), while two copies that carry 0d108c7e86 do not recurse
  with each other. Only a pre-0d108c7e86 copy followed by a 0d108c7e86 one
  would gain, so this is not done.
- A caller that looks a hooked symbol up in a later copy's own handle
  (`dlsym(handle, …)`) reaches the real function without the hooks.
- A copy loaded later with `dlopen` is not counted.
- The copies share the registry's layout. Copies built from versions whose
  `__StackableShared_<symbol>` or node layout differ must not be loaded
  together (unchanged since v0.6.16).

### Hook Macro (`hook!`)

The `hook!` macro generates:

**On macOS:**

- A node type for the hook linked list
- A shared state type (lock + head pointer + cached real function pointer)
- Registration function (runs via `#[ctor::ctor]`)
- Dispatch function (the interpose target)
- Call-next function (traverses the chain)
- Call-real function (directly calls the original)
- The actual hook implementation
- Static interpose entry in `__DATA,__interpose`

**On Linux:**

- A function pointer fetched via `dlsym(RTLD_NEXT)`
- The hook implementation as a public `#[no_mangle]` function
- Call-next uses the saved function pointer

### Priority System

Hooks can specify a priority (integer value):

- Lower numbers = higher priority (execute first)
- Default priority is 0
- Auto-propagation hooks use priority 1000 (run last)

Hooks of distinct priorities run in priority order whatever the load order.
Among equal priorities the later-registered hook runs first, so their order
follows the load order
([Stackable-Hooks-Coordination-ABI.md](../../specs/Stackable-Hooks-Coordination-ABI.md)
§ 1). A library whose hook must run before or after another library's gives it
a distinct priority.

### Reentrancy Protection

Hook logic regularly needs to call back into libc—for example the command-trace shim
opens Unix sockets, configures them via `fcntl`, and logs failures with `write`. If
our hooks re-fired during those helper calls we would create infinite recursion or
wrongly attribute the shim’s internal traffic to the traced process.

- A `thread_local!` `HOOK_DEPTH: Cell<usize>` tracks whether the current thread is
  already executing hook logic. Thread-local storage is available on glibc and dyld
  before `main`, so the guard works even during constructors.
- `HookGuard` increments `HOOK_DEPTH` when created and decrements on `Drop`. It is
  entered once per dispatcher invocation (i.e. the code that calls the first hook in
  the linked list). This keeps the overhead low and guarantees every hook in the
  chain shares the same guard scope.
- `hooks_allowed()` simply checks whether `HOOK_DEPTH` is zero. When helper code
  re-enters an interposed symbol, the dispatcher sees `hooks_allowed() == false`
  and immediately calls the real libc function, bypassing all hook logic for that
  call.
- `with_reentrancy()` temporarily decrements the depth while a hook calls
  `stackable_hooks::call_next!()`, so the rest of the hook chain still runs even
  though the guard is active.

This design gives us a per-thread, per-library guard: legitimate hook-to-hook calls
continue to work, while any re-entry caused by our own bookkeeping automatically
bypasses the shim. If a different thread enters hooks concurrently it gets its own
independent `HOOK_DEPTH`.

### `vfork` Considerations

Historically we interposed `vfork` on Linux, but doing so safely is impossible:
POSIX forbids heap allocation, locking, or most syscalls between `vfork` and `exec`,
yet our shim must allocate, log, and potentially open sockets in that window. The
result was parent corruption and crashes on Linux. We now:

1. Avoid interposing `vfork` entirely.
2. Run allocation, logging and socket work only where the caller's memory is
   its own. glibc's `posix_spawn` always creates its child with
   `clone(CLONE_VM | CLONE_VFORK)`, and no environment variable changes that
   (`POSIX_SPAWN_USEVFORK` is a `posix_spawnattr_setflags` flag, not a
   variable glibc reads), so the shim sets no such variable. The
   `posix_spawn*` hooks run in the caller, before the clone, and may
   allocate. A hook that can run in a child sharing its parent's memory (an
   `exec*` hook called after `vfork`) allocates nothing, takes no lock and
   makes only async-signal-safe calls.
3. Continue to interpose every `exec*` and `posix_spawn*` entry point so child
   processes are recorded once they `exec`, even if user code manually calls
   `vfork` first.

This keeps indirect descendants observable without violating `vfork`’s
async-signal-safety requirements.

## Auto-Propagation System

### Design Goals

1. **Per-library granularity**: Each library independently chooses propagation
2. **Zero allocations**: Use static linked list nodes (like hook registry)
3. **Thread-safe**: Use pthread mutex and atomic flags
4. **Cross-library coordination**: Share registry via canonical symbols

### Implementation

#### Propagation Registry

```rust
struct PropagationNode {
    next: *mut PropagationNode,
    library_path: *const libc::c_char,
    enabled: AtomicBool,
}

/// `lock` serialises writers; readers walk without it. A writer fills in the
/// node (including `next`) and only then publishes it with
/// `head.store(node, Release)`; readers load `head` with `Acquire`, so they
/// see a fully written node and a consistent prefix of the list. Published
/// nodes are never modified or unlinked.
#[repr(C)]
struct PropagationRegistry {
    lock: libc::pthread_mutex_t,
    head: AtomicPtr<PropagationNode>, // same layout as *mut PropagationNode
}
```

Each library gets one static `__STACKABLE_PROPAGATION_NODE`. It is private to
the library (not exported): exported, it was interposed like any exported
symbol, so a second copy of the library registered the first copy's node a
second time and linked it to itself, and every walk of the registry (each
`execve`) then looped forever, growing the process until the host ran out of
memory. Every walk also stops after 64 nodes, which keeps this version's walks
finite when two older copies (which still export their node) have linked the
registry into a loop; those older copies' own walks still loop, so two older
copies must not be loaded together. The cap also bounds propagation: a
registration prepends its node, so a walk sees the 64 most recently registered
libraries, and in a process that loads more than 64 participating libraries the
earliest-loaded ones are not propagated to its children. During library
initialization (`#[ctor::ctor]`):

1. **Capture Library Path**: Use `dladdr()` on a symbol from the library to get
   `dli_fname` (the library's filesystem path)

2. **Register in Shared Registry**: Get the canonical registry via `canonical_symbol()`
   (macOS) or `dlsym(RTLD_DEFAULT)` (Linux), lock it, and prepend our node to the list

3. **Node Stays Resident**: The node lives in static memory for the library's lifetime,
   which is the life of the process (see "Library lifetime" below)

#### Library lifetime

A library that registers a hook or a propagation node stays loaded until the
process exits. The canonical registries, the hook and propagation nodes and the
cached real-function pointers live in participating libraries, and readers walk
them without a lock, so an unloaded participant would leave dangling nodes and
function pointers that nothing can retract safely. Libraries loaded through
`LD_PRELOAD` or `DYLD_INSERT_LIBRARIES` are never unloaded by the loader. A
participant loaded with `dlopen` is pinned before it registers anything (its
constructor reopens itself with `RTLD_NOLOAD | RTLD_NODELETE`), so a later
`dlclose` does not unmap it. Hooks are never unregistered.

#### Enabling Auto-Propagation

When a library calls `enable_auto_propagation()`:

- Sets the `enabled` atomic flag in its own node to `true`
- Other libraries are unaffected

#### Subprocess Spawning Hooks

Low-priority hooks (priority 1000) on subprocess functions:

- `execve`, `execvp`, `execv`, `execvpe` (Linux), `execveat` (Linux)
- `posix_spawn`, `posix_spawnp`
- Linux: `fexecve`, `pidfd_spawn`, `pidfd_spawnp`, and the glibc functions
  that reach the kernel through internal symbols no hook sees (`execl`,
  `execle`, `execlp`, `system`, `popen`, `wordexp`, with the `_IO_popen` and
  `__libc_system` aliases), re-implemented in `exec_wrappers.c` over the
  hooked entry points and exported through `exec_trampolines.rs`
  (`specs/Command-Execution-Tracing.md` § 8)

**Hook Flow:**

1. Walk the registry without its lock (it only grows at its head; a lock
   another thread held at a `fork` would never be released in the child),
   at most 64 nodes, and collect the paths whose `enabled` flag is set
2. Rebuild the child's environment from the caller's `envp` (`NULL` is an
   empty environment on Linux, as for `execve(2)`) and the configuration the
   libraries latched at load (`latched_env`): pinned variables at their
   values from load, overridable ones restored when removed or emptied, and
   `LD_AUDIT` dropped in a veto-armed process
3. Keep the caller's `LD_PRELOAD`/`DYLD_INSERT_LIBRARIES` value byte for
   byte and append each collected path it does not already name, by path or
   by file identity (the variable is created when absent): the child must
   still load the libraries its parent preloaded
4. Call the next hook or the real function with that environment; in a
   veto-armed process an environment that cannot be built refuses the exec
   with `ENOMEM` instead of passing the caller's on
5. Release the environment block

#### Memory Management

The rebuild runs in the child of a `vfork`, and of a `fork` from a
multithreaded process, so it allocates nothing from the heap and takes no
lock: it measures the child's environment, maps exactly that much with
`mmap(2)`, writes it there, and `free_modified_envp()` unmaps it. A block
that grew between measuring and writing (another thread's `setenv`) is
discarded rather than overrun.

### Rationale for Per-Library Tracking

**Why not just propagate everything?**

- Some shims may be debugging/development tools that shouldn't propagate
- Performance: Avoid injecting unnecessary libraries
- Security: Minimize attack surface in child processes
- Flexibility: Libraries can dynamically enable/disable propagation

**Example:**

- Library A: Production monitoring - wants propagation
- Library B: Debug tracer - doesn't want propagation
- Library C: Security audit - wants propagation

With per-library tracking, A and C propagate while B doesn't.

## Testing Strategy

### Unit Tests

- Atomic flag operations (enable/disable)
- Build separate test shims to verify isolation

### Integration Tests (`tests/e2e-stackable-hooks`)

- Multiple shims with different priorities
- Verify hook execution order
- Test `call_real!` bypassing remaining hooks
- Test auto-propagation enabled vs disabled
- Verify per-library propagation

### Test Programs

- `test-program`: Exercises hooks on file operations
- `propagation-test`: Parent spawns child to test propagation
- `call_real_demo`: Demonstrates bypassing hooks

## Performance Considerations

### Hook Dispatch Overhead (macOS)

Per hooked function call:

1. Atomic load to check if hooks enabled (~1-2 ns)
2. Traverse linked list of hooks (N \* pointer deref)
3. Each hook's custom logic
4. Final real function call

With 3 hooks, typical overhead: ~50-100ns (vs ~10ns for direct call).

### Auto-Propagation Overhead

Per subprocess spawn:

1. Linked list traversal (M libraries, no lock)
2. String concatenation
3. Environment array duplication (K environment variables)

Typical overhead for 3 libraries, 50 env vars: ~10-20μs.
This is negligible compared to process spawn time (~1-10ms).

### Memory Footprint

Per library using stackable-hooks:

- One `PropagationNode`: ~24 bytes (3 pointers + atomic bool)
- Per hooked function: ~80-120 bytes (node + shared state)

For a library with 10 hooks: ~1KB static memory.

## Platform-Specific Notes

### macOS SIP (System Integrity Protection)

SIP prevents `DYLD_INSERT_LIBRARIES` from affecting system binaries, and on
macOS 26.5.1 the kernel also runs Apple's shells with pointer authentication
enabled, so dyld would refuse an `arm64` library in them even with SIP off.
The propagation hooks handle both without any change to the machine:

- an image that cannot take the libraries is withheld them
  (`exec_image_compat::injection_verdict`), so it runs unhooked rather than
  being killed;
- a protected binary (`/bin/*`, `/usr/bin/*`, `/sbin/*`, `/usr/sbin/*`) that
  the directory named by `AH_SANDBOX_TOOLS_DIR` has a drop-in replacement for
  in its `bin/` is executed as that replacement, with the same `argv`, and
  keeps the libraries (`src/sip_rewrite.rs`). Agent Harbor ships the
  replacements as its `sandbox-tools` package. See README.md, "macOS SIP
  Limitations and `AH_SANDBOX_TOOLS_DIR`".

### Linux seccomp

Some applications use seccomp to restrict syscalls. Hook installation may fail or
behave unexpectedly if:

- `dlopen` is blocked
- `mprotect` is restricted
- Syscalls are filtered

Test thoroughly in the target environment.

## Future Enhancements

Potential improvements:

1. **Async-signal-safe hooks**: Support hooking from signal handlers
2. **Hook statistics**: Track call counts, timing per hook
3. **Conditional hooks**: Enable/disable hooks based on runtime conditions
4. **Windows support**: Implement using Detours or similar
5. **Hot patching**: Add hooks at runtime without loading a new library

## References

- [dyld interposition documentation](https://github.com/apple-oss-distributions/dyld/blob/main/include/mach-o/dyld-interposing.h)
- [LD_PRELOAD on Linux](https://man7.org/linux/man-pages/man8/ld.so.8.html)
- [Original redhook concept](https://github.com/geofft/redhook)
- [POSIX exec family](https://pubs.opengroup.org/onlinepubs/9699919799/functions/exec.html)
- [POSIX spawn](https://pubs.opengroup.org/onlinepubs/9699919799/functions/posix_spawn.html)
