# Linux Binary Portability

This document explains the approach for creating portable Linux binaries that can
run on any x86_64 Linux distribution without requiring the Nix store or specific
glibc versions.

## The Problem

Agent Harbor is developed using Nix, which provides reproducible builds and
dependency management. However, Nix-built binaries have characteristics that
make them non-portable to standard Linux systems:

### 1. Hardcoded Nix Store Paths

Nix binaries use an ELF interpreter (dynamic linker) from the Nix store:

```
$ patchelf --print-interpreter /nix/store/xxx-agentharborfs-fuse/bin/agentharborfs-fuse
/nix/store/abc123-glibc-2.42/lib/ld-linux-x86-64.so.2
```

On a standard Linux system without the Nix store, this path does not exist,
causing the binary to fail immediately:

```
$ ./agentharborfs-fuse
-bash: ./agentharborfs-fuse: No such file or directory
```

### 2. RPATH References

The RPATH embedded in Nix binaries points to Nix store paths for shared libraries:

```
$ patchelf --print-rpath /nix/store/xxx-agentharborfs-fuse/bin/agentharborfs-fuse
/nix/store/abc123-glibc-2.42/lib:/nix/store/def456-openssl-3.0/lib:...
```

### 3. Glibc Version Compatibility

NixOS unstable (which we use for development) ships a newer glibc (2.42 as of
2026). Many enterprise Linux distributions use older glibc versions:

| Distribution   | glibc Version |
| -------------- | ------------- |
| Ubuntu 20.04   | 2.31          |
| Ubuntu 22.04   | 2.35          |
| Ubuntu 24.04   | 2.39          |
| RHEL 8         | 2.28          |
| RHEL 9         | 2.34          |
| NixOS unstable | 2.42          |

Binaries built against glibc 2.42 may use symbols not present in older glibc
versions, causing runtime failures like:

```
./ah: /lib/x86_64-linux-gnu/libc.so.6: version `GLIBC_2.42' not found
```

### 4. Package Size

The NixOS bundler approach (used by M1: Nix Bundler Integration) creates fully
self-contained packages by bundling the entire Nix store closure. This results
in larger packages (~100MB+) that include all dependencies.

## The Three Approaches

We have evaluated three approaches for creating portable Linux binaries:

### Approach 1: Simple patchelf (agentharborfs-fuse)

**Best for:** Binaries with minimal runtime dependencies

For binaries that only depend on ubiquitous system libraries (glibc, libgcc_s),
we can use `patchelf` to:

1. Change the ELF interpreter to the standard path (`/lib64/ld-linux-x86-64.so.2`)
2. Remove RPATH references to the Nix store

This approach works when the binary:

- Has no external library dependencies (OpenSSL, libseccomp, etc.)
- Uses only standard glibc functions present in older versions
- Is statically linked for most dependencies

**Implementation in `nix/packages.nix`:**

```nix
agentharborfs-fuse-portable =
  pkgs.runCommand "agentharborfs-fuse-portable"
    { nativeBuildInputs = [ pkgs.patchelf ]; }
    ''
      mkdir -p $out/bin
      cp ${agentharborfs-fuse-binary}/bin/agentharborfs-fuse $out/bin/agentharborfs-fuse
      chmod +w $out/bin/agentharborfs-fuse

      # Patch the interpreter to use the standard system dynamic linker
      patchelf --set-interpreter /lib64/ld-linux-x86-64.so.2 $out/bin/agentharborfs-fuse

      # Remove rpath references to Nix store paths
      patchelf --remove-rpath $out/bin/agentharborfs-fuse || true

      chmod -w $out/bin/agentharborfs-fuse
    '';
```

**Verification:**

```bash
# Build the portable binary
just build-portable-agentharborfs-fuse

# Verify it works in a standard Ubuntu container
just verify-portable-agentharborfs-fuse
```

The verification script (`scripts/verify-portable-agentharborfs-fuse.sh`) runs the
binary in an Ubuntu 24.04 container without Nix and confirms:

- No Nix store references in `ldd` output
- No missing library dependencies
- `--version` and `--help` work correctly

**Prior art:** This approach is used for `ah-followerd` (see `nix/packages.nix`),
which runs in Ubuntu VMs for multi-OS fleet testing.

### Approach 2: Bundled Libraries (for ah CLI)

**Best for:** Binaries with complex external dependencies

For binaries like `ah` that depend on system libraries not universally available
(or at compatible versions), we bundle the required `.so` files alongside the
binary and set RPATH accordingly.

**Required libraries for `ah`:**

| Library    | Reason                                 |
| ---------- | -------------------------------------- |
| libssl     | TLS support via native-tls/openssl-sys |
| libcrypto  | Cryptographic operations via OpenSSL   |
| libseccomp | Linux sandbox seccomp-bpf filtering    |

**Implementation strategy:**

```nix
ah-portable = pkgs.runCommand "ah-portable"
  { nativeBuildInputs = [ pkgs.patchelf pkgs.autoPatchelfHook ]; }
  ''
    mkdir -p $out/bin $out/lib

    # Copy the binary
    cp ${ah-binary}/bin/ah $out/bin/ah

    # Copy required libraries
    cp ${pkgs.openssl.out}/lib/libssl.so* $out/lib/
    cp ${pkgs.openssl.out}/lib/libcrypto.so* $out/lib/
    cp ${pkgs.libseccomp.lib}/lib/libseccomp.so* $out/lib/

    # Patch interpreter and set rpath to bundled libs
    patchelf --set-interpreter /lib64/ld-linux-x86-64.so.2 $out/bin/ah
    patchelf --set-rpath '$ORIGIN/../lib' $out/bin/ah
  '';
