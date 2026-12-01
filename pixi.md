# Pixi Environment (Windows ARM64)

This repo tracks a Pixi environment in `pixi.toml` with a pinned lockfile in
`pixi.lock`.
Shared versions are tracked in `scripts/windows-devenv/toolchain-versions.env` and mirrored here where possible.

## Why Pixi here?

- Provides a second, reproducible toolchain alongside Spack.
- Enables side-by-side comparisons of dependency versions and behavior.

## Install (ARM64 Pixi)

`./scripts/bootstrap-windows-devenv.sh --devenv pixi` installs the Pixi release pinned there
(`PIXI_VERSION`) for the host's architecture and then the environment. The x64 Pixi binary
reports `Platform: win-64` and cannot resolve `win-arm64` packages, so an ARM64 host needs the
ARM64 binary, which the script selects. By hand, install the same pinned release:

```powershell
$pixiVersion = (Select-String -Path scripts\bootstrap-windows-devenv.sh -Pattern '^PIXI_VERSION="(.+)"').Matches[0].Groups[1].Value
$pixiZip = "$env:TEMP\pixi-aarch64-pc-windows-msvc.zip"
Invoke-WebRequest -Uri "https://github.com/prefix-dev/pixi/releases/download/v$pixiVersion/pixi-aarch64-pc-windows-msvc.zip" -OutFile $pixiZip

$pixiDest = "C:\Tools\pixi-aarch64"
New-Item -ItemType Directory -Force -Path $pixiDest | Out-Null
Expand-Archive -Path $pixiZip -DestinationPath $pixiDest -Force
```

## Install environment

```powershell
& "C:\Tools\pixi-aarch64\pixi.exe" install --manifest-path pixi.toml
```

## Verify

```powershell
& "C:\Tools\pixi-aarch64\pixi.exe" run --manifest-path pixi.toml verify-rust
& "C:\Tools\pixi-aarch64\pixi.exe" run --manifest-path pixi.toml verify-node
& "C:\Tools\pixi-aarch64\pixi.exe" run --manifest-path pixi.toml verify-ninja
& "C:\Tools\pixi-aarch64\pixi.exe" run --manifest-path pixi.toml verify-openssl
& "C:\Tools\pixi-aarch64\pixi.exe" run --manifest-path pixi.toml just-version
& "C:\Tools\pixi-aarch64\pixi.exe" run --manifest-path pixi.toml verify-nextest
```

To build with an external Clang toolchain:

```powershell
pixi run build-rust
```

## Windows ARM64 compiler note

Conda-forge does not ship `clang`/`lld` for `win-arm64`, so Rust crates that compile
C/C++ (like `ring`) require an external compiler. On Windows ARM64, install MSYS2 and
use its `clangarm64` toolchain:

```bash
pacman -Suy
pacman -S mingw-w64-clang-aarch64-clang
```

Ensure `/clangarm64/bin` is on your PATH before running `cargo build`.

## Notes

- Pixi pins Rust 1.92.0 and Node.js 24.12.0 in `pixi.lock`.
- Spack currently pins Node.js 24.13.0, so Pixi is one patch version behind.
- `just` is installed via `cargo install --locked` into `.pixi/bin/bin`.
- `cargo-nextest` is installed via a pinned binary download (see `scripts/install-cargo-nextest.ps1`).
- On Windows, `just` uses `./scripts/pixi-env.ps1` as its shell to ensure the Pixi environment
  and `.pixi/bin/bin` are on `PATH`. This makes `just test-rust` work with the Pixi-installed
  `cargo-nextest`.
