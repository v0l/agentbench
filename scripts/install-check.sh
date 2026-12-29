#!/usr/bin/env bash
set -uo pipefail

usage() {
  echo "usage: scripts/install-check.sh <agentbench-server binary or the folder that holds it>" >&2
  exit 2
}

[ $# -eq 1 ] || usage
bin=$1
[ -d "$bin" ] && bin=$bin/agentbench-server
[ -x "$bin" ] || { echo "FAIL: $bin is not an executable" >&2; exit 2; }
command -v pgrep >/dev/null || { echo "FAIL: pgrep is needed" >&2; exit 2; }
command -v sqlite3 >/dev/null || { echo "FAIL: sqlite3 is needed" >&2; exit 2; }

LIVE_PORT=${AGENTBENCH_LIVE_PORT:-7420}
LIMIT=${AGENTBENCH_CHECK_LIMIT:-3}
LIVE_HOME=${AGENTBENCH_HOME:-${XDG_DATA_HOME:-$HOME/.local/share}/agentbench}
ENDPOINTS="/health /api/overview /api/autopilot /api/sessions /api/projects /api/issues /api/nodes /api/usage /api/agents /api/caps /api/approvals /api/supervisor/log /api/changes"

work=$(mktemp -d /tmp/agentbench-install-check.XXXXXX)
pids=()
cleanup() {
  local status=$? left
  for p in "${pids[@]:-}"; do
    [ -n "$p" ] && kill "$p" 2>/dev/null
  done
  wait 2>/dev/null
  left=$(pgrep -f -- "--home $work/")
  if [ -n "$left" ]; then
    echo "FAIL: test servers still running after cleanup:" $left
    kill $left 2>/dev/null
    status=1
  fi
  rm -rf "$work"
  exit "$status"
}
trap cleanup EXIT

free_port() {
  local port
  for _ in $(seq 1 50); do
    port=$(( (RANDOM % 20000) + 20000 ))
    [ "$port" -eq "$LIVE_PORT" ] && continue
    if ! (exec 3<>"/dev/tcp/127.0.0.1/$port") 2>/dev/null; then
      echo "$port"
      return 0
    fi
  done
  return 1
}

clean_env() {
  exec env -i PATH="$PATH" HOME="$1" XDG_DATA_HOME="$1/data" XDG_CONFIG_HOME="$1/config" AGENTBENCH_MEMORY="$1/memory" AGENTBENCH_NO_RESUME=1 RUST_LOG=info "${@:2}"
}

start_server() {
  local home=$1 port=$2 log=$3
  clean_env "$work" "$bin" --home "$home" --listen "127.0.0.1:$port" >"$log" 2>&1 &
  pids+=("$!")
  for _ in $(seq 1 120); do
    grep -q "listening on" "$log" 2>/dev/null && return 0
    kill -0 "${pids[-1]}" 2>/dev/null || { echo "FAIL: the server exited at start:"; cat "$log"; return 1; }
    sleep 0.5
  done
  echo "FAIL: the server never said listening on:"
  cat "$log"
  return 1
}

token_of() {
  sqlite3 -cmd '.timeout 5000' "$1/agentbench.db" "select value from settings where key='token'"
}

request() {
  local port=$1 token=$2 method=$3 path=$4 body=${5:-}
  local args=(-s -o /dev/null -m "$LIMIT" -w '%{http_code} %{time_total}' -X "$method" -H "Authorization: Bearer $token")
  [ -n "$body" ] && args+=(-H 'Content-Type: application/json' -d "$body")
  curl "${args[@]}" "http://127.0.0.1:$port$path"
}

check_endpoints() {
  local label=$1 port=$2 token=$3 bad=0 out code took
  for path in $ENDPOINTS; do
    out=$(request "$port" "$token" GET "$path")
    code=${out%% *}
    took=${out##* }
    if [ "$code" != "200" ]; then
      echo "FAIL [$label] GET $path answered $code after ${took}s"
      bad=1
    else
      echo "ok   [$label] GET $path ${took}s"
    fi
  done
  return $bad
}

seed() {
  local port=$1 token=$2 repo=$work/seed-repo id
  git init -q -b main "$repo" && git -C "$repo" -c user.name=t -c user.email=t@t -c commit.gpgsign=false commit -q --allow-empty -m init
  id=$(curl -s -m "$LIMIT" -X POST -H "Authorization: Bearer $token" -H 'Content-Type: application/json' -d "{\"path\":\"$repo\"}" "http://127.0.0.1:$port/api/projects" | sed -n 's/.*"id":\([0-9]*\).*/\1/p' | head -n 1)
  [ -n "$id" ] || { echo "FAIL: could not seed a project"; return 1; }
  curl -s -m "$LIMIT" -o /dev/null -X PUT -H "Authorization: Bearer $token" -H 'Content-Type: application/json' -d '{"summary":"ship","goals":[{"id":"g1","text":"ship"}],"non_goals":[]}' "http://127.0.0.1:$port/api/projects/$id/vision"
  for title in "profile with nvidia-smi" "build the apk on the android emulator" "a plain todo"; do
    curl -s -m "$LIMIT" -o /dev/null -X POST -H "Authorization: Bearer $token" -H 'Content-Type: application/json' -d "{\"project_id\":$id,\"title\":\"$title\",\"state\":\"todo\",\"goal\":\"g1\"}" "http://127.0.0.1:$port/api/issues"
  done
}

api_version_of() {
  curl -s -m "$LIMIT" -H "Authorization: Bearer $2" "http://127.0.0.1:$1/api/overview" | sed -n 's/.*"api_version":\([0-9]*\).*/\1/p' | head -n 1
}

failed=0

echo "== 1. fresh store on a spare port =="
fresh=$work/fresh
mkdir -p "$fresh"
port=$(free_port) || { echo "FAIL: no free port"; exit 1; }
if start_server "$fresh" "$port" "$work/fresh.log"; then
  tok=$(token_of "$fresh")
  seed "$port" "$tok" || failed=1
  check_endpoints fresh "$port" "$tok" || failed=1
else
  failed=1
fi

echo "== 2. a copy of the live store =="
live_db=$LIVE_HOME/agentbench.db
if [ ! -f "$live_db" ]; then
  echo "skip: no live store at $live_db"
else
  copy=$work/copy
  mkdir -p "$copy"
  if sqlite3 "file:$live_db?mode=ro" ".backup '$copy/agentbench.db'" &&
    sqlite3 "$copy/agentbench.db" "insert or replace into settings(key,value) values('token',lower(hex(randomblob(24))))"; then
    for f in agentbench.toml; do [ -f "$LIVE_HOME/$f" ] && cp "$LIVE_HOME/$f" "$copy/$f"; done
    port=$(free_port) || { echo "FAIL: no free port"; exit 1; }
    if start_server "$copy" "$port" "$work/copy.log"; then
      tok=$(token_of "$copy")
      if grep -q "no turn is resumed" "$work/copy.log"; then
        echo "ok   [copy] agents disabled"
      else
        echo "FAIL [copy] the copy did not say agents disabled"
        failed=1
      fi
      check_endpoints copy "$port" "$tok" || failed=1
      new_api=$(api_version_of "$port" "$tok")
      if [ -n "${AGENTBENCH_URL:-}" ] && [ -n "${AGENTBENCH_TOKEN:-}" ]; then
        old_api=$(curl -s -m "$LIMIT" -H "Authorization: Bearer $AGENTBENCH_TOKEN" "$AGENTBENCH_URL/api/overview" | sed -n 's/.*"api_version":\([0-9]*\).*/\1/p' | head -n 1)
        echo "api version: running server ${old_api:-unknown}, new binary ${new_api:-unknown}"
        if [ -n "$old_api" ] && [ -n "$new_api" ] && [ "$new_api" -lt "$old_api" ]; then
          echo "FAIL: the new binary speaks an older api than the running server"
          failed=1
        fi
      else
        echo "api version of the new binary: ${new_api:-unknown} (set AGENTBENCH_URL and AGENTBENCH_TOKEN to compare with the running server)"
      fi
    else
      failed=1
    fi
  else
    echo "FAIL: could not copy the live store"
    failed=1
  fi
fi

if [ "$failed" -eq 0 ]; then
  echo "OK: $bin answered every endpoint within ${LIMIT}s. Nothing was restarted."
  exit 0
fi
echo "FAILED: do not install $bin"
exit 1
