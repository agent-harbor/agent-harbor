# Modular Nix Configuration Guidelines

This document establishes best practices for organizing Nix flake configurations using
[flake.parts](https://flake.parts/) and the [dendritic design pattern](https://github.com/mightyiam/dendritic).
These patterns promote maintainability, reusability, and clear separation of concerns in
complex Nix projects.

## Overview

### What is flake.parts?

flake.parts is a minimal framework for structuring Nix Flakes. It applies the NixOS module
system to flake configuration, enabling:

- **Modularity**: Split monolithic `flake.nix` files into focused, reusable units
- **System abstraction**: Built-in handling of the `system` parameter via `perSystem`
- **Composability**: Libraries can generate flake outputs that integrate seamlessly
- **Code reuse**: Share project logic across repositories

### What is the Dendritic Pattern?

The dendritic pattern is a Nixpkgs module system usage approach that uses a top-level
configuration to orchestrate lower-level configurations (NixOS, home-manager, nix-darwin).
Key principles:

- **File-as-module**: Every Nix file is a module that implements one feature
- **Feature-centric organization**: Organize by what things do, not what system they configure
- **Value sharing**: Lower-level configurations store as option values in the top-level setup
- **Cross-cutting concerns**: Features spanning multiple configuration classes are naturally handled

## Directory Structure

### Recommended Layout

```
project/
├── flake.nix                 # Entry point - minimal, imports modules
├── flake.lock
├── .pre-commit-config.yaml   # Pre-commit hooks (cross-platform, uses prek)
└── nix/
    ├── default.nix           # Optional: module aggregator for nix/
    ├── devshell.nix          # Development shell definition
    ├── packages.nix          # Package definitions
    ├── package-sets/         # Reusable package groupings
    │   ├── default.nix       # Imports all package-set modules
    │   ├── rust-toolchain.nix
    │   ├── python-env.nix
    │   └── tools.nix
    ├── modules/              # Reusable flake-parts modules
    │   ├── ci.nix
    │   └── documentation.nix
    └── lib/                  # Helper functions (pure Nix)
        └── utils.nix
```

### Naming Conventions

| File Type          | Naming Pattern           | Example                           |
| ------------------ | ------------------------ | --------------------------------- |
| Feature modules    | `feature-name.nix`       | `devshell.nix`, `packages.nix`    |
| Package sets       | Descriptive noun         | `rust-toolchain.nix`, `tools.nix` |
| Module aggregators | `default.nix`            | `package-sets/default.nix`        |
| Helpers/libraries  | `lib.nix` or descriptive | `lib/iso-fetchers.nix`            |

## Core Concepts

### The `perSystem` Module

`perSystem` is the primary mechanism for defining system-specific outputs. It handles
the `system` parameter automatically, eliminating repetitive multi-platform boilerplate.

```nix
# nix/packages.nix
{ inputs, lib, ... }:
{
  perSystem = { pkgs, config, ... }:
  {
    packages = {
      my-tool = pkgs.stdenv.mkDerivation { ... };
      default = config.packages.my-tool;
    };
  };
}
```

### Module Arguments

#### General Arguments (All Modules)

| Argument  | Description                                               |
| --------- | --------------------------------------------------------- |
| `config`  | Merged option definitions from all modules                |
| `options` | Option declarations and metadata                          |
| `lib`     | Nixpkgs library functions (`lib.mkIf`, `lib.types`, etc.) |

#### Top-Level Arguments

| Argument           | Description                                                      |
| ------------------ | ---------------------------------------------------------------- |
| `inputs`           | Flake inputs                                                     |
| `getSystem`        | Function: system string → perSystem config                       |
| `withSystem`       | Access perSystem module arguments within a specific system scope |
| `moduleWithSystem` | Allows modules to reference the defining flake                   |

#### Per-System Arguments

| Argument  | Description                                                       |
| --------- | ----------------------------------------------------------------- |
| `pkgs`    | Defaults to `inputs.nixpkgs.legacyPackages.${system}`             |
| `inputs'` | Flake inputs pre-filtered for current system (note the prime `'`) |
| `self'`   | Flake self pre-filtered for current system                        |
| `system`  | Current architecture/platform string                              |

### Using `legacyPackages` for Shared Data

Use `legacyPackages` to share data between modules without exposing it as flake outputs:

```nix
# nix/package-sets/tools.nix
{ ... }:
{
  perSystem = { pkgs, ... }:
  {
    legacyPackages = {
      # Package lists for devshell consumption
      aiCodingAgents = [
        pkgs.claude-code
        pkgs.goose-cli
      ];

      terminalTools = [
        pkgs.tmux
        pkgs.zellij
      ];
    };
  };
}
```

```nix
# nix/devshell.nix
{ ... }:
{
  perSystem = { config, pkgs, ... }:
  let
    inherit (config.legacyPackages) aiCodingAgents terminalTools;
  in
  {
    devShells.default = pkgs.mkShell {
      buildInputs = aiCodingAgents ++ terminalTools;
    };
  };
}
```

### Cross-System Access with `withSystem`

When top-level configurations need `perSystem` packages:

```nix
{ inputs, withSystem, ... }:
{
  flake.nixosConfigurations.myHost = inputs.nixpkgs.lib.nixosSystem {
    system = "x86_64-linux";
    modules = [
      ({ pkgs, ... }: {
        environment.systemPackages = withSystem "x86_64-linux" ({ config, ... }:
          [ config.packages.my-tool ]
        );
      })
    ];
  };
}
```

## Best Practices

### Module Organization

#### DO: Organize by Feature, Not by System Type

```nix
# GOOD: Feature-centric organization
nix/
├── development.nix       # Dev tools for all systems
├── testing.nix           # Test infrastructure
└── ci.nix                # CI-specific configuration
```

```nix
# AVOID: System-centric organization
nix/
├── linux.nix
├── darwin.nix
└── common.nix
```

#### DO: Keep Modules Focused

Each module should implement one coherent feature:

```nix
# nix/packages.nix - Only package definitions
{ ... }:
{
  perSystem = { pkgs, self', ... }:
  {
    packages.my-tool = pkgs.rustPlatform.buildRustPackage {
      pname = "my-tool";
      version = "0.1.0";
      src = ../.;
      cargoLock.lockFile = ../Cargo.lock;
    };
  };
}
```

#### DO: Use Module Aggregators

Create `default.nix` files to compose related modules:

```nix
# nix/package-sets/default.nix
{ ... }:
{
  imports = [
    ./rust-toolchain.nix
    ./python-env.nix
    ./tools.nix
  ];
}
```

### Input Management

#### DO NOT: Assume Inputs Are Present

Users control which inputs they include. Write defensive code:

```nix
# GOOD: Check for input existence
{ inputs, lib, ... }:
{
  perSystem = { pkgs, ... }:
  {
    packages = lib.optionalAttrs (inputs ? some-optional-input) {
      optional-pkg = inputs.some-optional-input.packages.${pkgs.system}.default;
    };
  };
}
```

#### DO NOT: Traverse Inputs

Never scan through `inputs` or recurse into transitive dependencies:

```nix
# BAD: Don't do this
perSystem = { pkgs, ... }:
  lib.mapAttrs (_: input: input.packages.${pkgs.system}) inputs;

# GOOD: Reference specific inputs explicitly
perSystem = { inputs', ... }:
{
  packages.foo = inputs'.foo-flake.packages.default;
};
```

### Naming and Namespacing

#### DO: Use Module-Specific Namespaces

Avoid option collisions by namespacing under module-specific identifiers:

```nix
# GOOD: Namespaced options
perSystem.treefmt.programs.nixfmt.enable = true;
perSystem.myModule.enableFeature = true;

# BAD: Generic names that might collide
perSystem.programs.nixfmt.enable = true;
perSystem.enableFeature = true;
```

### Platform-Specific Configuration

Handle platform differences cleanly within `perSystem`:

```nix
{ ... }:
{
  perSystem = { pkgs, lib, ... }:
  let
    hostIsLinux = pkgs.stdenv.hostPlatform.isLinux;
    hostIsDarwin = pkgs.stdenv.hostPlatform.isDarwin;
  in
  {
    legacyPackages = {
      # Cross-platform packages
      commonTools = [ pkgs.git pkgs.curl ];

      # Platform-specific packages
      linuxTools = lib.optionals hostIsLinux [
        pkgs.docker
        pkgs.libseccomp
      ];

      darwinTools = lib.optionals hostIsDarwin [
        pkgs.lima
        pkgs.darwin.apple_sdk.frameworks.Security
      ];
    };
  };
}
```

## Advanced Patterns

### Defining Modules in Separate Files

When you need access to flake context in separate files, use one of these patterns:

#### Pattern 1: Factor Out with Options

Define options in the separate file, supply values from the flake:

```nix
# nix/modules/my-module.nix
{ lib, config, ... }:
{
  options.myModule = {
    package = lib.mkOption {
      type = lib.types.package;
      description = "The package to use";
    };
  };

  config = {
    # Use config.myModule.package
  };
}
```

```nix
# flake.nix
{
  imports = [ ./nix/modules/my-module.nix ];

  perSystem = { pkgs, ... }: {
    myModule.package = pkgs.hello;
  };
}
```

#### Pattern 2: Using `importApply`

Pass context directly to module files:

```nix
# nix/modules/my-module.nix
{ localFlake, withSystem }:
{ lib, config, ... }:
{
  # Can reference localFlake and withSystem here
}
```

```nix
# flake.nix
let
  myModule = import ./nix/modules/my-module.nix {
    localFlake = self;
    inherit withSystem;
  };
in
{
  imports = [ myModule ];
}
```

### Creating Reusable Flake Modules

Expose modules for other flakes to consume:

```nix
# flake.nix
{
  outputs = inputs@{ flake-parts, ... }:
    flake-parts.lib.mkFlake { inherit inputs; } {
      flake.flakeModules.default = ./nix/modules/reusable.nix;
      flake.flakeModules.feature-x = ./nix/modules/feature-x.nix;
    };
}
```

Consumers import via:

```nix
# consumer/flake.nix
{
  inputs.provider.url = "github:org/provider";

  outputs = inputs@{ flake-parts, provider, ... }:
    flake-parts.lib.mkFlake { inherit inputs; } {
      imports = [ provider.flakeModules.default ];
    };
}
```

### Using `deferredModule` for Multi-System Configs

The dendritic pattern often uses `deferredModule` to store configurations:

```nix
{ lib, config, ... }:
{
  options.nixosModules = lib.mkOption {
    type = lib.types.attrsOf lib.types.deferredModule;
    default = {};
    description = "NixOS modules to be applied across configurations";
  };

  config.flake.nixosConfigurations = lib.mapAttrs (name: cfg:
    lib.nixosSystem {
      modules = builtins.attrValues config.nixosModules ++ [ cfg ];
    }
  ) config.machines;
}
```

## Debugging

### Enable Debug Mode

Add `debug = true;` to inspect configuration in `nix repl`:

```nix
# flake.nix
{
  outputs = inputs@{ flake-parts, ... }:
    flake-parts.lib.mkFlake { inherit inputs; } {
      debug = true;
      systems = [ "x86_64-linux" "aarch64-darwin" ];
      # ...
    };
}
```

### Inspection Commands

```bash
# Enter repl
nix repl

# Load flake
:lf .

# Inspect current system config
currentSystem.allModuleArgs.pkgs.stdenv.hostPlatform.system

# Inspect specific system
debug.allSystems.x86_64-linux.allModuleArgs

# Find option sources
currentSystem.options.packages.files
debug.options.systems.files

# View declared systems
debug.systems
```

## Migration Guide

### From Monolithic flake.nix

1. **Identify concerns**: Group related code (packages, devshells, CI, etc.)
2. **Extract modules**: Create files in `nix/` for each concern
3. **Update flake.nix**: Replace inline code with imports
4. **Share via legacyPackages**: Move shared data structures
5. **Test incrementally**: Verify each extraction works

### Checklist

- [ ] Flake.nix only contains imports, systems, and inputs
- [ ] Each module file has a single, clear purpose
- [ ] Platform-specific code uses `lib.optionals` patterns
- [ ] Shared data flows through `legacyPackages` or options
- [ ] No traversal of `inputs` attribute set
- [ ] Option names are namespaced to avoid collisions
- [ ] Debug mode can be enabled for troubleshooting

## References

- [flake.parts Documentation](https://flake.parts/)
- [flake.parts Options Reference](https://flake.parts/options/flake-parts.html)
- [flake.parts Best Practices](https://flake.parts/best-practices-for-module-writing.html)
- [Dendritic Pattern](https://github.com/mightyiam/dendritic)
- [vic/import-tree](https://github.com/vic/import-tree) - Automatic module discovery
- [vic/flake-aspects](https://github.com/vic/flake-aspects) - Aspect-oriented configuration
- [NixOS Module System Tutorial](https://nix.dev/tutorials/module-system/)
- [Blog: Refactoring Infrastructure as Code](https://not-a-number.io/2025/refactoring-my-infrastructure-as-code-configurations/)
