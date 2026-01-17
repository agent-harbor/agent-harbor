# Task Tracker

A simple task tracking application used for testing the Loop Driver PoC.

## Purpose

This repository serves as a test fixture for the Loop Driver (M0). It provides:

- A multi-milestone status file (`task-tracker.status.org`)
- A basic test structure with pytest
- Agent instructions in `AGENTS.md`

## Usage

The Loop Driver will use this repository to test its ability to:

1. Clone/prepare a workspace
2. Launch an ACP agent
3. Send a coding task prompt
4. Monitor the agent's work
5. Run automated verification (tests)
6. Capture evidence of the session

## Testing

Run tests with:

```bash
pytest tests/
```

## Status Tracking

See `task-tracker.status.org` for multi-milestone planning.
