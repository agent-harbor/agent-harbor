---
title: Greeting and Farewell Features
status: Draft
last_updated: 2026-04-01
---

# Greeting and Farewell Features

## Summary

Implement a greeting module (`src/greeting.py`) and a farewell module
(`src/farewell.py`) with simple string-returning functions.

## Requirements

1. `greet(name: str) -> str` returns `"Hello, {name}!"`
2. `farewell(name: str) -> str` returns `"Goodbye, {name}!"`
3. Each function has a corresponding test in `tests/`
4. All tests must pass on all fleet machines

## Non-Goals

- No CLI interface (library only)
- No i18n support
