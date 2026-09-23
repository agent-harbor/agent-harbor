-- Ünïcödé in comments is dropped, in literals and identifiers it is kept: 日本語
INSERT INTO t ("naïve", v) VALUES ('café -- ☕', 'ü'); -- ✓
