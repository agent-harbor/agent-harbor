-- Add repository_id column to drafts table for multi-repository support
-- This links drafts to their source repository in the repository_catalog
ALTER TABLE drafts ADD COLUMN repository_id TEXT REFERENCES repository_catalog(id) ON DELETE SET NULL;

-- Create index for efficient lookups
CREATE INDEX IF NOT EXISTS idx_drafts_repository_id ON drafts(repository_id);
