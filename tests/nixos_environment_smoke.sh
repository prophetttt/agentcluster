#!/usr/bin/env bash
# Run on an isolated NixOS environment node. No model, account or broker required.
set +x
set -euo pipefail
umask 077
cd "$(dirname "$0")/.."
bin="${AGENTCLUSTER_BIN:-./result/bin/agentcluster}"
export AGENTCLUSTER_STDIO_ADDR="${AGENTCLUSTER_STDIO_ADDR:-127.0.0.1:8080}"
[[ "$AGENTCLUSTER_STDIO_ADDR" =~ ^127\.0\.0\.1:[0-9]+$ ]] || exit 2
api="http://$AGENTCLUSTER_STDIO_ADDR/internal/v1"
: "${AGENTCLUSTER_NODE_TOKEN:?Missing node token}"
tmp="$(mktemp -d)"
export AGENTCLUSTER_STDIO_TOKEN_FILE="$tmp/stdio"
printf 'Authorization: Bearer %s\n' "$AGENTCLUSTER_NODE_TOKEN" > "$tmp/headers"
unset AGENTCLUSTER_NODE_TOKEN
suffix="$(od -An -N12 -tx1 /dev/urandom | tr -d ' \n')"
tenant="tenant_$suffix"
ws="ws_$suffix"
run=""
workspace_created=0
request() {
  local method="$1" path="$2"
  shift 2
  curl -q --fail-with-body --noproxy '*' -sS --max-time 900 -X "$method" \
    -H "@$tmp/headers" -H 'Content-Type: application/json' "$api/$path" "$@"
}
cleanup() {
  local rc=$?
  trap - EXIT
  if [[ -n "$run" ]]; then request DELETE "environments/$run" >/dev/null || true; fi
  local i
  if ((workspace_created)); then
    for ((i=0; i<20; i++)); do
      if request DELETE "tenants/$tenant/network" >/dev/null 2>&1 &&
         request DELETE "workspaces/$ws" >/dev/null 2>&1; then break; fi
      sleep 1
    done
    if (( i==20 )); then echo "Cleanup incomplete: $tenant $ws" >&2; rc=1; fi
  fi
  rm -f "$tmp/headers" "$tmp/stdio" "$tmp/lease" "$tmp/status" "$tmp/package"
  rmdir "$tmp"
  if (( rc==0 )); then echo "PASS: isolated home, published file, stdio and revoked lease"; fi
  exit "$rc"
}
trap cleanup EXIT
"$bin" pack tests/nix/environment > "$tmp/package"
request PUT "workspaces/$ws" -d "{\"tenantId\":\"$tenant\",\"epoch\":1}" >/dev/null
workspace_created=1
if [[ -n "${AGENTCLUSTER_SMOKE_CIDR:-}" ]]; then
  jq -nc --arg cidr "$AGENTCLUSTER_SMOKE_CIDR" '{cidr:$cidr}' |
    request PUT "tenants/$tenant/network" -d @- >/dev/null
fi

start() {
  run="run_${suffix}_$1"
  jq -nc --arg r "$run" --arg t "$tenant" --arg w "$ws" --arg rev "rev_$suffix" \
    --slurpfile package "$tmp/package" \
    '{runId:$r,tenantId:$t,userId:"test",workspaceId:$w,workspaceEpoch:1,
      revisionId:$rev,ttlSeconds:600,package:$package[0]}' |
    request POST environments -d @- > "$tmp/lease"
  jq -er .stdioToken "$tmp/lease" > "$AGENTCLUSTER_STDIO_TOKEN_FILE"
  instance="$(jq -er .instanceId "$tmp/lease")"
  echo "run=$run instance=$instance"
}
finish() {
  request POST "environments/$run/complete" >/dev/null
  request GET "environments/$run" > "$tmp/status"
  jq -e '.outcome=="succeeded"' "$tmp/status" >/dev/null
  if "$bin" stdio "$run" shell </dev/null 2>/dev/null; then
    echo "Revoked token still works" >&2; exit 1
  fi
  run=""
}
start a
first="$instance"
"$bin" stdio "$run" shell <<'GUEST'
set -eu
test "$(id -u)" = 1000
if command -v codex >/dev/null; then exit 1; fi
test -z "${AGENTCLUSTER_NODE_TOKEN:-}${CODEX_HOME:-}${OPENAI_API_KEY:-}${AGENTCLUSTER_LLM_API_KEY:-}${AGENTCLUSTER_RUN_TOKEN:-}"
test -d /workspace/shared
test ! -w /workspace/shared
test ! -e /etc/systemd/system/codex-agent@.service
test ! -e /opt/agentcluster.env
echo private > "$HOME/marker"
echo published > "$ARTIFACT_DIR/result.txt"
GUEST
printf '%s\n' '{"jsonrpc":"2.0","method":"tools/list","id":42}' |
  "$bin" stdio "$run" probe | jq -e '.id==42 and .result.tools==[]' >/dev/null
finish
artifact="$(jq -er '.artifacts[0].path' "$tmp/status")"
[[ "$artifact" =~ ^/workspace/shared/published/[a-zA-Z0-9_/-]+[.][a-zA-Z0-9]+$ ]]
start b
[[ "$instance" != "$first" ]]
printf "set -eu\ntest ! -e \"\$HOME/marker\"\ngrep -qx published '%s'\n" "$artifact" | "$bin" stdio "$run" shell
finish
