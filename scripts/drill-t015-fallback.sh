#!/usr/bin/env bash
# Forced-failure drill (T-015, ADR-003): proves the failsafe fallback TwiML
# answers when the gateway's inbound path fails, and that the voicemail action
# logs the recording event. Dev-only; no Twilio account or network needed.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

PORT="${DRILL_PORT:-18082}"
BASE="http://127.0.0.1:${PORT}"
PUBLIC="http://gateway.test"   # non-https → inbound webhook rejects with 500 invalid_public_url
TOKEN="drill-auth-token-0123456789"
SID="AC00000000000000000000000000000001"
CALL="CA1234567890abcdef1234567890abcdef"
LOG="$(mktemp /tmp/drusty-t015-drill.XXXXXX.log)"

sign() { # sign <url> <key=value>...
    python3 - "$TOKEN" "$@" <<'PY'
import base64, hashlib, hmac, sys
token, url, *pairs = sys.argv[1:]
params = sorted(tuple(p.split("=", 1)) for p in pairs)
data = url + "".join(k + v for k, v in params)
print(base64.b64encode(hmac.new(token.encode(), data.encode(), hashlib.sha1).digest()).decode())
PY
}

TARGET_DIR="${CARGO_TARGET_DIR:-./target}"
cargo build -q -p gateway
TWILIO_ACCOUNT_SID="$SID" TWILIO_AUTH_TOKEN="$TOKEN" \
GATEWAY_PUBLIC_URL="$PUBLIC" GATEWAY_ADDR="127.0.0.1:${PORT}" \
    "$TARGET_DIR/debug/gateway" >"$LOG" 2>&1 &
GW_PID=$!
trap 'kill "$GW_PID" 2>/dev/null || true; rm -f "$LOG"' EXIT
sleep 1

fail=0
check() { # check <label> <expected-substring> <actual>
    if [[ "$3" == *"$2"* ]]; then echo "PASS $1"; else echo "FAIL $1: $3"; fail=1; fi
}

# 1. Forced gateway error: inbound webhook can't derive the wss:// URL →
# serves the static failsafe fallback TwiML directly (T-052 hard-failure wiring).
INBOUND_URL="${PUBLIC}/telephony/voice/inbound"
INBOUND_SIG="$(sign "$INBOUND_URL" "AccountSid=$SID" "CallSid=$CALL" "CallStatus=ringing" "From=+919876543210" "To=+911234567890")"
INBOUND_BODY="AccountSid=${SID}&CallSid=${CALL}&CallStatus=ringing&From=%2B919876543210&To=%2B911234567890"
INBOUND_TWIML="$(curl -s -X POST "${BASE}/telephony/voice/inbound" \
    -H 'Content-Type: application/x-www-form-urlencoded' \
    -H "X-Twilio-Signature: $INBOUND_SIG" --data "$INBOUND_BODY")"
check "forced gateway error serves fallback TwiML" \
    '<Response><Dial timeout="20"><Client>owner-app</Client></Dial><Record transcribe="false" action="/telephony/voicemail"/></Response>' \
    "$INBOUND_TWIML"
if [[ "$INBOUND_TWIML" == *"<Number>"* ]]; then echo "FAIL hard-failure fallback contains PSTN <Number>"; fail=1; fi

# 2. FallbackUrl answer serves dial-app + voicemail record TwiML.
FALLBACK_BODY="$(curl -s -X POST "${BASE}/telephony/voice/fallback")"
check "fallback TwiML" \
    '<Response><Dial timeout="20"><Client>owner-app</Client></Dial><Record transcribe="false" action="/telephony/voicemail"/></Response>' \
    "$FALLBACK_BODY"
if [[ "$FALLBACK_BODY" == *"<Number>"* ]]; then echo "FAIL fallback contains PSTN <Number>"; fail=1; fi

# 3. Voicemail record action is signed, logged, acknowledged.
VM_URL="${PUBLIC}/telephony/voicemail"
VM_SIG="$(sign "$VM_URL" "CallSid=$CALL" "RecordingSid=RE123" "RecordingUrl=https://api.twilio.com/recordings/RE123")"
VM_BODY="CallSid=${CALL}&RecordingSid=RE123&RecordingUrl=https%3A%2F%2Fapi.twilio.com%2Frecordings%2FRE123"
VM_ACK="$(curl -s -X POST "${BASE}/telephony/voicemail" \
    -H 'Content-Type: application/x-www-form-urlencoded' \
    -H "X-Twilio-Signature: $VM_SIG" --data "$VM_BODY")"
check "voicemail ack" "<Response><Hangup/></Response>" "$VM_ACK"

sleep 0.2
kill "$GW_PID" 2>/dev/null || true
wait "$GW_PID" 2>/dev/null || true
grep -q '"event":"fallback_twiml_served"' "$LOG" && echo "PASS log: fallback_twiml_served" || { echo "FAIL log: fallback_twiml_served"; fail=1; }
grep -q '"reason":"invalid_public_url"' "$LOG" && echo "PASS log: hard failure reason" || { echo "FAIL log: hard failure reason"; fail=1; }
grep -q '"event":"voicemail_recording"' "$LOG" && echo "PASS log: voicemail_recording" || { echo "FAIL log: voicemail_recording"; fail=1; }
if grep -q 'api.twilio.com' "$LOG"; then echo "FAIL log leaks recording URL"; fail=1; fi

if [ "$fail" -ne 0 ]; then exit 1; fi
echo "T-015 drill passed."
