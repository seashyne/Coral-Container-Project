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
    for id in t1 t2 t3 n1 n2 demo-db demo-web demo-web-2 pf pf2 pf0; do
        coral rm -f "$id" >/dev/null 2>&1 || true
    done
    rm -rf "$ROOT"
}
trap cleanup EXIT

# Asserts that a command succeeds and its stdout matches a regex.
# Captures instead of `cmd | grep -q`: grep closes the pipe after the first match, and the
# producer then dies of SIGPIPE, which `pipefail` turns into a spurious failure.
expect() {
    local pattern="$1"
    shift
    local out
    out=$("$@" 2>/dev/null) || {
        echo "    command failed: $*" >&2
        return 1
    }
    grep -q -- "$pattern" <<<"$out"
}

echo "[1/12] coral run -d --local returns immediately"
start=$(date +%s%N)
coral run -d --local --name t1 "$IMAGE" sh -c 'echo hello; sleep 120' >/dev/null
elapsed_ms=$(( ($(date +%s%N) - start) / 1000000 ))
echo "    returned in ${elapsed_ms}ms"
[ "$elapsed_ms" -lt 5000 ]

echo "[2/12] coral ps lists the container as running"
expect "t1.*running" coral ps

echo "[3/12] coral logs captures stdout"
for _ in $(seq 1 40); do
    if expect hello coral logs t1; then break; fi
    sleep 0.1
done
expect hello coral logs t1

echo "[4/12] coral exec reaches the live container"
expect inside coral exec t1 -- /bin/sh -c 'echo inside'

echo "[5/12] restart policy restarts an exiting container"
coral run -d --local --name t2 --restart always "$IMAGE" sh -c 'exit 3' >/dev/null
sleep 2
restarts=$(python3 -c "import json;print(json.load(open('$CORAL_STATE_ROOT/t2/monitor.json'))['restarts'])")
echo "    restarts=$restarts"
[ "$restarts" -ge 1 ]

echo "[6/12] custom network allocates an IP through the per-network broker"
coral network create backend >/dev/null
coral run -d --local --name n1 --network backend "$IMAGE" sh -c 'sleep 120' >/dev/null
coral run -d --local --name n2 --network backend "$IMAGE" sh -c 'sleep 120' >/dev/null
sleep 3
ip1=$(python3 -c "import json;print(json.load(open('$CORAL_STATE_ROOT/n1/monitor.json'))['ip'])")
ip2=$(python3 -c "import json;print(json.load(open('$CORAL_STATE_ROOT/n2/monitor.json'))['ip'])")
echo "    n1=$ip1 n2=$ip2"
[ -n "$ip1" ] && [ -n "$ip2" ] && [ "$ip1" != "$ip2" ]

echo "[7/12] siblings resolve and reach each other over the vswitch"
expect "$ip2" coral exec n1 -- cat /etc/hosts
coral exec n1 -- ping -c1 -W2 n2 >/dev/null

echo "[8/12] leaving the network rewrites the remaining member's hosts"
coral stop n2 >/dev/null
sleep 1
! expect "$ip2" coral exec n1 -- cat /etc/hosts

echo "[9/12] stop and rm clean up"
coral stop n1 >/dev/null
sleep 1
broker_pid=$(cat "$ROOT/networks/backend/broker.pid" 2>/dev/null || true)
[ -z "$broker_pid" ] || ! kill -0 "$broker_pid" 2>/dev/null
coral stop t1 >/dev/null
expect "t1.*stopped" coral ps
coral rm -f t1 >/dev/null
[ ! -d "$CORAL_STATE_ROOT/t1" ]

echo "[10/12] system prune reaps stopped containers and keeps active ones"
coral system prune >/dev/null 2>&1
[ ! -d "$CORAL_STATE_ROOT/n1" ]
[ ! -d "$CORAL_STATE_ROOT/n2" ]
[ -d "$CORAL_STATE_ROOT/t2" ]

echo "[11/12] compose up/down runs a project under per-container monitors"
export CORAL_VOLUMES_DIR="$ROOT/volumes"
coral network create demolab >/dev/null
PROJ="$ROOT/project"
mkdir -p "$PROJ"
cat > "$PROJ/coral-compose.yml" <<'YAML'
name: demo
services:
  db:
    image: alpine:3.20
    command: ["sh", "-c", "sleep 120"]
    healthcheck:
      test: ["CMD", "true"]
      interval: 1s
    networks: [demolab]
    volumes:
      - demo-data:/data
  web:
    image: alpine:3.20
    command: ["sh", "-c", "sleep 120"]
    depends_on:
      db:
        condition: service_healthy
    networks: [demolab]
volumes:
  demo-data:
