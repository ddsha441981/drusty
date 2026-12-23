-- 0011_budget_config.up.sql — T-065 (ADR-010/ADR-011): tenant-scoped budget
-- config (spend caps, alert threshold, auto-degrade rule) consumed by T-077.
CREATE TABLE budget_config (
    tenant_id uuid PRIMARY KEY REFERENCES tenants(id),
    alert_threshold double precision NOT NULL DEFAULT 0.8
        CHECK (alert_threshold > 0 AND alert_threshold < 1),
    breach_action text NOT NULL DEFAULT 'degrade_ladder'
        CHECK (breach_action IN ('degrade_ladder', 'message_only', 'alert_only')),
    caps jsonb NOT NULL DEFAULT '{"tenant":{},"tasks":{}}'::jsonb,
    updated_at timestamptz NOT NULL DEFAULT now()
);

CREATE POLICY tenant_isolation ON budget_config
    USING (tenant_id = current_setting('app.tenant_id', true)::uuid)
    WITH CHECK (tenant_id = current_setting('app.tenant_id', true)::uuid);

INSERT INTO budget_config (tenant_id)
VALUES ('00000000-0000-0000-0000-000000000001')
ON CONFLICT (tenant_id) DO NOTHING;
