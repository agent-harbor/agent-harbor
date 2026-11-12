# stackable-hooks

Process-level function interposition library for Unix systems, providing
stackable hook dispatch and automatic propagation to child processes.

## Features

- **Stackable dispatch** – Multiple libraries can hook the same function,
  and all hooks execute in priority order
- **Dead-strip proof** – Works reliably even with aggressive linker optimizations
- **Auto-propagation** – Per-library control over propagating hooks to child processes
- **Cross-platform** – Supports macOS (via `DYLD_INSERT_LIBRARIES`) and Linux (via `LD_PRELOAD`)

## Usage

Add to your `Cargo.toml`:

```toml
[dependencies]
stackable-hooks = { workspace = true }
ctor = "0.2"

[lib]
crate-type = ["cdylib"]
```

### Basic Hook

```rust
use stackable_hooks::hook;

hook! {
    unsafe fn write(
        fd: libc::c_int,
        buf: *const libc::c_void,
        len: libc::size_t
    ) -> libc::ssize_t => my_write {
        // Call the next hook in the chain (or the real function)
        let result = stackable_hooks::call_next!(fd, buf, len);

        // Your custom logic here
        if result > 0 {
            log_write(fd, buf, result as usize);
        }

        result
    }
}
```

### Priority Hooks

Control execution order with priorities (lower numbers execute first):

```rust
hook! {
    priority: 10,
    unsafe fn open(
        path: *const libc::c_char,
        flags: libc::c_int
    ) -> libc::c_int => my_open {
        stackable_hooks::call_next!(path, flags)
    }
}
```

### Attaching to Existing Dispatch

When another crate (such as the built-in auto-propagation hooks) already
defines the interposed symbol, use `hook!` to register additional logic
without redefining the exported function. This avoids duplicate symbol
definitions on Linux while keeping macOS behavior identical.

```rust
hook! {
    priority: 5,
    unsafe fn execve(
        pathname: *const libc::c_char,
        argv: *const *mut libc::c_char,
        envp: *const *mut libc::c_char
    ) -> libc::c_int => my_execve_observer {
        log_spawn(pathname);
        stackable_hooks::call_next!(pathname, argv, envp)
    }
}
```

### Calling Through the Chain

- `call_next!(args...)` - Calls the next hook in the chain, or the real function if no more hooks
- `call_real!(function_name, args...)` - Bypasses all remaining hooks and calls the original function directly

**Important:** `call_real!` can be called from **anywhere** in your code, not just inside hooks:

```rust
use stackable_hooks::call_real;

// From application code - bypasses all hooks
unsafe {
    let result = call_real!(read, fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len());
}
```

This is useful when you need to call the original function without triggering hooks, for example:

- Performance-critical paths that should bypass instrumentation
- Avoiding recursion when hooks internally need to call the same function
- Testing or debugging scenarios

### Controlling Hook Execution (macOS & Linux)

You can dynamically enable or disable all hooks at runtime:

```rust
// Disable all hooks temporarily
stackable_hooks::disable_hooks();

// ... perform operations without any hook interception ...

// Re-enable hooks
stackable_hooks::enable_hooks();
```

When hooks are disabled, all hooked functions call the original system functions directly.
This is useful for:

- Performance-critical sections where hook overhead is unacceptable
- Cleanup or shutdown sequences
- Debugging or troubleshooting

This API is available on both macOS (`DYLD_INSERT_LIBRARIES`) and Linux
(`LD_PRELOAD`). Hooks are enabled automatically during library initialization.
When disabled, calls immediately fall through to the original system functions.

## Auto-Propagation

Each library can independently choose whether to propagate to child processes.
This is useful for ensuring hooks apply across an entire process tree.

```rust
#[ctor::ctor]
fn init() {
    // Enable propagation for THIS library only
    stackable_hooks::enable_auto_propagation();
}
```

When enabled:

- Your library's path is registered in a shared registry
- Subprocess spawning functions (`execve`, `posix_spawn`, etc.) are hooked at low priority
- Only libraries that opted in are added to `LD_PRELOAD`/`DYLD_INSERT_LIBRARIES` for child processes
- Other libraries can independently choose their propagation preference

To disable:

```rust
stackable_hooks::disable_auto_propagation();
```

### Propagation Hook Configuration

- `propagation-hooks` (enabled by default) builds the low-priority subprocess
  hooks that keep `LD_PRELOAD`/`DYLD_INSERT_LIBRARIES` in sync for children.
