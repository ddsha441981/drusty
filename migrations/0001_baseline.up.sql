-- 0001_baseline.up.sql — day-1 Postgres schema (T-004; ADR-012, ADR-013).
-- Every table carries tenant_id NOT NULL and an RLS policy stub; the policy is
-- created now and takes effect when RLS is enabled at the SaaS flip (EPIC-12/T-084).
-- Baseline table set: references/architecture-spec.md §5.

CREATE TABLE tenants (
    id uuid PRIMARY KEY,
    tenant_id uuid NOT NULL UNIQUE CHECK (tenant_id = id),
    name text NOT NULL,
    plan text NOT NULL DEFAULT 'personal',
    tz text NOT NULL DEFAULT 'Asia/Kolkata',
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE calls (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid NOT NULL REFERENCES tenants(id),
    call_sid text NOT NULL,
    alias text NOT NULL,
    mode text NOT NULL DEFAULT 'anonymous',
    flow text NOT NULL DEFAULT 'direct',
    started_at timestamptz NOT NULL DEFAULT now(),
    ended_at timestamptz,
    consent_note text NOT NULL,
    summary text,
    reason text,
    urgency_max int NOT NULL DEFAULT 0,
    UNIQUE (tenant_id, call_sid)
);

CREATE TABLE providers (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid NOT NULL REFERENCES tenants(id),
    name text NOT NULL,
    base_url text NOT NULL,
    kind text NOT NULL,
    priority int NOT NULL DEFAULT 100,
    weight int NOT NULL DEFAULT 1,
    enabled boolean NOT NULL DEFAULT true,
    status text NOT NULL DEFAULT 'unknown',
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (tenant_id, name)
);

CREATE TABLE keys (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid NOT NULL REFERENCES tenants(id),
    provider_id uuid NOT NULL REFERENCES providers(id),
    key_enc bytea NOT NULL,
    label text NOT NULL,
    enabled boolean NOT NULL DEFAULT true,
    cooldown_until timestamptz,
    tpm_used int NOT NULL DEFAULT 0,
    rpm_used int NOT NULL DEFAULT 0
);

CREATE TABLE routes (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid NOT NULL REFERENCES tenants(id),
    task text NOT NULL,
    level int NOT NULL,
    provider_id uuid NOT NULL REFERENCES providers(id),
    model text NOT NULL,
    params jsonb NOT NULL DEFAULT '{}'::jsonb,
    UNIQUE (tenant_id, task, level)
);

CREATE TABLE usage_log (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid NOT NULL REFERENCES tenants(id),
    ts timestamptz NOT NULL DEFAULT now(),
    call_id uuid REFERENCES calls(id),
    provider_id uuid REFERENCES providers(id),
    key_id uuid REFERENCES keys(id),
    task text NOT NULL,
    model text NOT NULL,
    in_tok int NOT NULL DEFAULT 0,
    out_tok int NOT NULL DEFAULT 0,
    cost_est numeric(12, 6) NOT NULL DEFAULT 0,
    latency_ms int NOT NULL DEFAULT 0
);

CREATE TABLE pii_map (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid NOT NULL REFERENCES tenants(id),
    alias text NOT NULL,
    enc_real bytea NOT NULL,
    kind text NOT NULL DEFAULT 'number',
    UNIQUE (tenant_id, alias)
);

CREATE TABLE contact_labels (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid NOT NULL REFERENCES tenants(id),
    alias text NOT NULL,
    label text NOT NULL,
    pinned_mode text,
    UNIQUE (tenant_id, alias)
);

CREATE TABLE transcripts (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid NOT NULL REFERENCES tenants(id),
    call_id uuid NOT NULL REFERENCES calls(id) ON DELETE CASCADE,
    ts timestamptz NOT NULL DEFAULT now(),
    role text NOT NULL,
    text_masked text NOT NULL
);

CREATE TABLE caller_history (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid NOT NULL REFERENCES tenants(id),
    alias text NOT NULL,
    summary text NOT NULL,
    ts timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE events_outbox (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid NOT NULL REFERENCES tenants(id),
    ts timestamptz NOT NULL DEFAULT now(),
    kind text NOT NULL,
    payload jsonb NOT NULL DEFAULT '{}'::jsonb,
    delivered boolean NOT NULL DEFAULT false
);

-- Indexes: transcript text search + time-ordered reads.
CREATE INDEX transcripts_text_masked_tsv_idx
    ON transcripts USING gin (to_tsvector('simple', text_masked));
CREATE INDEX transcripts_tenant_call_ts_idx ON transcripts (tenant_id, call_id, ts);
CREATE INDEX usage_log_tenant_ts_idx ON usage_log (tenant_id, ts DESC);

-- RLS policy stubs (one per table): tenant isolation via app.tenant_id.
-- Not enabled yet — flipped on at SaaS launch (T-084 audit checks coverage).
CREATE POLICY tenant_isolation ON tenants
    USING (tenant_id = current_setting('app.tenant_id', true)::uuid)
    WITH CHECK (tenant_id = current_setting('app.tenant_id', true)::uuid);
CREATE POLICY tenant_isolation ON calls
    USING (tenant_id = current_setting('app.tenant_id', true)::uuid)
    WITH CHECK (tenant_id = current_setting('app.tenant_id', true)::uuid);
CREATE POLICY tenant_isolation ON providers
    USING (tenant_id = current_setting('app.tenant_id', true)::uuid)
    WITH CHECK (tenant_id = current_setting('app.tenant_id', true)::uuid);
CREATE POLICY tenant_isolation ON keys
    USING (tenant_id = current_setting('app.tenant_id', true)::uuid)
    WITH CHECK (tenant_id = current_setting('app.tenant_id', true)::uuid);
CREATE POLICY tenant_isolation ON routes
    USING (tenant_id = current_setting('app.tenant_id', true)::uuid)
    WITH CHECK (tenant_id = current_setting('app.tenant_id', true)::uuid);
CREATE POLICY tenant_isolation ON usage_log
    USING (tenant_id = current_setting('app.tenant_id', true)::uuid)
    WITH CHECK (tenant_id = current_setting('app.tenant_id', true)::uuid);
CREATE POLICY tenant_isolation ON pii_map
    USING (tenant_id = current_setting('app.tenant_id', true)::uuid)
    WITH CHECK (tenant_id = current_setting('app.tenant_id', true)::uuid);
CREATE POLICY tenant_isolation ON contact_labels
    USING (tenant_id = current_setting('app.tenant_id', true)::uuid)
    WITH CHECK (tenant_id = current_setting('app.tenant_id', true)::uuid);
CREATE POLICY tenant_isolation ON transcripts
    USING (tenant_id = current_setting('app.tenant_id', true)::uuid)
    WITH CHECK (tenant_id = current_setting('app.tenant_id', true)::uuid);
CREATE POLICY tenant_isolation ON caller_history
    USING (tenant_id = current_setting('app.tenant_id', true)::uuid)
    WITH CHECK (tenant_id = current_setting('app.tenant_id', true)::uuid);
CREATE POLICY tenant_isolation ON events_outbox
    USING (tenant_id = current_setting('app.tenant_id', true)::uuid)
    WITH CHECK (tenant_id = current_setting('app.tenant_id', true)::uuid);

-- Seed: the single personal tenant used by v1 (ADR-013; SaaS flip adds more).
INSERT INTO tenants (id, tenant_id, name, plan, tz)
VALUES (
    '00000000-0000-0000-0000-000000000001',
    '00000000-0000-0000-0000-000000000001',
    'personal',
    'personal',
    'Asia/Kolkata'
);
