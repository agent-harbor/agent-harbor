-- Durable-Execution-State-and-HA M6: drop the coordinated hot-upgrade
-- salvage-window extension table.

DROP TABLE IF EXISTS salvage_window_extensions;
