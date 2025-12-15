# SWE-bench Pro

## Overview

SWE-bench Pro is Scale AI's challenging benchmark explicitly designed for **long-horizon software engineering tasks**. It addresses limitations of the original SWE-bench by requiring substantial, multi-file modifications and including contamination-resistant tasks from GPL copyleft and proprietary codebases.

**Key differentiator**: Tasks require hours to days for professional engineers, with average patches spanning 107+ lines across 4+ files.

## Key Information

| Property                   | Value                                                                                                       |
| -------------------------- | ----------------------------------------------------------------------------------------------------------- |
| **Repository**             | <https://github.com/scaleapi/SWE-bench_Pro-os>s>                                                            |
| **HuggingFace**            | <https://huggingface.co/datasets/ScaleAI/SWE-bench_Pro>o>                                                   |
| **Paper**                  | [SWE-bench Pro PDF](<https://static.scale.com/uploads/654197dc94d34f66c0f5184e/SWEAP_Eval_Scale%20(9).pdf>) |
| **Public Leaderboard**     | <https://scale.com/leaderboard/swe_bench_pro_public>c>                                                      |
| **Commercial Leaderboard** | <https://scale.com/leaderboard/swe_bench_pro_commercial>l>                                                  |
| **Total Tasks**            | 1,865                                                                                                       |
| **Languages**              | Multi-language (Go, Python, TypeScript, etc.)                                                               |

## Dataset Composition

| Split          | Tasks | Repositories | Access              |
| -------------- | ----- | ------------ | ------------------- |
| **Public**     | 731   | 11           | Open                |
| **Held-out**   | 858   | 12           | Restricted          |
| **Commercial** | 276   | 18           | Private/proprietary |

### Task Complexity

- **Minimum change**: 10 lines of code
- **Average patch size**: 107.4 lines
- **Average files modified**: 4.1 files
- **100+ tasks**: Require 100+ lines of modification

### Repository Categories

- Business applications
- B2B services
- Developer tools
- Multiple programming languages

## Anti-Contamination Measures

SWE-bench Pro addresses data contamination through:

1. **GPL copyleft repositories**: Legal barriers to training inclusion
2. **Proprietary codebases**: Access restrictions prevent contamination
3. **Substantial modifications only**: No trivial 1-10 line edits
4. **Held-out evaluation sets**: Separate from public data

## Current Performance (2025)

| Model           | Public Set | Commercial Set |
| --------------- | ---------- | -------------- |
| GPT-5           | 23.1%      | 14.9%          |
| Claude Opus 4.1 | 22.7%      | 17.8%          |
| GPT-4o          | 4.9%       | -              |
| Qwen-3 32B      | 3.4%       | -              |

**Key insight**: Even frontier models score below 25%, demonstrating the benchmark's difficulty.

### Performance by Language

- **Go, Python**: Higher resolution rates (some models >30%)
- **JavaScript, TypeScript**: More varied, often lower

## Repository Structure

```
SWE-bench_Pro-os/
├── dockerfiles/
│   ├── base_dockerfile/
│   └── instance_dockerfile/
├── run_scripts/           # Per-instance test scripts
│   └── {instance_id}/
│       ├── run_script.sh
│       └── parser.py
├── helper_code/
│   ├── gather_patches.py
│   └── image_uri.py
├── swe_bench_pro_eval.py  # Main evaluation script
├── SWE-agent/             # Git submodule for agent scaffold
└── mini-swe-agent/        # Lightweight agent implementation
```

## Dependencies

### Evaluation Script Dependencies

```python
# From swe_bench_pro_eval.py
import modal          # Cloud execution (optional)
import docker         # Container management (optional)
import pandas         # Data analysis
from tqdm import tqdm # Progress bars
```

### Execution Requirements

1. **Docker**: Pre-built images on Docker Hub (`jefzda/sweap-images`)
2. **Modal**: For scalable cloud evaluation (optional)
3. **Local Docker**: Alternative to Modal for local runs

### SWE-Agent Scaffold

The repository includes SWE-agent as a git submodule:

```bash
# Install SWE-agent for patch generation
cd SWE-agent
# Follow setup in submodule README
```

### Pre-built Docker Images

Images available at: `jefzda/sweap-images:{repo_base}.{repo_name}-{hash}`

Example:

```
jefzda/sweap-images:gravitational.teleport-gravitational__teleport-82185f232ae8974258397e121b3bc2ed0c3729ed-v626ec2a48416b10a88641359a169d99e935ff03
```

## Nix Integration Assessment

### Difficulty: **Medium**

### Nixpkgs Availability

| Dependency | In nixpkgs | Notes                          |
| ---------- | ---------- | ------------------------------ |
| docker     | ✅         | `docker`                       |
| pandas     | ✅         | `python3Packages.pandas`       |
| tqdm       | ✅         | `python3Packages.tqdm`         |
| modal      | ❌         | Not in nixpkgs (cloud service) |

### Integration Challenges

1. **Pre-built Docker images**: SWE-bench Pro relies heavily on pre-built Docker images from Docker Hub. Options:
   - Pull images during setup
   - Cache images locally
   - Rebuild from Dockerfiles (complex)

2. **Modal for scaling**: Cloud execution via Modal is optional; local Docker works

3. **Multi-language runtimes**: Tasks span Go, Python, TypeScript - need multiple toolchains in images

### Recommended Nix Approach

```nix
# SWE-bench Pro evaluation environment
swe-bench-pro-env = pkgs.python3.withPackages (ps: [
  ps.docker
  ps.pandas
  ps.tqdm
  ps.pyyaml
  # Optional: ps.datasets for loading from HuggingFace
]);

# System dependencies
swe-bench-pro-system = pkgs.mkShell {
  buildInputs = [
    pkgs.docker
    pkgs.git
    # For SWE-agent scaffold:
    pkgs.just  # Task runner
  ];
};
```

### Local Execution (No Modal)

```bash
python swe_bench_pro_eval.py \
    --raw_sample_path=swe_bench_pro_full.csv \
    --patch_path=patches.json \
    --output_dir=results/ \
    --scripts_dir=run_scripts \
    --use_local_docker=true \
    --num_workers=4
```

## Agent Harbor Integration Opportunities

SWE-bench Pro is **highly relevant** for Agent Harbor:

### 1. Long-Horizon Task Validation

Agent Harbor's "fire-and-forget" autonomous mode is designed for exactly these long-horizon tasks. Strong SWE-bench Pro results would validate the product's core value proposition.

### 2. Multi-File Workspace Management

Tasks requiring 4+ file modifications align with Agent Harbor's workspace snapshot and branching capabilities.

### 3. Time-Travel for Multi-Hour Tasks

When agents spend hours on a task and go wrong, Agent Harbor's session forking enables:

- Identifying the divergence point
- Branching with corrective instructions
- Avoiding full re-runs

### 4. Multi-Language Support

SWE-bench Pro's language diversity (Go, Python, TS) validates Agent Harbor's language-agnostic approach.

### 5. Sandbox Security

Long-running autonomous agents need strong isolation - Agent Harbor's sandbox prevents damage during extended sessions.

## Evaluation Workflow

```bash
# 1. Generate patches with your agent
python run_agent.py --model claude-sonnet-4-5 --output patches/

# 2. Gather patches into single file
python helper_code/gather_patches.py \
    --directory patches/ \
    --prefix claude-sonnet \
    --output claude_patches.json

# 3. Run evaluation
python swe_bench_pro_eval.py \
    --raw_sample_path=swe_bench_pro_full.csv \
    --patch_path=claude_patches.json \
    --output_dir=results/ \
    --scripts_dir=run_scripts \
    --num_workers=100 \
    --dockerhub_username=jefzda
```

## Comparison with SWE-bench Original

| Aspect                 | SWE-bench     | SWE-bench Pro  |
| ---------------------- | ------------- | -------------- |
| **Avg. patch size**    | ~20 lines     | 107.4 lines    |
| **Files per task**     | 1-2           | 4.1 average    |
| **Time to solve**      | Minutes-hours | Hours-days     |
| **Languages**          | Python        | Multi-language |
| **Top performance**    | 72%+          | <25%           |
| **Contamination risk** | Higher        | Lower          |

## Limitations

1. **Docker dependency**: Requires pulling/building many Docker images
2. **Storage requirements**: Each image can be several GB
3. **Compute costs**: Modal usage incurs cloud costs
4. **Held-out access**: Full benchmark requires Scale AI relationship

## References

- [Scale AI SWE-bench Pro Research](https://scale.com/research/swe_bench_pro)
- [Paper (PDF)](<https://static.scale.com/uploads/654197dc94d34f66c0f5184e/SWEAP_Eval_Scale%20(9).pdf>)
- [arXiv](https://arxiv.org/abs/2509.16941)
- [OpenReview Discussion](https://openreview.net/forum?id=9R2iUHhVfr)
- [GitHub Repository](https://github.com/scaleapi/SWE-bench_Pro-os)
