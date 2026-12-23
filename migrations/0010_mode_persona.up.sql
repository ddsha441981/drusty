-- 0010_mode_persona.up.sql — T-063: editable persona name per mode config
-- (Modes editor; Girlfriend persona remains a Tier-3 placeholder for now).
ALTER TABLE modes ADD COLUMN persona_name text NOT NULL DEFAULT 'drusty';
