-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261128000300_task_request_extensions_key: a session's
-- `extensions_request` is `extras_request` again, and a scheduled task's
-- `task_payload_json.extensions` is `task_payload_json.extras`. A document
-- that already has the old key is left as it is.

UPDATE sessions
   SET runtime_config = json_set(
           json_remove(runtime_config, '$.extensions_request'),
           '$.extras_request',
           json(runtime_config -> '$.extensions_request'))
 WHERE runtime_config IS NOT NULL
   AND json_valid(runtime_config)
   AND json_type(runtime_config, '$.extensions_request') IS NOT NULL
   AND json_type(runtime_config, '$.extras_request') IS NULL;

UPDATE scheduled_tasks
   SET target_spec_json = json_set(
           json_remove(target_spec_json, '$.task_payload_json.extensions'),
           '$.task_payload_json.extras',
           json(target_spec_json -> '$.task_payload_json.extensions'))
 WHERE json_valid(target_spec_json)
   AND json_extract(target_spec_json, '$.kind') = 'task'
   AND json_type(target_spec_json, '$.task_payload_json.extensions') IS NOT NULL
   AND json_type(target_spec_json, '$.task_payload_json.extras') IS NULL;
