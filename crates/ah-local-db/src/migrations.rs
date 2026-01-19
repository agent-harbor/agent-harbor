// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Database migration management.

use rusqlite::{Connection, params};

/// Database migration manager.
pub struct MigrationManager;

impl MigrationManager {
    /// Apply all pending migrations to the database.
    pub fn migrate(conn: &Connection) -> crate::Result<()> {
        // Create schema migrations table first
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS schema_migrations (
                version INTEGER PRIMARY KEY,
                applied_at DATETIME DEFAULT CURRENT_TIMESTAMP
            );
            "#,
        )?;

        // Get current version
        let current_version = Self::current_version(conn)?.unwrap_or(0);

        // Apply migrations sequentially
        if current_version < 1 {
            Self::apply_migration_1(conn)?;
        }
        if current_version < 2 {
            Self::apply_migration_2(conn)?;
        }
        if current_version < 3 {
            Self::apply_migration_3(conn)?;
        }
        if current_version < 4 {
            Self::apply_migration_4(conn)?;
        }
        if current_version < 5 {
            Self::apply_migration_5(conn)?;
        }
        if current_version < 6 {
            Self::apply_migration_6(conn)?;
        }
        if current_version < 7 {
            Self::apply_migration_7(conn)?;
        }
        if current_version < 8 {
            Self::apply_migration_8(conn)?;
        }
        if current_version < 9 {
            Self::apply_migration_9(conn)?;
        }
        if current_version < 10 {
            Self::apply_migration_10(conn)?;
        }

