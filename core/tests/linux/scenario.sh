#!/bin/sh
# End-to-end scenario test for NetPulse Core on Linux (development platform).
# Runs the real engine inside a private network namespace and simulates:
#   healthy -> internet unreachable -> adapter gone -> recovered -> clean stop
# Requires root (for unshare) and iproute2. Usage: tests/linux/scenario.sh <netpulse-core binary>
set -eu
BIN=$(readlink -f "${1:-target/debug/netpulse-core}")
HERE=$(cd "$(dirname "$0")" && pwd)
DATA=$(mktemp -d)
cat > "$DATA/netpulse.conf" <<CONF
normal_interval_secs = 10
unstable_interval_secs = 3
confirm_interval_secs = 1
offline_min_interval_secs = 2
offline_max_interval_secs = 5
probe_timeout_ms = 300
flush_max_samples = 5
dns_probe_name = example.com
CONF

exec unshare -n -m sh -s "$BIN" "$DATA" "$HERE" <<'INNER'
set -eu
BIN=$1; DATA=$2; HERE=$3
ip link set lo up
sysctl -qw net.ipv4.ping_group_range="0 0"
echo "nameserver 127.0.0.1" > "$DATA/resolv.conf"
mount --bind "$DATA/resolv.conf" /etc/resolv.conf
python3 -I "$HERE/fake_dns.py" 53 & DNS=$!

up()   { ip route add default dev lo 2>/dev/null || true; ip addr add 1.1.1.1/32 dev lo 2>/dev/null || true; ip addr add 8.8.8.8/32 dev lo 2>/dev/null || true; }
down_internet() { ip addr del 1.1.1.1/32 dev lo; ip addr del 8.8.8.8/32 dev lo; }
down_adapter()  { ip route del default dev lo; }

up
"$BIN" run --data-dir "$DATA" 2>/dev/null & NP=$!
echo "[scenario] healthy for 12s";               sleep 12
echo "[scenario] internet unreachable for 15s";  down_internet; sleep 15
echo "[scenario] adapter gone for 10s";          down_adapter;  sleep 10
echo "[scenario] network restored for 12s";      up;            sleep 12
echo "[scenario] stop request"
"$BIN" stop --data-dir "$DATA"
wait $NP; echo "[scenario] engine exit code $?"
kill $DNS
echo "----- log -----";    cat "$DATA/netpulse-core.log"
echo "----- status -----"; "$BIN" status --data-dir "$DATA"
python3 -I - "$DATA/netpulse.db" <<'PY'
import sqlite3, sys
c = sqlite3.connect(sys.argv[1])
print("----- outages -----")
for r in c.execute("select start_ts, end_ts, end_ts-start_ts, cause, end_reason from outages"): print(r)
print("----- events -----")
for r in c.execute("select ts, kind, detail from events"): print(r)
print("----- sample verdicts -----")
print(c.execute("select verdict, coalesce(detail,''), count(*) from samples group by 1,2").fetchall())
o = c.execute("select count(*) from outages where end_reason='recovered'").fetchone()[0]
assert o == 1, f"expected exactly one recovered outage, got {o}"
assert c.execute("select count(*) from events where kind='engine_stop'").fetchone()[0] == 1, "no clean stop recorded"
print("SCENARIO PASSED")
PY
INNER
