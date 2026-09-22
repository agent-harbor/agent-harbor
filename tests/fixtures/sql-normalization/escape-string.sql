-- PostgreSQL escape strings: a backslash-escaped quote does not end the literal.
INSERT INTO t (v) VALUES (E'it\'s -- not a comment'); -- comment
INSERT INTO t (v) VALUES (E'trailing backslash\\'); -- comment
INSERT INTO t (v) VALUES (e'doubled '' quote -- kept'); /* comment */
SELECT CASE'x' -- CASE'x' is the keyword CASE and a plain string
  WHEN 1 THEN 2 END;
