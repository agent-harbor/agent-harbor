DO $$
DECLARE
    has_legacy_column BOOLEAN;
    has_canonical_column BOOLEAN;
BEGIN
    SELECT EXISTS (
        SELECT 1
        FROM information_schema.columns
        WHERE table_schema = current_schema()
          AND table_name = 'sessions'
          AND column_name = 'agentfs_branch_id'
    ) INTO has_legacy_column;

    SELECT EXISTS (
        SELECT 1
        FROM information_schema.columns
        WHERE table_schema = current_schema()
          AND table_name = 'sessions'
          AND column_name = 'agentharborfs_branch_id'
    ) INTO has_canonical_column;

    IF has_legacy_column AND has_canonical_column THEN
        RAISE EXCEPTION
            'sessions contains both agentfs_branch_id and agentharborfs_branch_id; refusing an ambiguous rollback';
    ELSIF has_canonical_column THEN
        ALTER TABLE sessions
            RENAME COLUMN agentharborfs_branch_id TO agentfs_branch_id;
    ELSIF NOT has_legacy_column THEN
        RAISE EXCEPTION
            'sessions contains neither agentfs_branch_id nor agentharborfs_branch_id';
    END IF;
END
$$;

DROP INDEX IF EXISTS idx_sessions_agentharborfs_branch_id;
CREATE INDEX IF NOT EXISTS idx_sessions_agentfs_branch_id
    ON sessions(agentfs_branch_id);
