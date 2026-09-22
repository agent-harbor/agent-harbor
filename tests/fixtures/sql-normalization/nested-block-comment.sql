-- Block comments do NOT nest here (SQLite semantics, the conservative choice):
-- everything after the first */ is meat, even though PostgreSQL would keep
-- commenting until the second */.
SELECT 1 /* outer /* inner */ tail */ FROM t;