        Ok(())
    }

    /// Apply migration version 1 - complete State-Persistence.md schema
    fn apply_migration_1(conn: &Connection) -> crate::Result<()> {
        conn.execute_batch(
            r#"
            -- Repositories known to the system (local path and/or remote URL)
            CREATE TABLE IF NOT EXISTS repos (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                vcs TEXT NOT NULL,
                root_path TEXT,
                remote_url TEXT,
                default_branch TEXT,
                created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
                UNIQUE(root_path),
                UNIQUE(remote_url)
            );

            -- Workspaces are named logical groupings on some servers. Optional locally.
            CREATE TABLE IF NOT EXISTS workspaces (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL,
                external_id TEXT,
                created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
                UNIQUE(name)
            );

            -- Agents catalog (type + version descriptor)
            CREATE TABLE IF NOT EXISTS agents (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL,
                version TEXT NOT NULL,
                metadata TEXT,
                UNIQUE(name, version)
            );

            -- Runtime definitions (devcontainer, local, disabled, etc.)
            CREATE TABLE IF NOT EXISTS runtimes (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                type TEXT NOT NULL,
                devcontainer_path TEXT,
                metadata TEXT
            );

            -- Sessions are concrete agent runs bound to a repo (and optionally a workspace)
            CREATE TABLE IF NOT EXISTS sessions (
                id TEXT PRIMARY KEY,
                repo_id INTEGER REFERENCES repos(id),
                workspace_id INTEGER REFERENCES workspaces(id),
                agent_id INTEGER REFERENCES agents(id),
                runtime_id INTEGER REFERENCES runtimes(id),
                multiplexer_kind TEXT,
                mux_session TEXT,
                mux_window INTEGER,
                pane_left TEXT,
                pane_right TEXT,
                pid_agent INTEGER,
                status TEXT NOT NULL,
                log_path TEXT,
                workspace_path TEXT,
                started_at TEXT NOT NULL,
                ended_at TEXT
            );

            -- Tasks capture user intent and parameters used to launch a session
            CREATE TABLE IF NOT EXISTS tasks (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                prompt TEXT NOT NULL,
                branch TEXT,
                delivery TEXT,
                instances INTEGER DEFAULT 1,
                labels TEXT,
                browser_automation INTEGER NOT NULL DEFAULT 1,
                browser_profile TEXT,
                chatgpt_username TEXT,
                codex_workspace TEXT
            );

            -- Event log per session for diagnostics and incremental state
            CREATE TABLE IF NOT EXISTS events (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                ts TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
                type TEXT NOT NULL,
                data TEXT
            );

            -- Filesystem snapshots associated with a session (see docs/fs-snapshots)
            CREATE TABLE IF NOT EXISTS fs_snapshots (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                ts TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
                provider TEXT NOT NULL,
                ref TEXT,
                path TEXT,
                parent_id INTEGER REFERENCES fs_snapshots(id) ON DELETE SET NULL,
                metadata TEXT
            );

            -- Key/value subsystem for small, fast lookups (scoped configuration, caches)
            CREATE TABLE IF NOT EXISTS kv (
                scope TEXT NOT NULL,
                k TEXT NOT NULL,
                v TEXT,
                PRIMARY KEY (scope, k)
            );

            -- Indexes for performance
            CREATE INDEX IF NOT EXISTS idx_events_session_ts ON events(session_id, ts);
            CREATE INDEX IF NOT EXISTS idx_fs_snapshots_session_ts ON fs_snapshots(session_id, ts);

            -- Mark migration as applied
            INSERT OR REPLACE INTO schema_migrations (version) VALUES (1);
            "#,
        )?;

        Ok(())
    }

    /// Apply migration version 2 - add agent and runtime config fields to sessions
    fn apply_migration_2(conn: &Connection) -> crate::Result<()> {
        conn.execute_batch(
            r#"
            ALTER TABLE sessions ADD COLUMN agent_config TEXT;
            ALTER TABLE sessions ADD COLUMN runtime_config TEXT;
            "#,
        )?;

        // Record the migration
        conn.execute("INSERT INTO schema_migrations (version) VALUES (2)", [])?;

        Ok(())
    }

    /// Apply migration version 3 - add repo_url and commit fields to tasks
    fn apply_migration_3(conn: &Connection) -> crate::Result<()> {
        conn.execute_batch(
            r#"
            ALTER TABLE tasks ADD COLUMN repo_url TEXT;
            ALTER TABLE tasks ADD COLUMN "commit" TEXT;
            "#,
        )?;

        // Record the migration
        conn.execute("INSERT INTO schema_migrations (version) VALUES (3)", [])?;

        Ok(())
    }

    /// Apply migration version 4 - add drafts table
    fn apply_migration_4(conn: &Connection) -> crate::Result<()> {
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS drafts (
                id TEXT PRIMARY KEY,
                description TEXT NOT NULL,
                repository TEXT NOT NULL,
                branch TEXT,
                models TEXT NOT NULL,
                created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
                updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
            );
            "#,
        )?;

        // Record the migration
        conn.execute("INSERT INTO schema_migrations (version) VALUES (4)", [])?;

        Ok(())
    }

    /// Apply migration version 5 - M9: Task/Session Database Schema
    ///
    /// This migration adds the loop_tasks table and updates the sessions table
    /// with loop task relationship fields. All changes are additive (nullable columns,
    /// new tables) to maintain backwards compatibility with existing code.
    ///
    /// New table: loop_tasks
    /// - First-class Task entity for the long-horizon loop driver
    /// - Contains loop execution strategy, state, iteration counter, and status
    ///
    /// Updated table: sessions
    /// - Added loop_task_id (nullable FK to loop_tasks.id)
    /// - Added session_role (nullable, role within the loop)
    /// - Added session_iteration (nullable, iteration when session was created)
    ///
    /// See: specs/Public/Long-Horizon-Loop-Driver.status.org M9
    fn apply_migration_5(conn: &Connection) -> crate::Result<()> {
        conn.execute_batch(
            r#"
            -- Create loop_tasks table for long-horizon loop driver
            -- This is a first-class Task entity that contains multiple sessions
            CREATE TABLE IF NOT EXISTS loop_tasks (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                -- User's original task prompt/description
                prompt TEXT NOT NULL,
                -- Execution strategy: ONE_OFF, PLANNING, RESEARCH, CUSTOM, SPEC_WRITING
                loop_type TEXT NOT NULL DEFAULT 'ONE_OFF',
                -- Arbitrary JSON state for the loop driver (current milestone, etc.)
                loop_state TEXT NOT NULL DEFAULT '{}',
                -- Current iteration of the main loop (0-indexed)
                iteration INTEGER NOT NULL DEFAULT 0,
                -- Task status: pending, running, paused, completed, failed, cancelled
                status TEXT NOT NULL DEFAULT 'pending',
                -- Path to workspace directory for this task
                workspace_path TEXT,
                -- Timestamps
                created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
                updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
            );

            -- Add loop task relationship columns to sessions (nullable for backwards compatibility)
            -- Reference to parent LoopTask
            ALTER TABLE sessions ADD COLUMN loop_task_id INTEGER REFERENCES loop_tasks(id) ON DELETE SET NULL;
            -- Role within the loop: startup, implementation, coordinator, reviewer, supervisor
            ALTER TABLE sessions ADD COLUMN session_role TEXT;
            -- Iteration number when this session was created
            ALTER TABLE sessions ADD COLUMN session_iteration INTEGER;

            -- Indexes for common query patterns
            -- Query sessions by loop task
            CREATE INDEX IF NOT EXISTS idx_sessions_loop_task_id ON sessions(loop_task_id);
            -- Query loop tasks by status
            CREATE INDEX IF NOT EXISTS idx_loop_tasks_status ON loop_tasks(status);
            -- Query loop tasks by workspace path for safety filtering
            CREATE INDEX IF NOT EXISTS idx_loop_tasks_workspace_path ON loop_tasks(workspace_path);
            -- Query sessions by role within a task
            CREATE INDEX IF NOT EXISTS idx_sessions_loop_task_role ON sessions(loop_task_id, session_role);
            "#,
        )?;

        // Record the migration
        conn.execute("INSERT INTO schema_migrations (version) VALUES (5)", [])?;

        Ok(())
    }

    /// Apply migration version 6 - M11: Human Feedback Database & API
    ///
    /// This migration adds the feedback_requests table for storing human feedback
    /// requests during loop execution. Feedback requests may include rich HTML
    /// content served from a content directory.
    ///
    /// See: specs/Public/Long-Horizon-Loop-Driver.status.org M11
    fn apply_migration_6(conn: &Connection) -> crate::Result<()> {
        conn.execute_batch(
            r#"
            -- Create feedback_requests table for human feedback during loop execution
            CREATE TABLE IF NOT EXISTS feedback_requests (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                -- Reference to the parent LoopTask
                loop_task_id INTEGER NOT NULL REFERENCES loop_tasks(id) ON DELETE CASCADE,
                -- Optional session ID that created this request
                session_id TEXT,
                -- Type of feedback: question, options, confirmation, information
                feedback_type TEXT NOT NULL DEFAULT 'question',
                -- The question or message to present to the user
                question TEXT NOT NULL,
                -- JSON array of options (for feedback_type = 'options')
                options TEXT,
                -- Path to directory containing HTML content (relative to .ah/feedback/)
                content_dir TEXT,
                -- Status: pending, answered, expired, withdrawn
                status TEXT NOT NULL DEFAULT 'pending',
                -- User's response (JSON value)
                response TEXT,
                -- Timestamps
                created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
                updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
                -- Optional expiration timestamp
                expires_at TEXT
            );

            -- Indexes for common query patterns
            -- Query feedback by loop task
            CREATE INDEX IF NOT EXISTS idx_feedback_loop_task_id ON feedback_requests(loop_task_id);
            -- Query pending feedback
            CREATE INDEX IF NOT EXISTS idx_feedback_status ON feedback_requests(status);
            -- Query feedback by session
            CREATE INDEX IF NOT EXISTS idx_feedback_session_id ON feedback_requests(session_id);
            -- Query expired feedback for cleanup
            CREATE INDEX IF NOT EXISTS idx_feedback_expires_at ON feedback_requests(expires_at)
                WHERE status = 'pending' AND expires_at IS NOT NULL;
            "#,
        )?;

        // Record the migration
        conn.execute("INSERT INTO schema_migrations (version) VALUES (6)", [])?;

        Ok(())
    }

    /// Apply migration version 7 - Remove loop-specific concepts from database
    ///
    /// This migration removes loop-driver-specific concepts from the database to
    /// establish a clean separation between the general-purpose Agent Harbor APIs
    /// (tasks, sessions) and the loop driver layer (higher-level orchestration).
    ///
    /// The loop driver will manage its own state in files (e.g., `.ah/loop-state.json`)
    /// rather than storing it in the database.
    ///
    /// Changes:
    /// - Drop the `loop_tasks` table (loop driver uses file-based state instead)
    /// - Remove loop-specific columns from `sessions` table
    /// - Update `feedback_requests` to make `loop_task_id` nullable and add session reference
    ///
    /// See user feedback about layer separation in the Long-Horizon Loop Driver spec.
    fn apply_migration_7(conn: &Connection) -> crate::Result<()> {
        // SQLite doesn't support DROP COLUMN directly before version 3.35.0
        // We need to recreate tables to remove columns.
        // For safety, we'll use the standard SQLite approach of creating new tables
        // and migrating data.

        conn.execute_batch(
            r#"
            -- Step 1: Drop loop-specific indexes first
            DROP INDEX IF EXISTS idx_sessions_loop_task_id;
            DROP INDEX IF EXISTS idx_sessions_loop_task_role;
            DROP INDEX IF EXISTS idx_loop_tasks_status;
            DROP INDEX IF EXISTS idx_loop_tasks_workspace_path;
            DROP INDEX IF EXISTS idx_feedback_loop_task_id;

            -- Step 2: Recreate sessions table without loop-specific columns
            -- Create new sessions table without loop columns
            CREATE TABLE IF NOT EXISTS sessions_new (
                id TEXT PRIMARY KEY,
                repo_id INTEGER REFERENCES repos(id),
                workspace_id INTEGER REFERENCES workspaces(id),
                agent_id INTEGER REFERENCES agents(id),
                runtime_id INTEGER REFERENCES runtimes(id),
                multiplexer_kind TEXT,
                mux_session TEXT,
                mux_window INTEGER,
                pane_left TEXT,
                pane_right TEXT,
                pid_agent INTEGER,
                status TEXT NOT NULL,
                log_path TEXT,
                workspace_path TEXT,
                started_at TEXT NOT NULL,
                ended_at TEXT,
                agent_config TEXT,
                runtime_config TEXT
            );

            -- Copy existing data (excluding loop-specific columns)
            INSERT INTO sessions_new (
                id, repo_id, workspace_id, agent_id, runtime_id,
                multiplexer_kind, mux_session, mux_window, pane_left, pane_right,
                pid_agent, status, log_path, workspace_path, started_at, ended_at,
                agent_config, runtime_config
            )
            SELECT
                id, repo_id, workspace_id, agent_id, runtime_id,
                multiplexer_kind, mux_session, mux_window, pane_left, pane_right,
                pid_agent, status, log_path, workspace_path, started_at, ended_at,
                agent_config, runtime_config
            FROM sessions;

            -- Drop old table and rename new one
            DROP TABLE sessions;
            ALTER TABLE sessions_new RENAME TO sessions;

            -- Step 3: Recreate feedback_requests table without loop_task_id requirement
            -- Make it session-centric instead of loop-task-centric
            CREATE TABLE IF NOT EXISTS feedback_requests_new (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                -- Reference to the session that created this request (optional)
                session_id TEXT REFERENCES sessions(id) ON DELETE CASCADE,
                -- Type of feedback: question, options, confirmation, information
                feedback_type TEXT NOT NULL DEFAULT 'question',
                -- The question or message to present to the user
                question TEXT NOT NULL,
                -- JSON array of options (for feedback_type = 'options')
                options TEXT,
                -- Path to directory containing HTML content
                content_dir TEXT,
                -- Status: pending, answered, expired, withdrawn
                status TEXT NOT NULL DEFAULT 'pending',
                -- User's response (JSON value)
                response TEXT,
                -- Timestamps
                created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
                updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
                -- Optional expiration timestamp
                expires_at TEXT
            );

            -- Copy existing feedback data (session_id was already present, ignore loop_task_id)
            INSERT INTO feedback_requests_new (
                id, session_id, feedback_type, question, options, content_dir,
                status, response, created_at, updated_at, expires_at
            )
            SELECT
                id, session_id, feedback_type, question, options, content_dir,
                status, response, created_at, updated_at, expires_at
            FROM feedback_requests;

            -- Drop old table and rename new one
            DROP TABLE feedback_requests;
            ALTER TABLE feedback_requests_new RENAME TO feedback_requests;

            -- Step 4: Drop the loop_tasks table entirely
            -- The loop driver will manage its state in files instead
            DROP TABLE IF EXISTS loop_tasks;

            -- Step 5: Recreate necessary indexes
            CREATE INDEX IF NOT EXISTS idx_feedback_session_id ON feedback_requests(session_id);
            CREATE INDEX IF NOT EXISTS idx_feedback_status ON feedback_requests(status);
            CREATE INDEX IF NOT EXISTS idx_feedback_expires_at ON feedback_requests(expires_at)
                WHERE status = 'pending' AND expires_at IS NOT NULL;
            "#,
        )?;

        // Record the migration
        conn.execute("INSERT INTO schema_migrations (version) VALUES (7)", [])?;

        Ok(())
    }

    /// Apply migration version 8 - Create proper Task entity and make feedback task-centric
    ///
    /// This migration establishes the Task as a first-class, general-purpose entity:
    /// - Tasks are the user-facing unit of work (the user's original request)
    /// - Sessions belong to tasks (multiple sessions per task)
    /// - Feedback is task-centric (associated with tasks, not sessions)
    ///
    /// The Task table has NO loop-specific fields. Loop execution state (strategy,
    /// iteration, phase) is managed by the loop driver in file-based state
    /// (e.g., `.ah/loop-state.json`), not in the database.
    ///
    /// Changes:
    /// - Rename old `tasks` table to `task_launch_params` (legacy launch parameters)
    /// - Create new `tasks` table as the primary user-facing entity
    /// - Add `task_id` FK to `sessions` table
    /// - Update `feedback_requests` to use `task_id` instead of `session_id`
    fn apply_migration_8(conn: &Connection) -> crate::Result<()> {
        conn.execute_batch(
            r#"
            -- Step 1: Rename old tasks table to task_launch_params
            -- This table captures legacy launch parameters for a session
            ALTER TABLE tasks RENAME TO task_launch_params;

            -- Step 2: Create new tasks table as first-class user-facing entity
            -- This is the primary Task entity - user's unit of work
            CREATE TABLE IF NOT EXISTS tasks (
                -- Unique task identifier (UUID format like sessions)
                id TEXT PRIMARY KEY,
                -- User's original prompt/request
                prompt TEXT NOT NULL,
                -- Path to workspace directory for this task
                workspace_path TEXT,
                -- Task status: pending, running, paused, completed, failed, cancelled
                status TEXT NOT NULL DEFAULT 'pending',
                -- Timestamps
                created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
                updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
            );

            -- Step 3: Add task_id FK to sessions table
            -- Sessions belong to tasks. Nullable for backwards compatibility
            -- (existing sessions don't have tasks, new sessions can optionally have one)
            CREATE TABLE IF NOT EXISTS sessions_new (
                id TEXT PRIMARY KEY,
                -- Reference to parent Task (nullable for backwards compatibility)
                task_id TEXT REFERENCES tasks(id) ON DELETE SET NULL,
                repo_id INTEGER REFERENCES repos(id),
                workspace_id INTEGER REFERENCES workspaces(id),
                agent_id INTEGER REFERENCES agents(id),
                runtime_id INTEGER REFERENCES runtimes(id),
                multiplexer_kind TEXT,
                mux_session TEXT,
                mux_window INTEGER,
                pane_left TEXT,
                pane_right TEXT,
                pid_agent INTEGER,
                status TEXT NOT NULL,
                log_path TEXT,
                workspace_path TEXT,
                started_at TEXT NOT NULL,
                ended_at TEXT,
                agent_config TEXT,
                runtime_config TEXT
            );

            -- Copy existing session data
            INSERT INTO sessions_new (
                id, repo_id, workspace_id, agent_id, runtime_id,
                multiplexer_kind, mux_session, mux_window, pane_left, pane_right,
                pid_agent, status, log_path, workspace_path, started_at, ended_at,
                agent_config, runtime_config
            )
            SELECT
                id, repo_id, workspace_id, agent_id, runtime_id,
                multiplexer_kind, mux_session, mux_window, pane_left, pane_right,
                pid_agent, status, log_path, workspace_path, started_at, ended_at,
                agent_config, runtime_config
            FROM sessions;

            DROP TABLE sessions;
            ALTER TABLE sessions_new RENAME TO sessions;

            -- Step 4: Update feedback_requests to be task-centric
            -- Drop existing indexes first
            DROP INDEX IF EXISTS idx_feedback_session_id;

            CREATE TABLE IF NOT EXISTS feedback_requests_new (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                -- Reference to the parent Task (the user's unit of work)
                task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
                -- Type of feedback: question, options, confirmation, information
                feedback_type TEXT NOT NULL DEFAULT 'question',
                -- The question or message to present to the user
                question TEXT NOT NULL,
                -- JSON array of options (for feedback_type = 'options')
                options TEXT,
                -- Path to directory containing HTML content
                content_dir TEXT,
                -- Status: pending, answered, expired, withdrawn
                status TEXT NOT NULL DEFAULT 'pending',
                -- User's response (JSON value)
                response TEXT,
                -- Timestamps
                created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
                updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
                -- Optional expiration timestamp
                expires_at TEXT
            );

            -- Note: We don't copy existing feedback data because the new schema
            -- requires a task_id, and old feedback was session-centric.
            -- This is acceptable because feedback is transient data.

            DROP TABLE feedback_requests;
            ALTER TABLE feedback_requests_new RENAME TO feedback_requests;

            -- Step 5: Create indexes
            CREATE INDEX IF NOT EXISTS idx_tasks_status ON tasks(status);
            CREATE INDEX IF NOT EXISTS idx_tasks_workspace_path ON tasks(workspace_path);
            CREATE INDEX IF NOT EXISTS idx_sessions_task_id ON sessions(task_id);
            CREATE INDEX IF NOT EXISTS idx_feedback_task_id ON feedback_requests(task_id);
            CREATE INDEX IF NOT EXISTS idx_feedback_status ON feedback_requests(status);
            CREATE INDEX IF NOT EXISTS idx_feedback_expires_at ON feedback_requests(expires_at)
                WHERE status = 'pending' AND expires_at IS NOT NULL;
            "#,
        )?;

        // Record the migration
        conn.execute("INSERT INTO schema_migrations (version) VALUES (8)", [])?;

        Ok(())
    }

    /// Apply migration version 9 - M10: Sandbox Audit Events
    ///
    /// This migration adds the audit_events table for recording sandbox filesystem
    /// access decisions. Audit events capture security-relevant information about
    /// what operations were attempted and whether they were allowed or denied.
    ///
    /// Key design decisions:
    /// - session_id is optional to allow audit events from sandbox sessions that
    ///   don't have a corresponding database session record
    /// - Both unix timestamp and ISO 8601 created_at are stored for flexibility
    /// - Details field stores additional JSON for extensibility
    ///
    /// See: M10 Audit milestone
    fn apply_migration_9(conn: &Connection) -> crate::Result<()> {
        conn.execute_batch(
            r#"
            -- Create audit_events table for sandbox filesystem access logging
            CREATE TABLE IF NOT EXISTS audit_events (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                -- Correlation ID for grouping events (optional).
                -- This is NOT a foreign key because sandbox sessions may not
                -- have corresponding database session records. The sandbox operates
                -- independently and creates audit events before any session is persisted.
                session_id TEXT,
                -- Unix timestamp when the event occurred (seconds since epoch)
                timestamp INTEGER NOT NULL,
                -- Event type (e.g., 'fs_access_decision')
                event_type TEXT NOT NULL,
                -- Filesystem path that was accessed
                path TEXT NOT NULL,
                -- Operation type (read, write, execute, etc.)
                operation TEXT NOT NULL,
                -- Process ID that made the request
                pid INTEGER NOT NULL,
                -- Whether the access was allowed (1 = allowed, 0 = denied)
                allowed INTEGER NOT NULL,
                -- Reason for denial (NULL if allowed)
                reason TEXT,
                -- Additional details as JSON
                details TEXT,
                -- Timestamp when the record was created (ISO 8601 format)
                created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
            );

            -- Indexes for common query patterns
            -- Query audit events by session
            CREATE INDEX IF NOT EXISTS idx_audit_events_session_id ON audit_events(session_id);
            -- Query audit events by timestamp (for time-range queries)
            CREATE INDEX IF NOT EXISTS idx_audit_events_timestamp ON audit_events(timestamp);
            -- Query audit events by path (for finding access to specific files)
            CREATE INDEX IF NOT EXISTS idx_audit_events_path ON audit_events(path);
            -- Query denied events for security analysis
            CREATE INDEX IF NOT EXISTS idx_audit_events_denied ON audit_events(allowed)
                WHERE allowed = 0;
            "#,
        )?;

        // Record the migration
        conn.execute("INSERT INTO schema_migrations (version) VALUES (9)", [])?;

        Ok(())
    }

       /// Apply migration version 9 - add repository catalog tables
    ///
    /// This migration adds comprehensive repository catalog support for tracking
    /// multiple repositories across different sources (local, remote, config).
    ///
    /// Related spec: specs/Public/Multi-Repository-Support.md
    fn apply_migration_10(conn: &Connection) -> crate::Result<()> {
        conn.execute_batch(
            r#"
            -- Repository catalog table
            -- Stores discovered repositories from various sources (filesystem, config, etc.)
            CREATE TABLE IF NOT EXISTS repository_catalog (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                path TEXT NOT NULL UNIQUE,
                remote_url TEXT,
                current_branch TEXT,
                vcs_type TEXT NOT NULL CHECK(vcs_type IN ('git', 'hg', 'bzr', 'fossil')),
                last_accessed INTEGER NOT NULL,
                state TEXT NOT NULL CHECK(state IN ('healthy', 'dirty', 'inaccessible', 'unknown')) DEFAULT 'unknown',
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );

            -- Repository metadata table for extensible key-value storage
            -- Allows arbitrary metadata without schema changes
            CREATE TABLE IF NOT EXISTS repository_metadata (
                repo_id TEXT NOT NULL,
                key TEXT NOT NULL,
                value TEXT NOT NULL,
                PRIMARY KEY (repo_id, key),
                FOREIGN KEY (repo_id) REFERENCES repository_catalog(id) ON DELETE CASCADE
            );

            -- Indexes for common query patterns
            CREATE INDEX IF NOT EXISTS idx_repository_catalog_path
                ON repository_catalog(path);

            CREATE INDEX IF NOT EXISTS idx_repository_catalog_last_accessed
                ON repository_catalog(last_accessed DESC);

            CREATE INDEX IF NOT EXISTS idx_repository_catalog_remote_url
                ON repository_catalog(remote_url)
                WHERE remote_url IS NOT NULL;

            CREATE INDEX IF NOT EXISTS idx_repository_catalog_state
                ON repository_catalog(state);

            CREATE INDEX IF NOT EXISTS idx_repository_catalog_vcs_type
                ON repository_catalog(vcs_type);

            CREATE INDEX IF NOT EXISTS idx_repository_metadata_repo_id
                ON repository_metadata(repo_id);
            "#,
        )?;

        // Record the migration
        conn.execute("INSERT INTO schema_migrations (version) VALUES (10)", [])?;

        Ok(())
    }

    /// Get the current schema version.
    pub fn current_version(conn: &Connection) -> crate::Result<Option<u32>> {
        let mut stmt = conn.prepare("SELECT MAX(version) FROM schema_migrations")?;

        let version: Option<u32> = stmt.query_row(params![], |row| row.get(0)).ok();

        Ok(version)
    }
}
