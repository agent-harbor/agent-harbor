-- Roll back the F.4 awaiting-reason payload column.
ALTER TABLE delegated_agent_sessions DROP COLUMN state_payload;
