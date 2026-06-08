-- Reverse of M8.d capability advertisement persistence migration.
DROP INDEX IF EXISTS executor_features_name;
DROP TABLE IF EXISTS executor_features;
