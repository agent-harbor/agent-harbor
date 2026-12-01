-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- A task request's per-task Extension overrides are the field `extensions`,
-- no longer `extras` (milestones/2026-09-25-Extensions.milestones.org, M5;
-- specs/REST-Service/API.md "Per-task Extension overrides"). The server reads
-- only the new key and refuses a request that sends the old one, so a stored
-- request that still names it would relaunch WITHOUT the Extensions its task
-- asked for, or be refused when its schedule fires. Each stored request is
-- therefore rewritten in place, on both engines (the PostgreSQL file is this
-- one's twin):
--
-- * a session's persisted runtime configuration (`sessions.runtime_config`)
--   keeps the request it was launched with under `extras_request`; that key
--   becomes `extensions_request`;
-- * a scheduled task's request (`scheduled_tasks.target_spec_json`, kind
--   `task`) carries it at `task_payload_json.extras`; that becomes
--   `task_payload_json.extensions`.
--
-- The value moves unchanged, and every other key is kept. A document that
-- already has the new key is left as it is rather than merged (nothing
-- writes both); a scheduled task left that way is refused when it fires,
-- naming the key. A runtime configuration or target that is not valid JSON
-- is left for its reader to report, as before.
--
-- `json(...)` keeps the moved value a JSON value rather than a quoted string
-- (https://www.sqlite.org/json1.html#jset); `->` reads it as JSON text
-- (https://www.sqlite.org/json1.html#jptr).

UPDATE sessions
   SET runtime_config = json_set(
           json_remove(runtime_config, '$.extras_request'),
           '$.extensions_request',
           json(runtime_config -> '$.extras_request'))
 WHERE runtime_config IS NOT NULL
   AND json_valid(runtime_config)
   AND json_type(runtime_config, '$.extras_request') IS NOT NULL
   AND json_type(runtime_config, '$.extensions_request') IS NULL;

UPDATE scheduled_tasks
   SET target_spec_json = json_set(
           json_remove(target_spec_json, '$.task_payload_json.extras'),
           '$.task_payload_json.extensions',
           json(target_spec_json -> '$.task_payload_json.extras'))
 WHERE json_valid(target_spec_json)
   AND json_extract(target_spec_json, '$.kind') = 'task'
   AND json_type(target_spec_json, '$.task_payload_json.extras') IS NOT NULL
   AND json_type(target_spec_json, '$.task_payload_json.extensions') IS NULL;
