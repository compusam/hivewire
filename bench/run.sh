#!/usr/bin/env bash
# HiveWire benchmark runner.
#   bench/run.sh [path/to/hivewire] [path/to/bench] [agents]
# Starts a throwaway hub (temp DB, port 7799), registers N agents, runs the
# bench client and samples the hub's memory. Touches nothing outside a temp dir.
set -euo pipefail
HW=${1:-target/release/hivewire}
BENCH=${2:-target/release/examples/bench}
N=${3:-50}
PORT=${PORT:-7799}
W=$(mktemp -d)
trap 'kill $HUB $SAMPLER 2>/dev/null || true; rm -rf "$W"' EXIT

rss_kb() { ps -o rss= -p "$1" | tr -d ' '; }

# agents: ceo, dev, qa + extras
roles=(ceo dev qa)
: >"$W/tokens.txt"
for i in $(seq 1 "$N"); do
  if [ "$i" -le 3 ]; then name=${roles[$((i-1))]}; role=$name; else name="agent$i"; role=peer; fi
  tok=$("$HW" admin --db "$W/hub.db" add-agent --project bench --name "$name" --role "$role" 2>/dev/null)
  echo "$name $tok" >>"$W/tokens.txt"
done

# cold start: launch → /health answers
t0=$(python3 -c 'import time;print(time.time())')
"$HW" server --bind "127.0.0.1:$PORT" --db "$W/hub.db" 2>"$W/hub.log" &
HUB=$!
until curl -sf "http://127.0.0.1:$PORT/health" >/dev/null; do :; done
t1=$(python3 -c 'import time;print(time.time())')
idle=$(rss_kb $HUB)

# peak RSS sampler
( peak=0; while kill -0 $HUB 2>/dev/null; do r=$(rss_kb $HUB || echo 0); [ "${r:-0}" -gt "$peak" ] && peak=$r && echo $peak >"$W/peak"; sleep 0.05; done ) &
SAMPLER=$!

"$BENCH" --url "ws://127.0.0.1:$PORT/ws" --tokens "$W/tokens.txt" --json "$W/result.json" ${BENCH_ARGS:-}
after=$(rss_kb $HUB)
sleep 0.2
peak=$(cat "$W/peak" 2>/dev/null || echo "$after")

size=$(wc -c <"$HW" | tr -d ' ')
kill $SAMPLER 2>/dev/null; wait $SAMPLER 2>/dev/null || true
python3 -I - "$W/result.json" "${OUT:-}" "$size" "$t0" "$t1" "$idle" "$after" "$peak" "$N" "$(du -sk "$W" | cut -f1)" <<'EOF2'
import json,sys,platform,os
res,out,size,t0,t1,idle,after,peak,n,disk=sys.argv[1:]
mb=lambda kb:f"{int(kb)/1024:.1f} MB"
rows=[("binary size",f"{int(size)/1048576:.2f} MB"),("cold start → /health",f"{(float(t1)-float(t0))*1000:.1f} ms"),
      ("hub RAM idle",mb(idle)),(f"hub RAM, {n} agents connected",mb(after)),("hub RAM peak under load",mb(peak)),
      ("database + WAL after run",mb(disk))]
print()
for k,v in rows: print(f"  {k:<38} {v}")
if out:
    r=json.load(open(res))
    r.update(binary_bytes=int(size),cold_start_ms=(float(t1)-float(t0))*1000,rss_idle_kb=int(idle),
             rss_connected_kb=int(after),rss_peak_kb=int(peak),machine=platform.platform(),cpus=os.cpu_count())
    json.dump(r,open(out,"w"),indent=2)
EOF2
