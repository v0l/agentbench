#!/usr/bin/env bash
set -uo pipefail

URL=${AGENTBENCH_URL:-http://127.0.0.1:7420}
LIMIT=${AGENTBENCH_CHECK_LIMIT:-10}
SLOW=${AGENTBENCH_CHECK_SLOW:-2}

if [ -z "${AGENTBENCH_TOKEN:-}" ]; then
  echo "set AGENTBENCH_TOKEN (and AGENTBENCH_URL if the server is not on $URL)" >&2
  exit 2
fi
if ! command -v jq >/dev/null 2>&1; then
  echo "gate-check needs jq" >&2
  exit 2
fi

started=$(date +%s)
body=$(curl -s -m "$LIMIT" -H "Authorization: Bearer $AGENTBENCH_TOKEN" "$URL/api/autopilot") || { echo "FAIL GET /api/autopilot did not answer within ${LIMIT} s"; exit 1; }
took=$(( $(date +%s) - started ))
if [ "$took" -ge "$SLOW" ]; then
  echo "slow, took ${took} s (the server answered, so this is not a dead server)"
fi
if ! echo "$body" | jq -e '.pressure' >/dev/null 2>&1; then
  echo "FAIL /api/autopilot has no pressure block: $(echo "$body" | head -c 200)"
  exit 1
fi

configured=$(echo "$body" | jq '.pressure.configured_cap')
effective=$(echo "$body" | jq '.pressure.effective_cap')
state=$(echo "$body" | jq -r '.pressure.state')
enabled=$(echo "$body" | jq -r '.pressure.enabled')

echo "state $state, effective cap $effective of $configured"
echo "$body" | jq -r '.pressure.measures[]? | "\(.measure): 10 s \(.ten // "no reading"), 60 s \(.sixty // "no reading"), line \(.line)\(if .note != "" then " (" + .note + ")" else "" end)"'

lines=$(echo "$body" | jq -r '"disk \(.pressure_disk_pct // "?"), cpu \(.pressure_cpu_pct // "?"), ram \(.pressure_ram_pct // "?"), hold \(.pressure_hold_secs // "?") s"')
echo "configured lines: $lines (from the API)"

blind=$(echo "$body" | jq -r --arg os "$(uname -s)" '[.pressure.measures[]? | select(.ten == null or .sixty == null) | select($os == "Linux" or .measure == "ram") | .measure] | join(", ")')
if [ "$enabled" = "true" ] && [ -n "$blind" ]; then
  echo "FAIL: no reading for $blind, so that line protects nothing (on Linux disk, cpu and ram must all be measured; give the server a minute after a start)"
  exit 1
fi

holding=$(echo "$body" | jq -r '[.pressure.measures[]? | select(.ten != null and .sixty != null and .ten >= .line and .sixty >= .line) | .measure] | join(", ")')

if [ "$enabled" != "true" ]; then
  echo "OK: the pressure watch is off, nothing can block starts"
  exit 0
fi

if [ -n "$holding" ]; then
  echo "OK: $holding at or above its line on both averages, so the graded cap ($effective of $configured) is expected"
  exit 0
fi

if [ "$effective" = "$configured" ] && [ "$state" = "ok" ]; then
  echo "OK: every measure is under its line and the cap is the full $configured"
  exit 0
fi

echo "FAIL: every measure is under its line but the cap is $effective of $configured (state $state)."
echo "If pressure only just eased this is the five minute cooldown: run it again in six minutes before rolling back."
echo "$body" | jq -r '.pressure.reason'
exit 1
