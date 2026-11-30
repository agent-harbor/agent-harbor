-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261128000300_task_request_extensions_key on PostgreSQL: a
-- session's `extensions_request` is `extras_request` again, and a scheduled
-- task's `task_payload_json.extensions` is `task_payload_json.extras`. A row
-- that already has the old key is left as it is.

DO $ah_task_request_extensions_key_down$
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
       SET runtime_config = ((s.runtime_config::jsonb - 'extensions_request')
               || jsonb_build_object('extras_request',
                                     s.runtime_config::jsonb -> 'extensions_request'))::text
     WHERE s.runtime_config LIKE '%"extensions_request"%'
       AND s.runtime_config::jsonb ? 'extensions_request'
       AND NOT (s.runtime_config::jsonb ? 'extras_request');

    UPDATE scheduled_tasks AS t
       SET target_spec_json = jsonb_set(
               t.target_spec_json::jsonb #- '{task_payload_json,extensions}',
               '{task_payload_json,extras}',
               t.target_spec_json::jsonb #> '{task_payload_json,extensions}')::text
     WHERE t.target_spec_json LIKE '%"extensions"%'
       AND t.target_spec_json::jsonb ->> 'kind' = 'task'
       AND t.target_spec_json::jsonb #> '{task_payload_json,extensions}' IS NOT NULL
       AND t.target_spec_json::jsonb #> '{task_payload_json,extras}' IS NULL;

    IF sessions_forced THEN
        ALTER TABLE sessions FORCE ROW LEVEL SECURITY;
    END IF;
    IF scheduled_forced THEN
        ALTER TABLE scheduled_tasks FORCE ROW LEVEL SECURITY;
    END IF;
END
$ah_task_request_extensions_key_down$;
