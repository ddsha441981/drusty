-- 0001_baseline.down.sql — dev-only reverse of 0001_baseline (T-004).
-- Policies and indexes are dropped with their tables.

DROP TABLE IF EXISTS events_outbox;
DROP TABLE IF EXISTS caller_history;
DROP TABLE IF EXISTS transcripts;
DROP TABLE IF EXISTS contact_labels;
DROP TABLE IF EXISTS pii_map;
DROP TABLE IF EXISTS usage_log;
DROP TABLE IF EXISTS routes;
DROP TABLE IF EXISTS keys;
DROP TABLE IF EXISTS providers;
DROP TABLE IF EXISTS calls;
DROP TABLE IF EXISTS tenants;
