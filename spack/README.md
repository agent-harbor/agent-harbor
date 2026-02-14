# Spack environment (first milestone)

This folder contains a Spack environment intended to mirror the Nix dev shell
enough to run `just test-rust` on Windows ARM64, using Spack-managed tools.

Pinned versions (from `nix eval` in the Nix flake):

- rust@1.92.0
- nodejs@24.13.0
- cargo-nextest@0.9.124
- just@1.46.0

## Usage

From the repo root (use Python 3.12 for Spack on Windows ARM64):

```bash
$py = "C:\Users\zahary\AppData\Local\Programs\Python\Python312-arm64\python.exe"
& $py C:\spack\bin\spack -e spack env activate -d spack
& $py C:\spack\bin\spack -e spack concretize -f
& $py C:\spack\bin\spack -e spack install
```

This will generate `spack/spack.lock`. Keep it committed so the toolchain is pinned.

Then run:

```bash
just test-rust
```

## Notes

- `cargo-nextest` is installed via cargo (Spack doesn't provide a package):

```bash
cargo install --locked cargo-nextest --version 0.9.124
```

- Additional native deps may be required by specific Rust crates. Start with the base
  list in `spack.yaml` and add as needed.

## Local Spack repo overrides

This repo ships a local Spack package repository with version pins that are ahead of
Spack's builtin recipes:

- `spack/repo/spack_repo/agent_harbor/packages/node_js/package.py` (adds 24.13.0)
- `spack/repo/spack_repo/agent_harbor/packages/just/package.py` (adds 1.46.0)

The environment registers it via:

```
spack:
  repos:
  - ./repo/spack_repo/agent_harbor
```

## Binary cache setup (required on Windows)

Spack currently cannot build several dependencies on Windows ARM64 from source
(`rust` bootstrap and autotools-based dependencies pulled by `node-js`).
To stay Spack-managed without externals, use a buildcache of prebuilt binaries.

### Cache producer

1. Pick a cache location:
   - Local filesystem mirror
   - HTTP(S) server
   - S3 / Azure / GCS (via Spack mirror support)
2. Add the mirror:

```bash
spack mirror add ah-cache <mirror-url-or-path>
```

3. Build and push:

```bash
spack -e spack install
spack buildcache create --signed --only=package --specs-file spack.lock
spack buildcache push -f ah-cache
```

4. Export and distribute signing keys:

```bash
spack buildcache keys --export
```

### Cache consumer

1. Add the mirror and install keys:

```bash
spack mirror add ah-cache <mirror-url-or-path>
spack buildcache keys --install
```

2. Install using the cache:

```bash
spack -e spack install
```

If a package is not present in the cache, Spack will try to build it locally.
On Windows ARM64, that currently fails for the toolchain above unless you supply
prebuilt binary recipes.
