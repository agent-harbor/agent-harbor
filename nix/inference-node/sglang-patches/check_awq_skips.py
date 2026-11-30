# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Checks, without a GPU, which layers SGLang's AWQ configs keep unquantized.

The catalog's AWQ checkpoint for Qwen3.6-35B-A3B lists the modules it keeps
unquantized in `quantization_config.modules_to_not_convert`, by their
checkpoint names: the separate projections (`q_proj`, `gate_proj`, ...).
SGLang builds fused layers from them (`qkv_proj`, `gate_up_proj`,
`in_proj_qkvz`), and unpatched SGLang 0.5.23 quantizes a fused layer even
when all of its shards are listed, so the checkpoint's plain weights have no
parameter to load into (agent-harbor issue 2026-11-30, "SGLang 0.5.23's AWQ
path quantizes the layers the Qwen3.6 AWQ checkpoint keeps unquantized").

The configs are built the way SGLang's loader builds them
(`model_loader/weight_utils.py`, `get_quant_config`): the checkpoint's
quantization section plus the model class's `packed_modules_mapping`. The
prefixes are the model's own layer prefixes, which use the same
`model.language_model.layers.N` form as the checkpoint.

Run it with the SGLang environment's Python and an empty environment; it
fails on unpatched SGLang and passes with
`sglang-52304-awq-fused-shards.patch`, the backport of upstream's fix
(sgl-project/sglang#52304). Upstream's own unit tests for that fix cover
other models' layouts; this check pins the catalog checkpoint's.

One stub: `verify_marlin_supported`, which `AWQMarlinConfig.__init__` calls,
is replaced by a no-op. On a host without a GPU Marlin supports no weight
type, so the constructor would refuse before any skip decision is made; the
decision itself does not depend on the device, and the kernel support it
verifies is exercised by a real start on a GPU host.
"""

import sys

import sglang.srt.layers.quantization.awq.awq as awq_module
from sglang.srt.layers.quantization.awq.awq import (
    AWQConfig,
    AWQMarlinConfig,
    is_layer_skipped_awq,
)

LAYER = "model.language_model.layers.7"

# Qwen3_5ForCausalLM.packed_modules_mapping in SGLang 0.5.23
# (sglang/srt/models/qwen3_5.py); written out here so the check does not
# import the model module, which needs a GPU-capable distributed setup.
PACKED = {
    "qkv_proj": ["q_proj", "k_proj", "v_proj"],
    "gate_up_proj": ["gate_proj", "up_proj"],
    "in_proj_qkvz": ["in_proj_qkv", "in_proj_z"],
    "in_proj_ba": ["in_proj_b", "in_proj_a"],
}

# A representative subset of the checkpoint's modules_to_not_convert: the
# shared expert, the attention projections of a full-attention layer and the
# linear-attention projections.
NOT_CONVERTED = [
    f"{LAYER}.mlp.shared_expert.gate_proj",
    f"{LAYER}.mlp.shared_expert.up_proj",
    f"{LAYER}.mlp.shared_expert.down_proj",
    f"{LAYER}.mlp.shared_expert_gate",
    # MoE AWQ checkpoints keep the router unquantized too; its name is a
    # prefix of gate_up_proj's and must not decide for the shared expert.
    f"{LAYER}.mlp.gate",
    f"{LAYER}.self_attn.q_proj",
    f"{LAYER}.self_attn.k_proj",
    f"{LAYER}.self_attn.v_proj",
    f"{LAYER}.self_attn.o_proj",
    f"{LAYER}.linear_attn.in_proj_qkv",
    f"{LAYER}.linear_attn.in_proj_z",
    f"{LAYER}.linear_attn.in_proj_b",
    f"{LAYER}.linear_attn.in_proj_a",
    f"{LAYER}.linear_attn.out_proj",
]

# prefix -> whether the layer stays unquantized
EXPECTED = {
    f"{LAYER}.mlp.shared_expert.gate_up_proj": True,
    f"{LAYER}.mlp.shared_expert.down_proj": True,
    f"{LAYER}.self_attn.qkv_proj": True,
    f"{LAYER}.self_attn.o_proj": True,
    f"{LAYER}.linear_attn.in_proj_qkvz": True,
    f"{LAYER}.linear_attn.in_proj_ba": True,
    f"{LAYER}.linear_attn.out_proj": True,
    f"{LAYER}.mlp.gate": True,
    # The routed experts are the checkpoint's quantized weights.
    f"{LAYER}.mlp.experts": False,
    # A layer whose shards are not listed stays quantized.
    "model.language_model.layers.8.mlp.shared_expert.gate_up_proj": False,
}


def quant_section(name: str) -> dict:
    """The checkpoint's quantization section, as the loader passes it."""
    return {
        "quant_method": name,
        "bits": 4,
        "group_size": 32,
        "zero_point": True,
        "version": "gemm",
        "modules_to_not_convert": list(NOT_CONVERTED),
        "packed_modules_mapping": dict(PACKED),
    }


def main() -> int:
    awq_module.verify_marlin_supported = lambda *args, **kwargs: None
    failures = []
    for cls, method in ((AWQConfig, "awq"), (AWQMarlinConfig, "awq_marlin")):
        config = cls.from_config(quant_section(method))
        mapping = getattr(config, "packed_modules_mapping", None)
        if mapping != PACKED:
            failures.append(f"{cls.__name__}: packed_modules_mapping is {mapping!r}")
        for prefix, expected in EXPECTED.items():
            try:
                got = is_layer_skipped_awq(
                    prefix,
                    modules_to_not_convert=config.modules_to_not_convert,
                    quant_config=config,
                )
            except TypeError as e:
                failures.append(f"is_layer_skipped_awq takes no quant_config: {e}")
                break
            if got != expected:
                failures.append(f"{cls.__name__}: {prefix} skipped={got}, expected {expected}")

    # A fused layer with only some shards listed mixes precisions; it must
    # be refused rather than half-loaded.
    partial = AWQConfig.from_config(quant_section("awq"))
    try:
        is_layer_skipped_awq(
            f"{LAYER}.self_attn.qkv_proj",
            modules_to_not_convert=[f"{LAYER}.self_attn.q_proj"],
            quant_config=partial,
        )
        failures.append("a partly listed fused layer was not refused")
    except ValueError:
        pass
    except TypeError as e:
        failures.append(f"is_layer_skipped_awq takes no quant_config: {e}")

    for failure in failures:
        print(failure, file=sys.stderr)
    if failures:
        return 1
    print("ok")
    return 0


if __name__ == "__main__":
    sys.exit(main())
