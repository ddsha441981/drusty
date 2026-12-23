-- 0008_retention_runs.up.sql — T-059: last-run record for the nightly
-- retention/cleanup job, surfaced by the Health API (last run + counts).
CREATE TABLE retention_runs (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid NOT NULL REFERENCES tenants(id),
    run_at timestamptz NOT NULL,
    calls_deleted int NOT NULL,
    transcripts_deleted int NOT NULL,
    history_deleted int NOT NULL,
    outbox_deleted int NOT NULL
);

CREATE INDEX retention_runs_tenant_run_idx ON retention_runs (tenant_id, run_at DESC);

CREATE POLICY tenant_isolation ON retention_runs
    USING (tenant_id = current_setting('app.tenant_id', true)::uuid)
    WITH CHECK (tenant_id = current_setting('app.tenant_id', true)::uuid);
