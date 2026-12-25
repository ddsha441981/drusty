#!/usr/bin/env bash
# T-052 drill: synthetic-latency watchdog pass-through timeline (engage +
# recover via tests/watchdog_pass_through.rs), forced gateway hard-failure
# serving the static FallbackUrl TwiML, and watchdog state on /health.
# Dev-only; no Twilio account or network needed.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

PORT="${DRILL_PORT:-18083}"
BASE="http://127.0.0.1:${PORT}"
PUBLIC="http://gateway.test"   # non-https → inbound hard failure (invalid_public_url)
TOKEN="drill-auth-token-0123456789"
SID="AC00000000000000000000000000000001"
CALL="CA1234567890abcdef1234567890abcdef"
LOG="$(mktemp /tmp/drusty-t052-drill.XXXXXX.log)"
TIMELINE="$(mktemp /tmp/drusty-t052-timeline.XXXXXX.txt)"

sign() { # sign <url> <key=value>...
    python3 - "$TOKEN" "$@" <<'PY'
import base64, hashlib, hmac, sys
token, url, *pairs = sys.argv[1:]
params = sorted(tuple(p.split("=", 1)) for p in pairs)
data = url + "".join(k + v for k, v in params)
print(base64.b64encode(hmac.new(token.encode(), data.encode(), hashlib.sha1).digest()).decode())
PY
}

fail=0
check() { # check <label> <expected-substring> <actual>
    if [[ "$3" == *"$2"* ]]; then echo "PASS $1"; else echo "FAIL $1: $3"; fail=1; fi
}

# 1. Synthetic-latency test: p95 > 3 s for 2 min engages pass-through and a
# healthy rolling window recovers; paste the printed watchdog timeline.
echo "--- watchdog timeline (synthetic latency) ---"
cargo test -q -p gateway --test watchdog_pass_through -- --nocapture >"$TIMELINE" 2>&1
grep "watchdog timeline:" "$TIMELINE" || true
grep -q "watchdog timeline: pass_through_entered" "$TIMELINE" \
    && echo "PASS synthetic latency: pass-through engaged" \
    || { echo "FAIL synthetic latency: pass-through did not engage"; cat "$TIMELINE"; fail=1; }
grep -q "watchdog timeline: pass_through_recovered" "$TIMELINE" \
    && echo "PASS synthetic latency: pass-through recovered" \
    || { echo "FAIL synthetic latency: pass-through did not recover"; cat "$TIMELINE"; fail=1; }

# 2. Gateway forced hard failure serves the static FallbackUrl TwiML.
TARGET_DIR="${CARGO_TARGET_DIR:-./target}"
cargo build -q -p gateway
TWILIO_ACCOUNT_SID="$SID" TWILIO_AUTH_TOKEN="$TOKEN" \
GATEWAY_PUBLIC_URL="$PUBLIC" GATEWAY_ADDR="127.0.0.1:${PORT}" \
    "$TARGET_DIR/debug/gateway" >"$LOG" 2>&1 &
GW_PID=$!
trap 'kill "$GW_PID" 2>/dev/null || true; rm -f "$LOG" "$TIMELINE"' EXIT
sleep 1

FALLBACK='<Response><Dial timeout="20"><Client>owner-app</Client></Dial><Record transcribe="false" action="/telephony/voicemail"/></Response>'
INBOUND_URL="${PUBLIC}/telephony/voice/inbound"
INBOUND_SIG="$(sign "$INBOUND_URL" "AccountSid=$SID" "CallSid=$CALL" "CallStatus=ringing" "From=+919876543210" "To=+911234567890")"
INBOUND_BODY="AccountSid=${SID}&CallSid=${CALL}&CallStatus=ringing&From=%2B919876543210&To=%2B911234567890"
INBOUND_TWIML="$(curl -s -X POST "${BASE}/telephony/voice/inbound" \
    -H 'Content-Type: application/x-www-form-urlencoded' \
    -H "X-Twilio-Signature: $INBOUND_SIG" --data "$INBOUND_BODY")"
check "forced failure serves fallback TwiML" "$FALLBACK" "$INBOUND_TWIML"
if [[ "$INBOUND_TWIML" == *"<Number>"* ]]; then echo "FAIL fallback contains PSTN <Number>"; fail=1; fi

FALLBACK_BODY="$(curl -s -X POST "${BASE}/telephony/voice/fallback")"
check "FallbackUrl route serves static TwiML" "$FALLBACK" "$FALLBACK_BODY"

# 3. Health shows watchdog state (normal before any samples) + event log field.
HEALTH="$(curl -s "${BASE}/health")"
check "health status ok" '"status":"ok"' "$HEALTH"
check "health watchdog state" '"state":"normal"' "$HEALTH"
check "health watchdog budget" '"budget_ms":3000' "$HEALTH"
check "health watchdog sustain" '"sustain_ms":120000' "$HEALTH"
check "health watchdog events" '"events":[]' "$HEALTH"

sleep 0.2
kill "$GW_PID" 2>/dev/null || true
wait "$GW_PID" 2>/dev/null || true
grep -q '"event":"fallback_twiml_served"' "$LOG" && echo "PASS log: fallback_twiml_served" || { echo "FAIL log: fallback_twiml_served"; fail=1; }
grep -q '"reason":"invalid_public_url"' "$LOG" && echo "PASS log: hard failure reason" || { echo "FAIL log: hard failure reason"; fail=1; }
if grep -q '"source":"fallback_url"' "$LOG"; then echo "PASS log: FallbackUrl route served"; else echo "FAIL log: FallbackUrl route served"; fail=1; fi
if grep -q '9876543210' "$LOG"; then echo "FAIL log leaks raw number"; fail=1; fi

if [ "$fail" -ne 0 ]; then exit 1; fi
echo "T-052 drill passed."
