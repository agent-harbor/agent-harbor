-- Reverse of the M5 executor-gateways + commands migration.
DROP TABLE IF EXISTS session_event_cursors;
DROP TABLE IF EXISTS session_events;
DROP TABLE IF EXISTS executor_command_journal;
DROP TABLE IF EXISTS commands;
DROP TABLE IF EXISTS executor_gateways;
