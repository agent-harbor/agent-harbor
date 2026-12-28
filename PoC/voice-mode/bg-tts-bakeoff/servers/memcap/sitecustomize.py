# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Cap this Python process's PyTorch GPU memory when BAKEOFF_GPU_MEM_CAP_GB is set.

The bake-off's GPU models share a card with other services (the speech-to-text service and an
embedding endpoint whose peak leaves only a few GB free). A model that needs more than its cap
must fail inside its own process (torch.cuda.OutOfMemoryError) instead of pushing a neighbour out
of memory. Python imports `sitecustomize` at start-up from any directory on PYTHONPATH, so putting
this directory on PYTHONPATH caps every Python process in the container, including servers that
spawn their own interpreters. The cap covers PyTorch's caching allocator only, not the CUDA
context or memory allocated outside PyTorch; the bench therefore also records the card's
memory from nvidia-smi.
See https://docs.python.org/3/library/site.html (sitecustomize) and
https://pytorch.org/docs/stable/generated/torch.cuda.set_per_process_memory_fraction.html
"""
import os
import sys

_cap = os.environ.get("BAKEOFF_GPU_MEM_CAP_GB")
if _cap:
    try:
        import torch  # noqa: PLC0415 (only when a cap is requested)
    except ImportError:
        torch = None  # a process without torch allocates no GPU memory through it
    if torch is not None and torch.cuda.is_available():
        total = torch.cuda.get_device_properties(0).total_memory
        fraction = min(1.0, float(_cap) * 1024**3 / total)
        torch.cuda.set_per_process_memory_fraction(fraction, 0)
        print(f"bakeoff memcap: {float(_cap):.1f} GB = {fraction:.3f} of device 0", file=sys.stderr)
