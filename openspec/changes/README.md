# OpenSpec Changes

Each subdirectory in this folder should represent a single proposed change.

Typical structure:

```text
OpenSpec/changes/<change-id>/
├── proposal.md
├── design.md
├── tasks.md
└── specs/
    └── <capability>/spec.md
```

Use this directory for:

- proposed requirement changes
- technical design notes tied to that change
- implementation task breakdown

Avoid placing permanent architecture documentation here. That belongs in either
`specs/` or `OpenSpec/specs/`.
