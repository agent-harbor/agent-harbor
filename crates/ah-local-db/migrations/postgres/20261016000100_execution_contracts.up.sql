-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Admitted execution contracts (specs/Execution-Profiles.md "Admission";
-- campaign milestone WA5). The PostgreSQL half of the SQLite migration of the
-- same version; see that file for the model.
--
-- * Rows are immutable: a trigger refuses UPDATE and DELETE from any writer,
--   the table owner included (a session's launch record must not change
--   under it, whoever writes).
-- * There is deliberately no foreign key to `tasks`: a task's contract is
--   written before its task row.
--
-- Hosted posture (Hosted-Tenant-Isolation.md): every row belongs to one
-- organization, so `ah-migrate` converges the relation to the forced tenant
-- floor on `org_id` and grants the request role SELECT and INSERT only.

CREATE FUNCTION execution_contracts_immutable() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    RAISE EXCEPTION '% rows are immutable', TG_TABLE_NAME;
END;
$$;

CREATE TABLE execution_contracts (
    org_id             text NOT NULL,
    contract_id        text NOT NULL,
    team_key           text DEFAULT ''::text NOT NULL,
    digest             text NOT NULL,
    document           text NOT NULL,
    origins            text NOT NULL,
    caller_kind        text NOT NULL,
    caller_ref         text,
    task_id            text,
    session_id         text,
    parent_contract_id text,
    idempotency_key    text,
    request_digest     text,
    principal          text,
    scope_workspace    text,
    created_at         text NOT NULL,
    CONSTRAINT execution_contracts_pkey PRIMARY KEY (org_id, contract_id),
    CONSTRAINT execution_contracts_contract_id_check CHECK (contract_id LIKE 'ctr_%'),
    CONSTRAINT execution_contracts_digest_check
        CHECK (digest LIKE 'sha256:%' AND length(digest) = 71),
    CONSTRAINT execution_contracts_caller_kind_check CHECK (caller_kind = ANY (ARRAY[
        'manual'::text, 'schedule'::text, 'delegated-agent'::text, 'sub-session'::text,
        'operation'::text])),
    CONSTRAINT execution_contracts_idempotency_key_check
        CHECK (idempotency_key IS NULL OR length(idempotency_key) > 0),
    CONSTRAINT execution_contracts_subject_check
        CHECK (task_id IS NOT NULL OR session_id IS NOT NULL),
    CONSTRAINT execution_contracts_parent_fkey
        FOREIGN KEY (org_id, parent_contract_id)
        REFERENCES execution_contracts(org_id, contract_id)
);

CREATE UNIQUE INDEX idx_execution_contracts_idempotency
    ON execution_contracts USING btree (org_id, idempotency_key)
    WHERE idempotency_key IS NOT NULL;

CREATE UNIQUE INDEX idx_execution_contracts_task
    ON execution_contracts USING btree (org_id, task_id)
    WHERE task_id IS NOT NULL AND session_id IS NULL;

CREATE UNIQUE INDEX idx_execution_contracts_session
    ON execution_contracts USING btree (org_id, session_id)
    WHERE session_id IS NOT NULL;

CREATE INDEX idx_execution_contracts_parent
    ON execution_contracts USING btree (org_id, parent_contract_id)
    WHERE parent_contract_id IS NOT NULL;

CREATE TRIGGER execution_contracts_immutable
    BEFORE DELETE OR UPDATE ON execution_contracts
    FOR EACH ROW EXECUTE FUNCTION execution_contracts_immutable();
