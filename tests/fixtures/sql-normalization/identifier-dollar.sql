-- `$` continuing an identifier is not a dollar-quote tag.
SELECT a$b$ FROM t; -- c
SELECT $1 FROM t; -- a positional parameter is not a tag either
SELECT $tag$ -- inside $tag$ FROM t; -- outside