- `propagation-hooks-env-control` (opt-in) enables a runtime guard that honors
  the `STACKABLE_PROPAGATION_HOOKS` environment variable. Set it to `0`, `false`,
  or `off` to disable the propagation hooks without rebuilding; omit it or set
  any other value to keep propagation enabled.

## Injecting Your Library

### macOS

```bash
DYLD_INSERT_LIBRARIES=/path/to/your/lib.dylib ./your-program
```

#### macOS SIP Limitations and `AH_SANDBOX_TOOLS_DIR`

On macOS, **System Integrity Protection (SIP)** strips `DYLD_INSERT_LIBRARIES` from
binaries located in protected directories (`/bin`, `/usr/bin`, `/sbin`, etc.). This
means that when your hooked process spawns a child process using a SIP-protected
binary (e.g., `/bin/cat`, `/usr/bin/env`), the hooks will not propagate to that child.

With SIP disabled those binaries honour `DYLD_*`, but most of them are `arm64e` images
the kernel runs with pointer authentication enabled, and dyld terminates them rather
than load an `arm64` library. The propagation hooks never propagate into an image that
cannot take the libraries (`exec_image_compat`). Before macOS 26.5.1 the shells and plugin
hosts (`/bin/bash`, `/bin/zsh`, `perl`, …) ran with pointer authentication disabled and kept
them; on macOS 26.5.1 the kernel enables it for `/bin/sh`, `/bin/bash`, `/bin/zsh` and `perl`
as well. Either way the answer is the same: the drop-in replacements below, which this crate
executes in place of the protected binaries. A protected binary without a replacement is
withheld the libraries, and what it executes runs unhooked.

A `#!/usr/bin/env NAME` script (how npm installs Node.js tools) is executed through `NAME`
directly — `[NAME, script, args…]`, what `env` would run — when `NAME`, found in the
script's `PATH`, takes the libraries (`env_script_rewrite`): otherwise `/usr/bin/env` would
stand between the traced process and the interpreter and drop them. Only when that is exactly
what would happen untraced: the `#!` line as the kernel reads it, no `\r`, an executable script
on an executable file system, not set-ID; anything else is left alone.

The propagation hooks therefore execute **drop-in replacements** for the protected binaries:
set the `AH_SANDBOX_TOOLS_DIR` environment variable to a directory whose `bin/` holds
plain-`arm64`, Nix-compiled (non-SIP) equivalents of common Unix utilities. Agent Harbor
ships one, the `sandbox-tools` package (`nix/packages.nix`; `sandbox-tools-portable` in the
macOS app bundle), and its launchers hand it to everything they inject
(`exec_image_compat::sandbox_tools_dir` finds it; specs/Command-Execution-Tracing.md § 7):

```bash
export AH_SANDBOX_TOOLS_DIR=/path/to/sandbox-tools
DYLD_INSERT_LIBRARIES=/path/to/your/lib.dylib ./your-program
```

When this variable is set, the propagation hooks will automatically rewrite paths
to SIP-protected binaries (like `/bin/bash`, `/bin/cat`, `/usr/bin/env`) to their
non-SIP equivalents in the sandbox-tools directory. This ensures that
`DYLD_INSERT_LIBRARIES` is preserved and hooks propagate correctly throughout the
entire process tree.

The sandbox-tools directory typically contains non-SIP versions of:

- `bash` (bashInteractive)
- `coreutils` (cat, ls, cp, mv, etc.)
- `findutils` (find, xargs)
- `grep`, `sed`, `awk`
- `tar`, `gzip`, `xz`
- `git`

There is no replacement for `zsh` or `dash`. `/usr/bin/env` executed directly is replaced by
coreutils' `env`; a `#!/usr/bin/env NAME` script is handled as above. A launcher that starts
a protected binary itself, before any hook runs, substitutes the replacement by the same rule
(`exec_image_compat::sip_replacement`).

**Note:** This workaround is only necessary on macOS. Linux does not have SIP
restrictions, so `LD_PRELOAD` propagates normally to all child processes regardless
of their location.

### Linux

```bash
LD_PRELOAD=/path/to/your/lib.so ./your-program
```

## License

BSD 2-Clause License. See [COPYING](COPYING) for details.

Original interposition concept inspired by similar libraries in the ecosystem.
Extended with stackable dispatch, auto-propagation, and macOS optimizations.
