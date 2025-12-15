# Addendum (v6) — Hidden Tests + Contract Extraction (TerminalBench)

In TerminalBench, the verifier usually runs with `/tests` mounted, but the **agent often cannot see `/tests`**. Treat `/tests` as **hidden tests** by default.

## Rules

- Assume you **cannot** read `/tests/test_outputs.py`. Do not spend time searching the filesystem for it.
- Treat the **task instruction text** as the only reliable spec surface you have.
- **Never invent or rename identifiers** (paths, filenames, ports, proto message/field names, class names). Copy them **verbatim** from the instruction.

## Required automation (fast)

1. **Persist the instruction** so you can parse it:

```bash
mkdir -p /app/notes
cat > /app/notes/instruction.md <<'__INSTRUCTION_EOF__'
<PASTE THE TASK INSTRUCTION TEXT HERE>
__INSTRUCTION_EOF__
```

2. **Extract a “contract checklist”** from `/app/notes/instruction.md` and write it into `/app/.status.md`:
   - required `/app/...` paths
   - required ports (numbers)
   - required identifiers (service names, message names, field names, class names)

If you’re unsure about an identifier, re-read the instruction and fix the checklist **before** coding.

3. Build your local `/app/check.py` (if needed) to validate **only** the contract you extracted. Do not guess hidden assertions.
