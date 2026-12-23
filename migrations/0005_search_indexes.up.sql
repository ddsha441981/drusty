-- 0005_search_indexes.up.sql — T-054: call + transcript search indices
-- (alias, ts) for the calls list and transcript search (T-064 consumer).

CREATE INDEX IF NOT EXISTS calls_tenant_alias_started_idx
    ON calls (tenant_id, alias, started_at DESC);
CREATE INDEX IF NOT EXISTS calls_tenant_started_idx
    ON calls (tenant_id, started_at DESC);
CREATE INDEX IF NOT EXISTS transcripts_tenant_ts_idx
    ON transcripts (tenant_id, ts DESC);
