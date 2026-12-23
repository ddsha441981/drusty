-- 0003_consent_note.up.sql — T-038 (ADR-009): calls.consent_note must be
-- present and non-blank on every call row. NOT NULL is also asserted here so
-- the requirement is explicit even on databases predating T-004's baseline
-- (baseline already declared it NOT NULL; SET NOT NULL is idempotent).

ALTER TABLE calls ALTER COLUMN consent_note SET NOT NULL;

ALTER TABLE calls
    ADD CONSTRAINT calls_consent_note_not_blank CHECK (btrim(consent_note) <> '');
