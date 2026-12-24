#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
token="${AGENTCLUSTER_NODE_TOKEN:-${AGENTCLUSTER_ADMIN_TOKEN:?Set AGENTCLUSTER_NODE_TOKEN}}"
: "${CODEX_MODEL:?Set a model supported by the remote LLM Gateway}"
base="${AGENTCLUSTER_NODE_URL:-${AGENTCLUSTER_CONTROL_URL:-http://127.0.0.1:8080}}"
suffix="$(date +%s)-$$"
tenant="codex-smoke-$suffix"
ws="ws-codex-$suffix"
rev="rev-codex-$suffix"

request() {
  curl --fail-with-body -sS \
    -H "Authorization: Bearer $token" \
    -H 'Content-Type: application/json' "$@"
}

cleanup() {
  if [[ -n "${run:-}" ]]; then
    request -X DELETE "$base/internal/v1/executions/$run" >/dev/null 2>&1 || true
  fi
  request -X POST -d "$(jq -n --arg t "$tenant" '{tenantId:$t}')" \
    "$base/internal/v1/instances/retire" >/dev/null 2>&1 || true
  request -X DELETE "$base/internal/v1/workspaces/$ws" >/dev/null 2>&1 || true
}
trap cleanup EXIT

request -X PUT -d "$(jq -n --arg t "$tenant" '{tenantId:$t,epoch:1}')" \
  "$base/internal/v1/workspaces/$ws" >/dev/null

package="$(cargo run --quiet --locked -- pack agents/codex)"
preview="$(request -X POST -d "$package" "$base/internal/v1/revisions/preview")"
settings="$(jq '.settings | .instancePolicy.idleTimeoutSeconds=60' <<<"$preview")"
request -X PUT -d "$(jq -n --argjson p "$package" '{package:$p}')" \
  "$base/internal/v1/revisions/$rev" >/dev/null

lease="$(jq -n \
  --arg t "$tenant" --arg w "$ws" --arg r "$rev" --argjson s "$settings" \
  '{tenantId:$t,workspaceId:$w,workspaceEpoch:1,revisionId:$r,settings:$s,poolKey:"codex",ttlSeconds:180}' |
  request -d @- "$base/internal/v1/executions")"
run="$(jq -er '.runId' <<<"$lease")"
name="$(jq -er '.containerName' <<<"$lease")"
[[ "$name" =~ ^ac-[0-9a-f]{8}$ ]]
unit="codex-agent@$run.service"

guest() { sudo systemd-run --machine="$name" --quiet --wait --collect --pipe -- /run/current-system/sw/bin/test "$@"; }
guest -d /workspace
guest -s "/run/agentcluster/runs/$run.token"
sudo systemctl --machine="$name" show "$unit" -p LoadState --value | grep -qx loaded

echo "Testing $unit on $name"
jq -n --arg model "$CODEX_MODEL" '{model:$model,goal:"Reply exactly agentcluster-ok. Do not use tools."}' |
  request -d @- "$base/internal/v1/executions/$run/turn"

for ((i=0; i<200; i++)); do
  result="$(request "$base/internal/v1/executions/$run")"
  if [[ "$(jq -r '.turnStatus' <<<"$result")" != "running" && "$(jq -r '.turnStatus' <<<"$result")" != "null" ]]; then
    jq '{state,outcome,turnStatus,error}' <<<"$result"
    jq -e '.turnStatus=="succeeded" and .state=="ended" and (.output | contains("agentcluster-ok"))' <<<"$result" >/dev/null
    guest ! -e "/run/ac-$run/rpc.sock"
    for ((j=0; j<30; j++)); do
      if guest ! -e "/run/agentcluster/runs/$run.token"; then
        echo "Codex returned agentcluster-ok, exited and released its Run JWT."
        exit 0
      fi
      sleep 1
    done
    echo "Run JWT file still present" >&2
    exit 1
  fi
  sleep 1
done
echo "Codex did not finish. Inspect $unit inside $name." >&2
exit 1
