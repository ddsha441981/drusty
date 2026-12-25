#!/usr/bin/env bash
# Schema audit (T-004; ADR-013): every app table must have tenant_id NOT NULL
# and an RLS policy. Uses DATABASE_URL when set (CI), else the dev db service
# (`docker compose up -d db`).
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

if [ -n "${DATABASE_URL:-}" ]; then
    psql_cmd=(psql "${DATABASE_URL}" -v ON_ERROR_STOP=1)
else
    psql_cmd=(docker compose exec -T db psql -v ON_ERROR_STOP=1 -U "${POSTGRES_USER:-drusty}" -d "${POSTGRES_DB:-drusty}")
fi
fail=0

expected_tables="$(printf '%s\n' \
    budget_config call_feedback calls caller_history contact_labels events_outbox keys messages modes \
    pii_map providers retention_runs routes tenants transcripts usage_log | LC_ALL=C sort)"

actual_tables="$("${psql_cmd[@]}" -Atc "
SELECT c.relname
FROM pg_class c
JOIN pg_namespace n ON n.oid = c.relnamespace
WHERE n.nspname = 'public'
  AND c.relkind = 'r'
  AND c.relname <> '_sqlx_migrations'
ORDER BY c.relname;
")"

if [ "${actual_tables}" != "${expected_tables}" ]; then
    echo "FAIL audit: table set mismatch"
    echo "expected:"
    echo "${expected_tables}"
    echo "actual:"
    echo "${actual_tables}"
    fail=1
fi

missing_tenant="$("${psql_cmd[@]}" -Atc "
SELECT c.relname
FROM pg_class c
JOIN pg_namespace n ON n.oid = c.relnamespace
WHERE n.nspname = 'public'
  AND c.relkind = 'r'
  AND c.relname <> '_sqlx_migrations'
  AND NOT EXISTS (
    SELECT 1 FROM pg_attribute a
    WHERE a.attrelid = c.oid
      AND a.attname = 'tenant_id'
      AND a.attnotnull
      AND NOT a.attisdropped
  )
ORDER BY c.relname;
")"

if [ -n "${missing_tenant}" ]; then
    echo "FAIL audit: tables missing tenant_id NOT NULL:"
    echo "${missing_tenant}"
    fail=1
fi

missing_policy="$("${psql_cmd[@]}" -Atc "
SELECT c.relname
FROM pg_class c
JOIN pg_namespace n ON n.oid = c.relnamespace
WHERE n.nspname = 'public'
  AND c.relkind = 'r'
  AND c.relname <> '_sqlx_migrations'
  AND NOT EXISTS (
    SELECT 1 FROM pg_policies p
    WHERE p.schemaname = 'public' AND p.tablename = c.relname
  )
ORDER BY c.relname;
")"

if [ -n "${missing_policy}" ]; then
    echo "FAIL audit: tables missing RLS policy:"
    echo "${missing_policy}"
    fail=1
fi

if [ "${fail}" -ne 0 ]; then
    echo "schema audit: FAILED"
    exit 1
fi

count="$(printf '%s\n' "${actual_tables}" | wc -l | tr -d ' ')"
echo "schema audit: OK (${count} tables, all tenant_id NOT NULL + RLS policy)"
