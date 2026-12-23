-- 0003_consent_note.down.sql — dev-only reverse of 0003_consent_note (T-038).
-- NOT NULL stays (baseline T-004 owns it).

ALTER TABLE calls DROP CONSTRAINT IF EXISTS calls_consent_note_not_blank;
