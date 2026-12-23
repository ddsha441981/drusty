-- 0006_call_summaries.up.sql — T-055: structured post-call summary payload.
-- calls.summary already exists in the baseline; this adds the action items
-- array written by the async summary job (summary task route).
ALTER TABLE calls
    ADD COLUMN action_items jsonb NOT NULL DEFAULT '[]'::jsonb
    CHECK (jsonb_typeof(action_items) = 'array');
