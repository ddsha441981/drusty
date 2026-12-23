-- 0007_call_feedback.up.sql — T-058: one thumbs rating per call, keyed by the
-- call's mode config prompt version (policy::modes::prompt_version) so stats
-- follow prompt changes. One row per (tenant, call): re-rating upserts.
CREATE TABLE call_feedback (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid NOT NULL REFERENCES tenants(id),
    call_id uuid NOT NULL REFERENCES calls(id) ON DELETE CASCADE,
    mode text NOT NULL,
    prompt_version text NOT NULL,
    rating text NOT NULL CHECK (rating IN ('up', 'down')),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (tenant_id, call_id)
);

CREATE INDEX call_feedback_tenant_mode_idx
    ON call_feedback (tenant_id, mode, prompt_version);

CREATE POLICY tenant_isolation ON call_feedback
    USING (tenant_id = current_setting('app.tenant_id', true)::uuid)
    WITH CHECK (tenant_id = current_setting('app.tenant_id', true)::uuid);
