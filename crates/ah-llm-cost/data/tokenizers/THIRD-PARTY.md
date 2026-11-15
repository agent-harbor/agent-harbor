# Tokenizer data: sources, versions and licenses

The context breakdown counts tokens offline, inside Agent Harbor's own
software (`specs/LLM-Request-Capture.md` LRC-AREQ4, "Counting" and "Tokenizer
sources"). No provider endpoint is called to count, and no tokenizer data is
fetched while counting. This note records, for each tokenizer, where its data
comes from, the version and hash the build pins, and its licence. The
`tokenizer_data` tests of `ah-llm-cost` read it and check the build against it
(the versions the specification's table names, the hashes of the files, the
presence of each licence text, and that no Gemma tokenizer is in the build).
A change of source, version or licence is a specification change.

The format is read by that test: a section per tokenizer, headed `## <name>`,
then `- key: value` lines.

## tiktoken-rs

- kind: crate
- tokenizer: tiktoken `o200k_base`, `cl100k_base` (OpenAI models)
- source: <https://crates.io/crates/tiktoken-rs>
- version: 0.12.1
- checksum: 2aeff724640cfe13037336ddf35befdffd2909cbdb65cf041cc8a4cf8c584cfa
- embeds-data: yes (the crate's `assets/*.tiktoken` are compiled in; nothing is downloaded at run time)
- license: MIT
- license-files: tiktoken/LICENSE-tiktoken-rs, tiktoken/LICENSE-openai-tiktoken
- license-note: tiktoken-rs is MIT, Copyright (c) 2023 Roger Zurawicki; the encodings it carries are OpenAI's `tiktoken` data, MIT, Copyright (c) 2022 OpenAI, Shantanu Jain.

## claude-legacy-bpe

- kind: file
- tokenizer: the legacy Claude BPE vocabulary (Claude models; per-part counts are proportional estimates)
- source: <https://registry.npmjs.org/@anthropic-ai/tokenizer/-/tokenizer-0.0.4.tgz> (`package/claude.json`; the package is built from <https://github.com/anthropics/anthropic-tokenizer-typescript>)
- version: 0.0.4
- archive-sha256: 197ba0ae81d3abb68de9ed0bd5d4c474db866a98cc70a830c8559420ea59768f
- file: claude-legacy-bpe/claude.json
- sha256: 58dad83d85e9cd57be209172449ebfbc395df2b455c11fe8b7e5b661e6f462ad
- license: MIT
- license-files: claude-legacy-bpe/LICENSE
- license-sha256: 8bf96984ff8bcfae7e48cae76a529e8a25317ba9e02abf7fd3cc64fdf95657a6
- license-note: the package's `LICENSE` file is the MIT licence, Copyright 2023 Anthropic, PBC; the package's `package.json` names `Apache-2.0` for it, and both are compatible with bundling. The README of the package states that "as of the Claude 3 models, this algorithm is no longer accurate, but can be used as a very rough approximation", which is why Claude's counts are proportional estimates.
- vendored: yes (the file is committed here with its hash; there is no run-time fetch and no build-time fetch)

## gemma-sentencepiece

- kind: excluded
- tokenizer: the Gemma SentencePiece model (`tokenizer/tokenizer.model` of `google/gemma_pytorch`, the revision the Vertex AI SDK pins as its local tokenizer, `33b652c4`). Google's technical report on Gemma 3 (arXiv 2503.19786) states that Gemma 3 uses the Gemini 2.0 tokenizer, and the `google-genai` SDK's local tokenizer maps the Gemini 2.0 and 2.5 models to this one, so Gemini 2.0 and 2.5 share it.
- status: excluded by operator decision (2026-11-11): nothing from Gemma is bundled. The file is distributed under Gemma's terms (the Gemma Terms of Use, <https://ai.google.dev/gemma/terms>, define "Distribution" and incorporate a prohibited-use policy), and the operator chose not to bundle it. Every Gemini model is counted by the scaled character estimate (characters divided by 4, reconciled to the provider's total, reason `no_tokenizer`, marked `estimated`).
- gate: `tokenizer_data_tests` fails the build if a file named `tokenizer.model`, a `.spm` file, or a file naming Gemma or SentencePiece is in the counting crates' data, or if the manifest of `ah-llm-cost` or `llm-api-proxy` declares a Gemma or SentencePiece dependency. It reads declared dependencies only. The build contains a SentencePiece-capable reader transitively through `ah-semantic-index` (`fastembed` -> `tokenizers` -> `spm_precompiled`), which is generic code and carries no Gemma data.
