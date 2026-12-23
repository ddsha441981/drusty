-- 0006_call_summaries.down.sql — dev-only reverse of 0006_call_summaries (T-055).
ALTER TABLE calls DROP COLUMN IF EXISTS action_items;
