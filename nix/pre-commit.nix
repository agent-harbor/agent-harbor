{ inputs, lib, ... }:
{
  imports = [
    inputs.git-hooks.flakeModule
  ];

  perSystem =
    { pkgs, self', ... }:
    let
      preCommitPkgs = pkgs.extend (
        _final: prev: {
          python39Packages = prev.python3Packages;
        }
      );
      skipInNixBuild = hookName: ''
        if [ -n "''${NIX_BUILD_TOP:-}" ]; then
          echo "Skipping ${hookName} in nix build." >&2
          exit 0
        fi
      '';
      eslintBin = pkgs.writeShellScript "eslint-bin" ''
        ${skipInNixBuild "eslint"}
        exec yarn run -T eslint "$@"
      '';
      clippyBin = pkgs.writeShellScript "clippy-bin" ''
        ${skipInNixBuild "clippy"}
        exec ${self'.legacyPackages.rustToolchain}/bin/cargo clippy \
          --workspace --exclude agent-client-protocol --tests --all-targets --all-features --no-deps -- -D warnings
      '';
      webuiTypeCheckBin = pkgs.writeShellScript "webui-type-check-bin" ''
        ${skipInNixBuild "webui-type-check"}
        exec just webui-type-check
      '';
    in
    {
      pre-commit = {
        pkgs = preCommitPkgs;
        settings = {
          # Use Rust-based alternative to pre-commit:
          # https://github.com/j178/prek
          package = pkgs.prek;

          hooks = {
            nixfmt.enable = true;

            prettier = {
              enable = true;
              excludes = [
                "\\.yarn"
                "^third_party/"
              ];
              settings = {
                check = true;
                write = true;
                list-different = false;
                ignore-unknown = true;
                log-level = "warn";
              };
            };

            eslint = {
              enable = true;
              excludes = [
                ".obsidian"
                ".yarn"
                "electron-app"
                "^third_party/"
              ];
              settings = {
                binPath = eslintBin;
                extensions = "\\.[jt]s(x?)$";
              };
            };

            webui-type-check = {
              enable = true;
              name = "webui type-check";
              entry = "${webuiTypeCheckBin}";
              language = "system";
              pass_filenames = false;
              files = "^webui/.*\\.[jt]sx?$";
            };

            # Fast auto-fixers and sanity checks
            # Local replacements for common sanity checks (portable, no Python deps)
            check-merge-conflict = {
              enable = true;
              name = "check merge conflict markers";
              entry = ''
                bash -lc 'set -e; rc=0; for f in "$@"; do [ -f "$f" ] || continue; if rg -n "^(<<<<<<<|=======|>>>>>>>)" --color never --hidden --glob "!*.rej" --no-ignore-vcs -- "$f" >/dev/null; then echo "Merge conflict markers in $f"; rc=1; fi; done; exit $rc' --
              '';
              language = "system";
              pass_filenames = true;
              types = [ "text" ];
              # Exclude third-party files with header underlines that look like merge conflict markers
              excludes = [ "^third_party/detours-rs/" ];
            };

            check-added-large-files = {
              enable = true;
              name = "check added large files (>1MB)";
              entry = ''
                bash -lc 'set -e; limit="$LIMIT"; [ -z "$limit" ] && limit=1048576; rc=0; for f in "$@"; do [ -f "$f" ] || continue; sz=$(stat -c %s "$f" 2>/dev/null || stat -f %z "$f"); if [ "$sz" -gt "$limit" ]; then echo "File too large: $f ($sz bytes)"; rc=1; fi; done; exit $rc' --
              '';
              language = "system";
              pass_filenames = true;
              # Exclude vendored third-party files that exceed the size limit
              excludes = [ "^third_party/detours-rs/" ];
            };

            # Markdown: fix then lint
            markdownlint-fix = {
              enable = true;
              name = "markdownlint-cli2 (fix)";
              entry = "${pkgs.nodePackages.markdownlint-cli2}/bin/markdownlint-cli2 --fix";
              language = "system";
              pass_filenames = true;
              files = "\\.md$";
              excludes = [ "^third_party/" ];
            };

            lint-specs = {
              enable = true;
              name = "Lint Markdown specs";
              # This hook calls markdownlint-cli2 directly with pass_filenames=true,
              # so it only processes modified .md files (incremental linting for fast pre-commits).
              # The --no-globs flag disables the .markdownlint-cli2.yaml config's "specs/**/*.md" glob,
              # ensuring only the specific files passed by prek are linted.
              # The justfile's lint-specs target calls prek with --all-files for comprehensive checks.
              entry = "${pkgs.nodePackages.markdownlint-cli2}/bin/markdownlint-cli2 --no-globs";
              language = "system";
              pass_filenames = true;
              files = "\\.md$";
              excludes = [ "^third_party/" ];
            };

            # Spelling
            cspell = {
              enable = true;
              entry = lib.mkForce "${pkgs.nodePackages.cspell}/bin/cspell --no-progress --cache --config .cspell.json --exclude .obsidian/**";
              language = "system";
              pass_filenames = true;
              files = "\\.(md)$";
            };

            # Shell formatting
            shfmt = {
              enable = true;
              name = "shfmt";
              entry = lib.mkForce "${pkgs.shfmt}/bin/shfmt -w";
              language = "system";
              pass_filenames = true;
              files = "\\.(sh|bash)$";
              excludes = [ "^third_party/" ];
            };

            # TOML formatting
            taplo-fmt = {
              enable = true;
              name = "taplo fmt";
              entry = "${pkgs.taplo}/bin/taplo fmt";
              language = "system";
              pass_filenames = true;
              files = "\\.toml$";
              excludes = [ "^third_party/" ];
            };

            # Rust formatting
            rustfmt = {
              packageOverrides = {
                rustfmt = self'.legacyPackages.rustToolchain;
                cargo = self'.legacyPackages.rustToolchain;
              };
              enable = true;
              name = "cargo fmt";
              entry = "cargo fmt --";
              language = "system";
              pass_filenames = true;
              files = "\\.rs$";
              excludes = [ "^third_party/" ];
            };

            clippy = {
              enable = true;
              packageOverrides = {
                cargo = self'.legacyPackages.rustToolchain;
                clippy = self'.legacyPackages.rustToolchain;
              };
              excludes = [
                "^vendor/"
                "^third_party/"
              ];
              settings = {
                allFeatures = true;
                denyWarnings = true;
                extraArgs = "--workspace --exclude agent-client-protocol --tests --all-targets --no-deps";
                offline = false;
              };
              entry = lib.mkForce "${clippyBin}";
            };

            # License header check and insertion
            spdx-addlicense = {
              enable = true;
              name = "SPDX headers (addlicense, fix then fail-on-change)";
              language = "system";
              pass_filenames = true;
              files = ''\.(c|cc|h|hpp|hh|cpp|go|rs|py|sh|bash|zsh|js|jsx|ts|tsx|yml|yaml|toml)$'';
              excludes = [
                ".yarn"
                "next-env.d.ts"
                "^third_party/"
              ];

              # Use bash -lc so we can run a small script
              entry = ''
                bash -lc '
                set -euo pipefail
                # Run addlicense in-place on the files given by prek
                "${pkgs.addlicense}/bin/addlicense" -l AGPL-3.0-only -s=only -c "Schelling Point Labs Inc" "$@"

                # If anything changed, fail the hook (so the commit stops).
                # Users re-stage and commit again, like with formatters.
                if ! git diff --exit-code -- "$@"; then
                  echo
                  echo "addlicense inserted SPDX headers in the files above."
                  echo "Please review, stage the changes, and re-run your commit."
                  exit 1
                fi
                ' --
              '';
            };

            lychee-fast = {
              enable = false;
              name = "lychee-fast";
              entry = "lychee --no-progress --require-https --cache --config .lychee.toml";
              language = "system";
              pass_filenames = true;
              files = "\\.(md|mdx)$";
            };

            # Status file linting
            status-lint = {
              enable = true;
              name = "Lint status.org files";
              # Uses pre-built binary from nix/ah-status-lint.nix for fast execution.
              # The derivation is isolated to only ah-status-lint sources, so it caches
              # correctly across git worktrees.
              # The --skip-test-check flag avoids slow test verification on every commit.
              # Full test verification can be done via `just lint-status-files`
              entry = "${self'.packages.ah-status-lint}/bin/ah-status-lint --skip-test-check --skip-path-check";
              language = "system";
              pass_filenames = true;
              files = "\\.status\\.org$";
            };

            # Commit message linting
            commitlint = {
              enable = true;
              name = "commitlint";
              entry = ''
                bash -lc '
                ${skipInNixBuild "commitlint"}
                exec yarn run -T commitlint --edit "$@"
                ' --
              '';
              language = "system";
              stages = [ "commit-msg" ];
            };

            # Test catalog documentation linting
            # NOTE: Disabled by default because it requires:
            #   1. A nightly Rust toolchain for rustdoc JSON generation
            #   2. A pre-built test catalog (run `just build-test-catalog` first)
            # Enable this hook if you want to enforce test documentation on every commit.
            # For CI, use `just ci-lint-test-catalog` in a workflow with nightly Rust.
            test-catalog-lint = {
              enable = false;
              name = "cargo test-catalog lint";
              entry = "cargo run --bin cargo-test-catalog -- lint";
              language = "system";
              pass_filenames = false;
              files = "\\.(rs)$";
              # Only run when Rust test files change (optimization)
              # The lint requires the catalog to be pre-built for speed
            };

            # Enforce order of dependencies in `Cargo.toml`
            cargo-sort = {
              enable = true;
              name = "cargo-sort";
              entry = "${lib.getExe pkgs.cargo-sort} --grouped --workspace .";

              files = "Cargo\\.toml";
              pass_filenames = false;
              types = [ "file" ];
            };
          };

          tools = {
            # Commands invoked by hooks or scripts they call
            rubocop = lib.mkForce pkgs.rubocop;
            markdownlint-cli2 = lib.mkForce pkgs.nodePackages.markdownlint-cli2;
            just = lib.mkForce pkgs.just; # for the lint-specs hook
            rg = lib.mkForce pkgs.ripgrep; # used by check-merge-conflict
            mmdc = lib.mkForce pkgs.nodePackages."@mermaid-js/mermaid-cli"; # used by md-mermaid-check via just lint-specs
          };
        };
      };
    };
}
