#!/usr/bin/env bash
# End-to-end check for daemonless mode (`coral run -d --local`).
# Uses a throwaway state root so the user's real containers are untouched.
set -euo pipefail

ROOT="$(mktemp -d)"
export CORAL_STATE_ROOT="$ROOT/containers"
# Point at a dead daemon so every command exercises the daemonless path.
export CORAL_ADDR="${CORAL_ADDR:-http://127.0.0.1:1}"
IMAGE="${CORAL_TEST_IMAGE:-alpine:3.20}"
cleanup() {
    for id in t1 t2 t3; do
        coral rm -f "$id" >/dev/null 2>&1 || true
    done
    rm -rf "$ROOT"
}
trap cleanup EXIT

echo "[1/6] coral run -d --local returns immediately"
start=$(date +%s%N)
coral run -d --local --name t1 "$IMAGE" sh -c 'echo hello; sleep 120' >/dev/null
elapsed_ms=$(( ($(date +%s%N) - start) / 1000000 ))
echo "    returned in ${elapsed_ms}ms"
[ "$elapsed_ms" -lt 5000 ]

echo "[2/6] coral ps lists the container as running"
coral ps 2>/dev/null | grep -q "t1.*running"

echo "[3/6] coral logs captures stdout"
for _ in $(seq 1 40); do
    coral logs t1 2>/dev/null | grep -q hello && break
    sleep 0.1
done
coral logs t1 2>/dev/null | grep -q hello

echo "[4/6] coral exec reaches the live container"
coral exec t1 -- /bin/sh -c 'echo inside' 2>/dev/null | grep -q inside

echo "[5/6] restart policy restarts an exiting container"
coral run -d --local --name t2 --restart always "$IMAGE" sh -c 'exit 3' >/dev/null
sleep 2
restarts=$(python3 -c "import json;print(json.load(open('$CORAL_STATE_ROOT/t2/monitor.json'))['restarts'])")
echo "    restarts=$restarts"
[ "$restarts" -ge 1 ]

echo "[6/6] stop and rm clean up"
coral stop t1 >/dev/null
coral ps 2>/dev/null | grep -q "t1.*stopped"
coral rm -f t1 >/dev/null
[ ! -d "$CORAL_STATE_ROOT/t1" ]

echo "All daemonless verifications PASSED"