```

The resulting package structure:

```
ah-portable/
  bin/
    ah                  # Main binary
  lib/
    libssl.so.3         # Bundled OpenSSL
    libcrypto.so.3
    libseccomp.so.2     # Bundled libseccomp
```

**Status:** Not yet implemented. See "Future Work" below.

### Approach 3: Static musl Build

**Best for:** Maximum portability, single-file distribution

Building with musl libc produces fully static binaries with no runtime dependencies.
However, this approach has blockers:

1. **libseccomp incompatibility:** The `libseccomp` crate requires glibc-specific
   functionality for seccomp-bpf. Static musl builds would require a pure-Rust
   seccomp implementation.

2. **OpenSSL complications:** While `rustls` can replace OpenSSL, the current
   `ah` crate tree uses `native-tls` which requires OpenSSL.

**Status:** Blocked. Requires migration to rustls and a pure-Rust seccomp solution.

## Current Status

| Component              | Approach          | Status |
| ---------------------- | ----------------- | ------ |
| agentharborfs-fuse     | Simple patchelf   | Done   |
| ah-followerd           | Simple patchelf   | Done   |
| ah CLI                 | Bundled libraries | Done   |
| ah-fs-snapshots-daemon | Bundled libraries | Done   |

## Completed Work

All portable binary targets have been implemented. The following work was completed:

### OpenSSL Elimination (Completed)

The workspace now uses rustls for TLS operations. The portable binaries do not
depend on OpenSSL; the only bundled library is `libseccomp.so.2` for sandbox
functionality.

### Portable Binary Packages (Completed)

All portable packages are implemented in `nix/packages.nix`:

1. `agentharborfs-fuse-portable` - Simple patchelf approach (lines 404-423)
2. `ah-portable` - Bundled libseccomp approach (lines 442-468)
3. `ah-fs-snapshots-daemon-portable` - Bundled libseccomp approach (lines 484-510)

### Release Workflow Integration (Completed)

The release workflow (`.github/workflows/release.yml`) builds all portable
binaries and creates a combined tarball for distribution:

```yaml
# Build portable binaries
- name: Build portable agentharborfs-fuse binary
  run: nix develop -c just build-portable-agentharborfs-fuse

- name: Build portable ah CLI binary
  run: nix develop -c just build-portable-ah

- name: Build portable ah-fs-snapshots-daemon binary
  run: nix develop -c just build-portable-ah-fs-snapshots-daemon

- name: Verify portable binaries
  run: |
    nix develop -c just verify-portable-agentharborfs-fuse
    nix develop -c just verify-portable-ah
    nix develop -c just verify-portable-ah-fs-snapshots-daemon
```

The tarball structure:

```
agent-harbor-portable-<version>-x86_64-linux.tar.gz
  agent-harbor-portable-x86_64-linux/
    bin/ah
    bin/agentharborfs-fuse
    bin/ah-fs-snapshots-daemon
    lib/libseccomp.so.2
```

### Verification Scripts (Completed)

Each portable binary has a dedicated verification script:

- `scripts/verify-portable-agentharborfs-fuse.sh` (177 lines)
- `scripts/verify-portable-ah.sh` (200 lines)
- `scripts/verify-portable-ah-fs-snapshots-daemon.sh` (201 lines)

## Future Considerations

### Static musl Build (Blocked)

Building fully static binaries with musl libc remains blocked by the libseccomp
dependency. A pure-Rust seccomp implementation would be required for this approach

## Glibc Version Considerations

Even with patchelf, we must ensure the binary doesn't use glibc symbols
unavailable on older distributions. Strategies:

1. **Build on an older glibc:** Use a build environment with Ubuntu 20.04's
   glibc to maximize compatibility.

2. **Symbol version auditing:** Check which glibc versions are required:

   ```bash
   objdump -T binary | grep GLIBC_ | awk '{print $NF}' | sort -u -V
   ```

3. **Graceful degradation:** Document minimum glibc requirements and provide
   fallback to the bundled Nix packages for older systems.

## Testing

### Verification Commands

```bash
# Build and verify agentharborfs-fuse portable binary
just build-portable-agentharborfs-fuse
just verify-portable-agentharborfs-fuse

# Check binary dependencies
ldd result-agentharborfs-fuse-portable/bin/agentharborfs-fuse

# Check for Nix store references
ldd result-agentharborfs-fuse-portable/bin/agentharborfs-fuse | grep -c "/nix/store"
# Should output: 0
```

### Container Testing

The verification scripts run binaries in clean Ubuntu containers to ensure they
work without Nix:

```bash
docker run --rm -v ./result-agentharborfs-fuse-portable:/test ubuntu:24.04 \
  /test/bin/agentharborfs-fuse --version
```

## References

- `nix/packages.nix` - Package definitions including portable variants
- `scripts/verify-portable-agentharborfs-fuse.sh` - Verification test suite
- `specs/Public/Packaging.status.org` - M15: Portable Linux Binaries milestone
- `specs/Public/REST-Service/Tech-Stack.md` - rustls migration guidance
- [patchelf documentation](https://github.com/NixOS/patchelf)
- [musl libc](https://musl.libc.org/)
- [rustls](https://github.com/rustls/rustls) - Pure Rust TLS implementation
