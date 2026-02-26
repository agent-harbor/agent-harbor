-- Migration: Add launch context columns to tasks table for DB persistence
-- This enables persisting task launch parameters (repository, branch, models)
-- so that tasks can be reconstructed after TUI restarts.
--
-- Note: PostgreSQL migrations have not been maintained past 000002.
-- When PostgreSQL support is needed, create corresponding postgres migrations.

-- Add repository_id FK to link tasks to their source repository in the catalog.
-- This enables proper tracking of which cataloged repository a task belongs to.
-- ON DELETE SET NULL allows tasks to remain even if the repository is removed from catalog.
ALTER TABLE tasks ADD COLUMN repository_id TEXT REFERENCES repository_catalog(id) ON DELETE SET NULL;

-- Add branch column to store the branch name at task creation time.
-- This is separate from repository_catalog.current_branch since tasks track their
-- original branch context, not the repository's current state.
ALTER TABLE tasks ADD COLUMN branch TEXT;

-- Add models column to store the JSON array of AgentChoice configurations.
-- This allows reconstructing which agent(s) were used for the task.
-- Format: JSON array of AgentChoice objects (see ah-domain-types/src/task.rs)
ALTER TABLE tasks ADD COLUMN models TEXT;

-- Create index for efficient lookups by repository
CREATE INDEX IF NOT EXISTS idx_tasks_repository_id ON tasks(repository_id);
