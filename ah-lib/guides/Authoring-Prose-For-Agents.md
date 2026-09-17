# Authoring Prose and Specifications for AI Agents

Guidance for writing specifications, prompts, milestone definitions, and review criteria consumed by LLM agents.

## Core Principle: Token Economy & Associative Activation

LLMs possess rich pre-trained semantic manifolds. A dense, high-signal domain term instantly activates deep conceptual schemas and behavioral patterns. Lengthy expository prose burns context tokens, accelerates attention dispersion ("loss in the middle"), and introduces ambiguity.

Maximize the **information-to-token ratio**:

- **Associative Density**: Mention authoritative domain terms (`vacuity_guard`, `negative_control`, `falsifying_mutation`, `blast radius`, `fault injection`) rather than re-explaining elementary software engineering concepts.
- **Brevity as Quality**: If a requirement can be conveyed in one bullet point instead of three paragraphs, use one bullet point. Agents retain compact, salient constraints far better than meandering narratives.
- **Avoid Didactic Padding**: Omit motivational conversational filler ("It is critical that...", "Remember, a good developer always...", "Please ensure that you carefully..."). State the requirement directly.

## Nudges Over Brittle Absolutes

Absolute prohibitions ("NEVER mock", "ALWAYS do X") fail when agents encounter legitimate engineering edge cases (rate limits, destructive tests, clock jitter). Absolutes force models into failure loops or evasive workarounds.

- **Anchor Strong Defaults**: Establish clear normative preferences (e.g., prefer execution against real compilers, real filesystems, and real OS processes).
- **Frame Principled, Open-Ended Exceptions**: Pair defaults with illustrative exception criteria (e.g., duration reduction, external determinism, catastrophic fault injection).
- **Require Explicit Rationale**: Rather than banning a pattern, require agents to record their justification when deviating from the default (e.g., `allowed_mocks: <rationale>`).

## Unambiguous & Orthogonal Vocabulary

Agents execute across varying model families, parameter sizes, and reasoning modes. Ambiguous or overloaded words lead to behavioral drift.

- **Distinct Nomenclature**: Choose terms whose dictionary and technical definitions are distinct and orthogonal. Avoid overloaded buzzwords with conflicting interpretations.
- **Canonical Names with Aliases**: Define one unambiguous canonical identifier, but recognize common semantic aliases (e.g., `falsifying_mutation` with aliases `mutation`, `falsifier`).
- **Structural Separation**: Separate command execution from file validation, planning from implementation, and status verification from aspirational descriptions.

## Concrete Examples Over Abstract Rules

A single concrete, real-world snippet resolves ambiguity faster than abstract explanations.

- **Show the Schema in Use**: Provide a minimal, fully populated example illustrating both standard usage and exception paths.
- **Highlight Contrasts**: Pair valid configurations with counter-examples when behavioral nuance is critical.

## Enforce via Linters, Not Just Prose

Do not rely on prose alone to enforce critical boundaries.

- **Automate Structural Constraints**: Back specifications with AST parsers and linters (`ah lint`) that validate property presence, reject empty values, and gate CI.
- **Actionable Diagnostics**: Linter errors should name the exact key, line number, and expected format so agents self-correct on the next iteration.
