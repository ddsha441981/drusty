-- 0005_search_indexes.down.sql — T-054 rollback (dev only).
DROP INDEX IF EXISTS transcripts_tenant_ts_idx;
DROP INDEX IF EXISTS calls_tenant_started_idx;
DROP INDEX IF EXISTS calls_tenant_alias_started_idx;
