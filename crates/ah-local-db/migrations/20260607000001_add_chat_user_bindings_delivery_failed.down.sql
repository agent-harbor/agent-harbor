-- Reverse the Email-Channel M2 column addition.  SQLite supports
-- ALTER TABLE ... DROP COLUMN natively as of 3.35; we use the standard
-- shape so the rollback is symmetric with the .up.sql.

ALTER TABLE chat_user_bindings DROP COLUMN delivery_failed_at;