YAML
coral compose -f "$PROJ/coral-compose.yml" up --local >/dev/null
expect "demo-db.*running" coral ps
expect "demo-web.*running" coral ps
# Service names resolve over the vswitch, not the parser's 127.0.0.1 shortcuts.
coral exec demo-web -- ping -c1 -W2 db >/dev/null
# A second `up` is a no-op.
expect "up-to-date" coral compose -f "$PROJ/coral-compose.yml" up --local
# A changed definition recreates only that service.
sed -i 's|    networks: \[demolab\]$|    networks: [demolab]\n    environment:\n      EXTRA: "1"|' "$PROJ/coral-compose.yml"
expect "web.*recreated" coral compose -f "$PROJ/coral-compose.yml" up --local
# `down -v` removes containers, the named volume and the project record.
coral compose -f "$PROJ/coral-compose.yml" down --local -v >/dev/null
[ ! -d "$CORAL_STATE_ROOT/demo-db" ]
[ ! -d "$CORAL_STATE_ROOT/demo-web" ]
[ ! -d "$CORAL_VOLUMES_DIR/demo-data" ]
[ ! -f "$CORAL_STATE_ROOT/compose/demo.json" ]

echo "[12/12] published ports behave like Docker"
# A UDP range expands to one forwarder per port (game servers publish 7777-7779).
coral run -d --local --name pf --network bridge -p 7777-7779:7777-7779/udp \
    "$IMAGE" sh -c 'sleep 120' >/dev/null
expect "7777/udp -> 0.0.0.0:7777" coral port pf
expect "7779/udp -> 0.0.0.0:7779" coral port pf
expect "0.0.0.0:7777->7777/udp" coral ps
# Every port in the range is actually bound on the host.
for port in 7777 7778 7779; do
    python3 -c "import socket,sys; socket.socket(socket.AF_INET,socket.SOCK_DGRAM).bind(('0.0.0.0',int(sys.argv[1])))" "$port" 2>/dev/null && {
        echo "    port $port should be held by the forwarder" >&2
        exit 1
    }
done
# Publishing the same host port twice is rejected before anything binds.
if coral run -d --local --name pf2 --network bridge -p 8090:80 -p 8090:81 \
    "$IMAGE" sh -c 'sleep 10' >/dev/null 2>&1; then
    echo "    duplicate host port should have been rejected" >&2
    exit 1
fi
# The forwarders die with their container: the ports must be free right after `rm -f`.
coral rm -f pf >/dev/null
sleep 1
for port in 7777 7778 7779; do
    python3 -c "import socket,sys; socket.socket(socket.AF_INET,socket.SOCK_DGRAM).bind(('0.0.0.0',int(sys.argv[1])))" "$port" 2>/dev/null || {
        echo "    port $port leaked after rm -f" >&2
        exit 1
    }
done

# `-p 0:6379` asks the kernel for a free host port; it must be reported, persisted and bound
# on both stacks (the IPv6 companion listener shares the same port).
coral run -d --local --name pf0 --network bridge -p 0:6379 "$IMAGE" sh -c 'sleep 120' >/dev/null
eph=$(coral port pf0 | sed -n 's/.*-> 0\.0\.0\.0:\([0-9][0-9]*\)$/\1/p' | head -1)
case "$eph" in
    '' | *[!0-9]*)
        echo "    ephemeral host port was not resolved: '$eph'" >&2
        exit 1
        ;;
esac
[ "$eph" -gt 1024 ] || {
    echo "    expected an ephemeral port, got $eph" >&2
    exit 1
}
expect "0.0.0.0:$eph->6379/tcp" coral ps
expect "\[::\]:$eph" coral port pf0
# The resolved port is written back into the record, so restarts reuse it.
python3 - "$CORAL_STATE_ROOT/pf0/monitor.json" "$eph" <<'PY'
import json, sys
ports = json.load(open(sys.argv[1]))["ports"]
assert any(str(sys.argv[2]) in p for p in ports), ports
PY
python3 -c "import socket,sys; socket.socket(socket.AF_INET,socket.SOCK_STREAM).bind(('0.0.0.0',int(sys.argv[1])))" "$eph" 2>/dev/null && {
    echo "    ephemeral port $eph is not held by the forwarder" >&2
    exit 1
}
coral rm -f pf0 >/dev/null
sleep 1
python3 -c "import socket,sys; socket.socket(socket.AF_INET,socket.SOCK_STREAM).bind(('0.0.0.0',int(sys.argv[1])))" "$eph" 2>/dev/null || {
    echo "    ephemeral port $eph leaked after rm -f" >&2
    exit 1
}

echo "All daemonless verifications PASSED"
