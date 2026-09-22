-- A `--` inside a string literal is data, not a comment.
INSERT INTO settings (key, value) VALUES ('note', '-- keep me'); -- drop me
INSERT INTO settings (key, value) VALUES ('dash', 'a--b');
