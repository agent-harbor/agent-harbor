# Architecture Decisions

## 2026-03-15: Storage Backend

Decision: Use SQLite for local persistence
Reasoning: Single-file database, no server needed, good Python support
Alternative considered: PostgreSQL (too heavy for local-first design)

## 2026-03-20: Module Structure

Decision: Separate greeting and farewell into individual modules
Reasoning: Better testability and separation of concerns
