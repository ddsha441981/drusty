-- 0015_messages.up.sql — T-053: structured message-taking rows with consent
-- note. One message per call; reason/callback text is scrubbed by the memory
-- layer before SQL. Every table is tenant-scoped with an RLS policy stub.
CREATE TABLE messages (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid NOT NULL REFERENCES tenants(id),
    call_id uuid NOT NULL REFERENCES calls(id) ON DELETE CASCADE,
    alias text NOT NULL,
    label text,
    masked text NOT NULL,
    reason text NOT NULL CHECK (btrim(reason) <> ''),
    callback_pref text NOT NULL CHECK (btrim(callback_pref) <> ''),
    urgency int NOT NULL DEFAULT 0 CHECK (urgency BETWEEN 0 AND 3),
    consent_note text NOT NULL CHECK (btrim(consent_note) <> ''),
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (tenant_id, call_id)
);

CREATE INDEX messages_tenant_created_idx ON messages (tenant_id, created_at DESC);

CREATE POLICY tenant_isolation ON messages
    USING (tenant_id = current_setting('app.tenant_id', true)::uuid)
    WITH CHECK (tenant_id = current_setting('app.tenant_id', true)::uuid);
