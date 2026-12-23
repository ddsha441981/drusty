-- 0002_seed_routes.up.sql — seed providers + task routes for the personal
-- tenant (T-020; ADR-011). Provider endpoints per F-14 (verified-facts).
-- Keys are NOT seeded here — they enter through the vault (T-016/T-022).
--
-- Initial degradation ladder (free first? no — best-first, budget flag downgrades):
--   brain / classify / summary: level 1 = OpenRouter cloud (Paid),
--                               level 2 = local Ollama (Free)
--   embed:                      level 1 = local Ollama nomic-embed-text (Free)

INSERT INTO providers (id, tenant_id, name, base_url, kind, priority, weight, enabled, status)
VALUES
    ('00000000-0000-0000-0000-000000000101',
     '00000000-0000-0000-0000-000000000001',
     'openrouter', 'https://openrouter.ai/api/v1', 'openai-compatible', 10, 1, true, 'unknown'),
    ('00000000-0000-0000-0000-000000000102',
     '00000000-0000-0000-0000-000000000001',
     'ollama', 'http://localhost:11434/v1', 'local', 100, 1, true, 'unknown')
ON CONFLICT (tenant_id, name) DO NOTHING;

INSERT INTO routes (tenant_id, task, level, provider_id, model, params)
VALUES
    ('00000000-0000-0000-0000-000000000001', 'brain', 1,
     '00000000-0000-0000-0000-000000000101', 'google/gemini-4-neon', '{"temperature": 0.4}'::jsonb),
    ('00000000-0000-0000-0000-000000000001', 'brain', 2,
     '00000000-0000-0000-0000-000000000102', 'qwen2.5:14b', '{}'::jsonb),
    ('00000000-0000-0000-0000-000000000001', 'classify', 1,
     '00000000-0000-0000-0000-000000000101', 'qwen/qwen3.7-flash', '{"temperature": 0}'::jsonb),
    ('00000000-0000-0000-0000-000000000001', 'classify', 2,
     '00000000-0000-0000-0000-000000000102', 'llama3.2', '{}'::jsonb),
    ('00000000-0000-0000-0000-000000000001', 'summary', 1,
     '00000000-0000-0000-0000-000000000101', 'qwen/qwen3.7-flash', '{"temperature": 0.2}'::jsonb),
    ('00000000-0000-0000-0000-000000000001', 'summary', 2,
     '00000000-0000-0000-0000-000000000102', 'llama3.2', '{}'::jsonb),
    ('00000000-0000-0000-0000-000000000001', 'embed', 1,
     '00000000-0000-0000-0000-000000000102', 'nomic-embed-text', '{}'::jsonb)
ON CONFLICT (tenant_id, task, level) DO NOTHING;
