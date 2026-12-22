#!/usr/bin/env bash
# Purity grep gate (T-001; AGENTS.md §2.1, ADR-014):
# `domain-core` and `ports` must stay pure — no I/O dependencies, no I/O paths,
# no adapter imports and no provider names.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

PURE_CRATES=(crates/domain-core crates/ports)
IO_CRATES='tokio|hyper|axum|reqwest|sqlx|tower|tungstenite|tonic'
IO_PATHS='tokio::net|std::net|std::fs|std::process|adapters::'
PROVIDERS='twilio|exotel|deepgram|sarvam|ollama|fcm'

fail=0

for crate in "${PURE_CRATES[@]}"; do
    if grep -rnE "\b(${IO_CRATES})\b" "${crate}/Cargo.toml"; then
        echo "FAIL purity: I/O dependency in ${crate}/Cargo.toml"
        fail=1
    fi
    if grep -rnE "(${IO_PATHS})" "${crate}/src"; then
        echo "FAIL purity: I/O path or adapter import in ${crate}/src"
        fail=1
    fi
    if grep -rniE "(${PROVIDERS})" "${crate}/src"; then
        echo "FAIL purity: provider name in ${crate}/src"
        fail=1
    fi
done

if [ "${fail}" -ne 0 ]; then
    echo "purity gate: FAILED"
    exit 1
fi

echo "purity gate: OK (domain-core, ports are pure)"
