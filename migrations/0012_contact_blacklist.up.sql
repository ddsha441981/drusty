-- 0012_contact_blacklist.up.sql — T-072: blacklist intent for spam-marked
-- contacts (alias-based rows only; raw numbers stay in the PII vault).
ALTER TABLE contact_labels ADD COLUMN blocked boolean NOT NULL DEFAULT false;
