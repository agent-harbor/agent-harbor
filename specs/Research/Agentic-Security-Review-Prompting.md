# Agentic Security Review Prompting

<!-- cspell:words Naptime interprocedural callees Strix iCodeReviewer taskflow CodeQL seclab AgenticSCR JitVul ReAct -->

This note records external research and product patterns that informed Agent
Harbor's security review agents. It is background material for prompt and
workflow design. Operational instructions for running the review system belong
in `docs/contributors/how-to-confirm-and-fix-security-issues.md`.

## Current Agent Security Review Signals

Recent public research and product documentation are converging on a few useful
patterns for agent-driven security review:

- Agent reviews need repository context and tool use. Google Project Zero's
  Project Naptime argues that vulnerability research agents should mimic a human
  security researcher workflow, use code browsing, Python, debugging, and
  reporting tools, and verify findings automatically:
  <https://projectzero.google/2024/06/project-naptime.html>.
- Security findings should be validated before they are trusted. OpenAI Codex
  Security builds a codebase-specific threat model, explores realistic attack
  paths, attempts to reproduce each issue in an isolated environment, proposes a
  minimal patch, and revalidates after remediation:
  <https://help.openai.com/en/articles/20001107-codex-security>.
- Commit and diff review should be threat-model aware. OpenAI's Aardvark
  description uses a pipeline of repository analysis, commit scanning against a
  threat model, sandbox validation, patching, and human review:
  <https://openai.com/index/introducing-aardvark/>.
- Interprocedural context matters. The JitVul benchmark found that ReAct-style
  agents that iteratively retrieve callers and callees are better at
  distinguishing vulnerable and patched code than isolated function prompts,
  while pairwise evaluation catches misleading vulnerability labels:
  <https://arxiv.org/abs/2503.03586>.
- Secure code generation remains difficult even for agents. SecRepoBench found
  that code agents outperform standalone LLMs on secure code completion, but
  secure completion in real repositories remains hard:
  <https://arxiv.org/abs/2504.21205>.
- Pre-commit agentic secure code review benefits from security-specific memory
  and tool-backed navigation. AgenticSCR reports substantially better secure
  code review comments than a static LLM baseline:
  <https://arxiv.org/abs/2601.19138>.
- Product systems expose prompt surfaces as repository guidance. GitHub Copilot
  supports repository-wide and path-specific code review instructions, with a
  documented 4,000-character limit per instruction file for code review:
  <https://docs.github.com/en/copilot/how-tos/use-copilot-agents/request-a-code-review/use-code-review>.
  CodeRabbit similarly treats path instructions as targeted supplements for
  known review gaps:
  <https://docs.coderabbit.ai/configuration/path-instructions>.
- Mature agent products separate finding, validation, and remediation. Claude
  Code Review uses multiple specialized agents, verifies candidate findings,
  deduplicates them, and ranks them by severity:
  <https://code.claude.com/docs/en/code-review>. Its security guidance plugin
  runs independent model-backed reviews at edit, turn, commit, and push time and
  supports project security guidance files:
  <https://code.claude.com/docs/en/security-guidance>.
- Dynamic adversarial products emphasize proof-of-concept validation. Strix
  describes teams of agents that run applications dynamically and validate
  findings through real PoCs:
  <https://github.com/usestrix/strix>.
- The agent workflow itself is part of the attack surface. OWASP's Agentic
  Skills guidance recommends sandboxing, network restrictions, permission
  review, version pinning, and audit logging for reusable agent skills:
  <https://owasp.org/www-project-agentic-skills-top-10/>.

The practical conclusion for Agent Harbor is: prompts should not merely ask an
agent to "look for security issues." They should force the agent to state the
threat model, inspect the relevant call graph and trust boundaries, demonstrate
the attack with an automated test or PoC, patch the enforcement boundary, and
hand the result to an independent verifier.

## Published Prompt Inventory

Most commercial agent-security products document behavior and configuration
surfaces, but not their internal prompts. The reusable prompt text that is
currently most useful for Agent Harbor comes from open repositories and research
artifacts:

- Anthropic's Claude Code Security Review repository publishes both a Python
  prompt template and a Claude Code slash command for PR/branch security review:
  <https://github.com/anthropics/claude-code-security-review/blob/main/claudecode/prompts.py>
  and
  <https://github.com/anthropics/claude-code-security-review/blob/main/.claude/commands/security-review.md>.
  The important reusable structure is: inject git status, modified files,
  commit log, and full diff; limit the scope to newly introduced security
  impact; enumerate vulnerability classes; require file, line, severity,
  exploit scenario, recommendation, and confidence; then run a separate
  false-positive filtering pass with hard exclusions and a minimum confidence
  threshold.
- AgenticSCR publishes detector and validator sub-agent prompt skeletons in the
  paper text:
  <https://arxiv.org/abs/2601.19138>. The useful pattern is a sequential
  detector-validator chain. The detector loads SAST-rule memory, finds diff
  changes, examines them through SAST patterns, and emits localized review
  comments. The validator loads CWE knowledge, reads the detector's JSON, and
  filters comments that do not map to real weaknesses.
- The JitVul / AgentVul artifact includes literal vulnerability-classifier
  prompts and a ReAct scaffold:
  <https://arxiv.org/abs/2503.03586>. The classifier prompts use explicit
  vulnerable/not-vulnerable labels and optional CWE output; the agent prompt
  uses a tool loop for retrieving callers, callees, and function bodies. This is
  most useful for benchmark-style classifiers and call-graph exploration, not as
  a complete fix workflow.
- GitHub Security Lab's `seclab-taskflow-agent` publishes reusable taskflow and
  personality prompts:
  <https://github.com/GitHubSecurityLab/seclab-taskflow-agent>. The CVE example
  is highly vulnerability-pattern-specific, uses a CodeQL database, forbids
  speculation, requires code examples for claims, and stores concise audit notes
  in memory:
  <https://github.com/GitHubSecurityLab/seclab-taskflow-agent/blob/main/examples/taskflows/CVE-2023-2283.yaml>.
- Strix publishes a large system prompt and security skills:
  <https://github.com/usestrix/strix>. Its useful prompt patterns are
  scope-verified authorization, mandatory static and dynamic validation for
  white-box work, source-aware SAST triage, nested discovery-validation-reporting
  agent chains, and PoC-backed reporting before remediation.
- iCodeReviewer does not publish the full prompt bank, but its paper documents a
  prompt-expert architecture:
  <https://arxiv.org/abs/2510.12186>. The useful pattern is to route only
  relevant specialist prompts based on lightweight static features, then use
  analysis prompts for value, type, checks, taint, data/control flow, and call
  relationships before a determination prompt evaluates the security issue.

Do not copy these prompts wholesale into Agent Harbor. Instead, translate their
tested structures into version-controlled review-agent prompts that fit the
Shared Review Harness and the cache-friendly prompt layout in
`specs/Public/Long-Horizon-Task-Execution.md`: static reusable role and method
first, learned context second, milestone-specific diff/spec/task last.
