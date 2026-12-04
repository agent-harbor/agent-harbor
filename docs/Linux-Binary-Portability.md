# Linux Binary Portability

How the Linux binaries Agent Harbor ships without a package manager run on
distributions that have no Nix store. The contract — which binaries are static,
which use the host's glibc, the supported glibc floor and what the release checks —
is in [Packaging.md § Portable Tarballs](../specs/Packaging.md#3-portable-tarballs)
and [§ Supported Linux systems](../specs/Packaging.md#supported-linux-systems). This
page explains why it has that shape and how to check a build by hand.

## Why Nix-built binaries do not run elsewhere

A Nix-built ELF names a store path as its interpreter
(`/nix/store/<hash>-glibc-2.42/lib/ld-linux-x86-64.so.2`) and carries an RPATH of
store paths, neither of which exists on another distribution. It is also linked
against the glibc of the Nix package set, and a binary that uses a symbol version
newer than the host's glibc fails at start:

```
./agentharborfs-daemon: /lib/x86_64-linux-gnu/libc.so.6: version `GLIBC_2.39' not found
```

## Two ways out

- **Static musl.** `ah`, `agentharborfs-fuse`, `ah-fs-snapshots-daemon`, `oq`,
  `ah-mcp-connector` and `llm-api-proxy` are built for the `*-unknown-linux-musl`
  target and linked statically, libseccomp included. They need no C library on the
  host, so no glibc version applies to them. (`agentharborfs-fuse` still needs FUSE
  on the host.)
- **Patchelf onto the host's glibc.** Two objects cannot be static:
  `libagentharborfs_interpose_shim.so` is preloaded into the host's own processes,
  so it must use their C library, and `agentharborfs-daemon` is shipped the same
  way. Their interpreter is set to the system loader and their RPATH removed. They
  are the objects the glibc floor governs: the Metacraft
  [Linux binary compatibility floor](https://github.com/metacraft-labs/metacraft-dev-guidelines/blob/latest/policies/linux-binary-compatibility.md),
  glibc 2.31. They are linked against the Nix package set's glibc today, so they
  need glibc 2.39; [Packaging M32](../milestones/Packaging.plan.org) builds them
  against a sysroot at the floor and adds the release checks.

## Checking a build by hand

```bash
just build-portable-agentharborfs-daemon
# No Nix store paths may remain
ldd result-agentharborfs-daemon-portable/bin/agentharborfs-daemon | grep -c /nix/store   # 0
# The newest glibc symbol version it needs, to compare with the floor
objdump -T result-agentharborfs-daemon-portable/bin/agentharborfs-daemon \
  | grep -o 'GLIBC_[0-9.]*' | sort -u -V | tail -1
# A static musl binary has no interpreter at all
file result-ah-portable/bin/ah   # "statically linked"
```

`scripts/compare-portable-builds.sh` prints the same glibc requirement for every
portable binary, and the `verify-portable-*` recipes run each one in a container
without Nix.

## References

- `nix/packages.nix`: the `*-musl` and `*-portable` outputs
- `scripts/package-portable-linux-tarballs.sh`: the tarball layout
- `scripts/verify-portable-linux-tarball-contents.sh`: the layout check
