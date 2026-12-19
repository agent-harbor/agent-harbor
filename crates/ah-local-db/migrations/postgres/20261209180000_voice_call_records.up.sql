-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The hub's call records. The PostgreSQL half of the SQLite migration of the
-- same version; see that file for the model. Times are `bigint`, the type the
-- SQLite INTEGER values decode to through the `Any` driver. Row-level security
-- and grants are `ah-migrate`'s (specs/Hosted-Tenant-Isolation.md).

CREATE TABLE voice_call_records (
    org_id         text NOT NULL,
    record_id      text NOT NULL,
    kind           text NOT NULL,
    call_id        text,
    title          text NOT NULL,
    outcome        text,
    answered_on    text,
    end_reason     text,
    origin_json    text,
    decisions_json text NOT NULL DEFAULT '[]',
    verdicts_json  text NOT NULL DEFAULT '[]',
    rang_at_ms     bigint NOT NULL,
    answered_at_ms bigint,
    ended_at_ms    bigint,
    updated_at_ms  bigint NOT NULL,
    CONSTRAINT voice_call_records_pkey PRIMARY KEY (org_id, record_id),
    CONSTRAINT voice_call_records_org_id_check CHECK (length(org_id) > 0),
    CONSTRAINT voice_call_records_record_id_check CHECK (length(record_id) BETWEEN 1 AND 256),
    CONSTRAINT voice_call_records_kind_check CHECK (length(kind) BETWEEN 1 AND 64),
    CONSTRAINT voice_call_records_call_id_check
        CHECK (call_id IS NULL OR length(call_id) BETWEEN 1 AND 256)
);

CREATE INDEX voice_call_records_org_rang
    ON voice_call_records USING btree (org_id, rang_at_ms);
