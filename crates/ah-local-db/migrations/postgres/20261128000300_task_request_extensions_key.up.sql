-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- PostgreSQL twin of 20261128000300_task_request_extensions_key (the SQLite
-- file explains why): a session's `runtime_config` key `extras_request`
-- becomes `extensions_request`, and a `task` scheduled task's
-- `task_payload_json.extras` becomes `task_payload_json.extensions`. Both
-- columns are text holding JSON the server wrote with serde_json; a row that
-- already has the new key is left as it is.
--
-- Row-level security is lifted for the two updates only, as
-- 20261017000200_extensions_fragment does, so every organization's rows are
-- rewritten, and restored as it was found.

DO $ah_task_request_extensions_key$
DECLARE
    sessions_forced boolean;
    scheduled_forced boolean;
BEGIN
    SELECT relforcerowsecurity INTO sessions_forced
      FROM pg_catalog.pg_class WHERE oid = 'sessions'::regclass;
    SELECT relforcerowsecurity INTO scheduled_forced
      FROM pg_catalog.pg_class WHERE oid = 'scheduled_tasks'::regclass;
    ALTER TABLE sessions NO FORCE ROW LEVEL SECURITY;
    ALTER TABLE scheduled_tasks NO FORCE ROW LEVEL SECURITY;

    UPDATE sessions AS s
       SET runtime_config = ((s.runtime_config::jsonb - 'extras_request')
               || jsonb_build_object('extensions_request',
                                     s.runtime_config::jsonb -> 'extras_request'))::text
     WHERE s.runtime_config LIKE '%"extras_request"%'
       AND s.runtime_config::jsonb ? 'extras_request'
       AND NOT (s.runtime_config::jsonb ? 'extensions_request');

    UPDATE scheduled_tasks AS t
       SET target_spec_json = jsonb_set(
               t.target_spec_json::jsonb #- '{task_payload_json,extras}',
               '{task_payload_json,extensions}',
               t.target_spec_json::jsonb #> '{task_payload_json,extras}')::text
     WHERE t.target_spec_json LIKE '%"extras"%'
       AND t.target_spec_json::jsonb ->> 'kind' = 'task'
       AND t.target_spec_json::jsonb #> '{task_payload_json,extras}' IS NOT NULL
       AND t.target_spec_json::jsonb #> '{task_payload_json,extensions}' IS NULL;

    IF sessions_forced THEN
        ALTER TABLE sessions FORCE ROW LEVEL SECURITY;
    END IF;
    IF scheduled_forced THEN
        ALTER TABLE scheduled_tasks FORCE ROW LEVEL SECURITY;
    END IF;
END
$ah_task_request_extensions_key$;
