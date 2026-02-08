-- PostgreSQL initialization script for Agent Harbor
-- This script runs once when the container is first initialized.
--
-- Extensions and initial configuration for the agent_harbor database.

-- Enable commonly used extensions
-- Note: Some extensions may require the postgres superuser or contrib packages

-- UUID generation (gen_random_uuid() is available in PostgreSQL 13+ without extension)
-- CREATE EXTENSION IF NOT EXISTS "uuid-ossp";

-- JSON path queries (built-in since PostgreSQL 12)
-- No extension needed for JSONB operations

-- Full-text search improvements (optional)
-- CREATE EXTENSION IF NOT EXISTS pg_trgm;

-- Performance monitoring (optional, requires superuser)
-- CREATE EXTENSION IF NOT EXISTS pg_stat_statements;

-- Grant necessary permissions to the application user
-- Note: The POSTGRES_USER from docker-compose already owns the database

-- Log successful initialization
DO $$
BEGIN
    RAISE NOTICE 'Agent Harbor PostgreSQL initialization complete';
END $$;
