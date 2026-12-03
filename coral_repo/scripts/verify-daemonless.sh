#!/usr/bin/env bash
# End-to-end check for daemonless mode (`coral run -d --local`).
# Uses a throwaway state root so the user's real containers are untouched.
set -euo pipefail

ROOT="$(mktemp -d)"
export CORAL_STATE_ROOT="$ROOT/containers"
export CORAL_NETWORKS_FILE="$ROOT/networks.json"
# Point at a dead daemon so every command exercises the daemonless path.
export CORAL_ADDR="${CORAL_ADDR:-http://127.0.0.1:1}"
IMAGE="${CORAL_TEST_IMAGE:-alpine:3.20}"
cleanup() {
    for id in t1 t2 t3 n1 n2; do
        coral rm -f "$id" >/dev/null 2>&1 || true
    done
    rm -rf "$ROOT"
}
trap cleanup EXIT

echo "[1/10] coral run -d --local returns immediately"
start=$(date +%s%N)
coral run -d --local --name t1 "$IMAGE" sh -c 'echo hello; sleep 120' >/dev/null
elapsed_ms=$(( ($(date +%s%N) - start) / 1000000 ))
echo "    returned in ${elapsed_ms}ms"
[ "$elapsed_ms" -lt 5000 ]

echo "[2/10] coral ps lists the container as running"
coral ps 2>/dev/null | grep -q "t1.*running"

echo "[3/10] coral logs captures stdout"
for _ in $(seq 1 40); do
    coral logs t1 2>/dev/null | grep -q hello && break
    sleep 0.1
done
coral logs t1 2>/dev/null | grep -q hello

echo "[4/10] coral exec reaches the live container"
coral exec t1 -- /bin/sh -c 'echo inside' 2>/dev/null | grep -q inside

echo "[5/10] restart policy restarts an exiting container"
coral run -d --local --name t2 --restart always "$IMAGE" sh -c 'exit 3' >/dev/null
sleep 2
restarts=$(python3 -c "import json;print(json.load(open('$CORAL_STATE_ROOT/t2/monitor.json'))['restarts'])")
echo "    restarts=$restarts"
[ "$restarts" -ge 1 ]

echo "[6/10] custom network allocates an IP through the per-network broker"
coral network create backend >/dev/null
coral run -d --local --name n1 --network backend "$IMAGE" sh -c 'sleep 120' >/dev/null
coral run -d --local --name n2 --network backend "$IMAGE" sh -c 'sleep 120' >/dev/null
sleep 3
ip1=$(python3 -c "import json;print(json.load(open('$CORAL_STATE_ROOT/n1/monitor.json'))['ip'])")
ip2=$(python3 -c "import json;print(json.load(open('$CORAL_STATE_ROOT/n2/monitor.json'))['ip'])")
echo "    n1=$ip1 n2=$ip2"
[ -n "$ip1" ] && [ -n "$ip2" ] && [ "$ip1" != "$ip2" ]

echo "[7/10] siblings resolve and reach each other over the vswitch"
coral exec n1 -- cat /etc/hosts 2>/dev/null | grep -q "$ip2"
coral exec n1 -- ping -c1 -W2 n2 >/dev/null

echo "[8/10] leaving the network rewrites the remaining member's hosts"
coral stop n2 >/dev/null
sleep 1
! coral exec n1 -- cat /etc/hosts 2>/dev/null | grep -q "$ip2"

echo "[9/10] stop and rm clean up"
coral stop n1 >/dev/null
sleep 1
broker_pid=$(cat "$ROOT/networks/backend/broker.pid" 2>/dev/null || true)
[ -z "$broker_pid" ] || ! kill -0 "$broker_pid" 2>/dev/null
coral stop t1 >/dev/null
coral ps 2>/dev/null | grep -q "t1.*stopped"
coral rm -f t1 >/dev/null
[ ! -d "$CORAL_STATE_ROOT/t1" ]

echo "[10/10] system prune reaps stopped containers and keeps active ones"
coral system prune >/dev/null 2>&1
[ ! -d "$CORAL_STATE_ROOT/n1" ]
[ ! -d "$CORAL_STATE_ROOT/n2" ]
[ -d "$CORAL_STATE_ROOT/t2" ]

echo "All daemonless verifications PASSED"
