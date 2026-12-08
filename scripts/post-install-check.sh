#!/usr/bin/env bash
set -uo pipefail

URL=${AGENTBENCH_URL:-http://127.0.0.1:7420}
LIMIT=${AGENTBENCH_CHECK_LIMIT:-3}
TAG=${1:-<tag>}
BIN=${AGENTBENCH_SERVER_BINARY:-$HOME/.cargo/bin/agentbench-server}
ENDPOINTS="/health /api/overview /api/autopilot /api/sessions /api/projects /api/issues /api/nodes /api/usage /api/agents /api/caps /api/approvals /api/supervisor/log /api/changes"

if [ -z "${AGENTBENCH_TOKEN:-}" ]; then
  echo "set AGENTBENCH_TOKEN (and AGENTBENCH_URL if the server is not on $URL)" >&2
  exit 2
fi

failed=0
first_failed=
for path in $ENDPOINTS; do
  out=$(curl -s -o /dev/null -m "$LIMIT" -w '%{http_code} %{time_total}' -H "Authorization: Bearer $AGENTBENCH_TOKEN" "$URL$path")
  code=${out%% *}
  took=${out##* }
  if [ "$code" != "200" ]; then
    echo "FAIL GET $path answered $code after ${took}s"
    failed=1
    [ -n "$first_failed" ] || first_failed="GET $path answered $code"
  else
    echo "ok   GET $path ${took}s"
  fi
done

if [ "$failed" -eq 0 ]; then
  "$(dirname "$0")/gate-check.sh" || { failed=1; first_failed="gate-check.sh"; }
fi

if [ "$failed" -eq 0 ]; then
  echo "OK: every endpoint of $URL answered within ${LIMIT}s and the gate admits at its cap"
  exit 0
fi

cat <<EOF
FAILED first at: $first_failed
Roll back at once.
  cp $BIN.bak-pre-$TAG $BIN
  then restart with agentbench-server restart (an agent calls the restart_server tool)
  then run scripts/post-install-check.sh again
EOF
exit 1
