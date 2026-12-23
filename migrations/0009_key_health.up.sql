-- 0009_key_health.up.sql — T-062: per-key request/error counters so the
-- Providers page health table can show live usage per masked key.
ALTER TABLE keys
    ADD COLUMN request_count int NOT NULL DEFAULT 0,
    ADD COLUMN error_count int NOT NULL DEFAULT 0;
