# SWE-bench (Original)

## Overview

SWE-bench is the foundational benchmark for evaluating AI coding agents on real-world GitHub issues. Created by Princeton University researchers, it measures how well LLMs can solve common software engineering challenges by generating patches that resolve actual GitHub issues.

## Key Information

| Property           | Value                                                |
| ------------------ | ---------------------------------------------------- |
| **Repository**     | <https://github.com/SWE-bench/SWE-bench>h>           |
| **Website**        | <https://swebench.com>m>                             |
| **Paper**          | [arXiv:2310.06770](https://arxiv.org/abs/2310.06770) |
| **License**        | MIT                                                  |
| **Python Version** | >=3.10                                               |
| **Task Count**     | ~2,294 (full), 500 (Verified), 300 (Lite)            |

## Benchmark Variants

| Variant                | Tasks  | Description                                              |
| ---------------------- | ------ | -------------------------------------------------------- |
| SWE-bench (Full)       | ~2,294 | Original complete dataset                                |
| SWE-bench Lite         | 300    | Subset for faster evaluation                             |
| SWE-bench Verified     | 500    | Human-validated, solvable subset (developed with OpenAI) |
| SWE-bench Multimodal   | -      | Includes visual/UI elements                              |
| SWE-bench Multilingual | -      | Non-Python languages                                     |

## Evaluation Methodology

1. Agent receives a codebase and GitHub issue description
2. Agent generates a patch (diff format)
3. Patch is applied in a Docker container
4. Repository's test suite validates the fix:
   - **FAIL_TO_PASS**: Tests that should now pass (issue is fixed)
   - **PASS_TO_PASS**: Tests that must still pass (no regressions)

## Dependencies

### Core Python Dependencies

```toml
dependencies = [
    "beautifulsoup4",      # HTML parsing
    "chardet",             # Character encoding detection
    "datasets",            # HuggingFace datasets
    "docker",              # Container management
    "ghapi",               # GitHub API client
    "GitPython",           # Git operations
    "modal",               # Cloud execution (optional)
    "pre-commit",          # Code quality hooks
    "python-dotenv",       # Environment configuration
    "requests",            # HTTP client
    "rich",                # Terminal formatting
    "tenacity",            # Retry logic
    "tqdm",                # Progress bars
    "unidiff",             # Unified diff parsing
]
```

### Optional Dependencies

```toml
# For dataset creation
datasets = ["protobuf", "sentencepiece", "tiktoken", "transformers", "openai", "anthropic", "jedi"]

# For local inference
inference = ["torch>=2.0.0", "anthropic", "jedi", "openai", "peft", "protobuf",
             "sentencepiece", "tiktoken", "transformers", "triton", "flash_attn>=2.0.0"]
```

### System Requirements

- **Docker**: Required for reproducible evaluation environments
- **Storage**: ~280GB for full SWE-bench Verified Docker images
- **Build time**: Several hours for first-time image building

## Nix Integration Assessment

### Difficulty: **Medium**

### Nixpkgs Availability

| Dependency     | In nixpkgs | Notes                                        |
| -------------- | ---------- | -------------------------------------------- |
| beautifulsoup4 | ✅         | `python3Packages.beautifulsoup4`             |
| datasets       | ✅         | `python3Packages.datasets`                   |
| docker         | ✅         | `docker` (system) + `python3Packages.docker` |
| GitPython      | ✅         | `python3Packages.GitPython`                  |
| modal          | ❌         | Not in nixpkgs, would need custom derivation |
| ghapi          | ✅         | `python3Packages.ghapi`                      |
| torch          | ✅         | `python3Packages.torch` (with CUDA variants) |
| transformers   | ✅         | `python3Packages.transformers`               |
| flash_attn     | ⚠️         | Complex CUDA dependency, tricky to package   |

### Integration Challenges

1. **Modal dependency**: The `modal` package for cloud execution is not in nixpkgs. Would require:
   - Custom derivation
   - Or: Use local Docker evaluation only (supported)

2. **Docker image building**: SWE-bench builds Docker images at runtime. Options:
   - Pre-pull images to a known location
   - Use Agent Harbor's existing Docker integration
   - Build images as part of nix build process (complex)

3. **Large storage requirements**: The benchmark needs significant disk space for Docker images

### Recommended Nix Approach

```nix
# Example addition to flake.nix
swe-bench = pkgs.python3.withPackages (ps: [
  ps.beautifulsoup4
  ps.chardet
  ps.datasets
  ps.docker
  ps.ghapi
  ps.GitPython
  ps.python-dotenv
  ps.requests
  ps.rich
  ps.tenacity
  ps.tqdm
  ps.unidiff
  # modal would need custom derivation or be optional
]);
```

## Agent Harbor Integration Opportunities

1. **Sandboxed evaluation**: Agent Harbor's sandbox could replace Docker isolation
2. **Filesystem snapshots**: CoW snapshots for faster test iteration
3. **Multi-agent parallelism**: Run multiple evaluations concurrently
4. **Session recording**: Record agent attempts for time-travel debugging

## Current Performance (2025)

| Agent            | SWE-bench Verified  |
| ---------------- | ------------------- |
| Claude Code      | 72%+                |
| OpenAI Codex CLI | ~65%                |
| Devin            | ~13.9% (autonomous) |

## References

- [SWE-bench Documentation](https://www.swebench.com/SWE-bench/)
- [OpenAI SWE-bench Verified Announcement](https://openai.com/index/introducing-swe-bench-verified/)
- [Evaluation Guide](https://www.swebench.com/SWE-bench/guides/evaluation/)
