#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
: "${AGENTCLUSTER_ADMIN_TOKEN:?Set control token}"
: "${CODEX_SOURCE_ID:?Set an existing openai-responses Source ID}"
: "${CODEX_MODEL:?Set a model supported by that Source}"
base="${AGENTCLUSTER_CONTROL_URL:-http://127.0.0.1:8080}/api/v1"
user=codex-smoke
request() {
  curl --fail-with-body -sS -H "Authorization: Bearer $AGENTCLUSTER_ADMIN_TOKEN" \
    -H "X-Agentcluster-User: $user" -H 'Content-Type: application/json' "$@"
}
package="$(cargo run --quiet --locked -- pack agents/codex)"
settings="$(request -d "$package" "$base/agent-blueprints/preview" |
  jq --arg source "$CODEX_SOURCE_ID" '.settings | .llm.sourceRef=$source | .instancePolicy.idleTimeoutSeconds=60')"
blueprint="$(jq -n --argjson package "$package" --argjson settings "$settings" '{package:$package,settings:$settings}' |
  request -d @- "$base/agent-blueprints" | jq -er .id)"
lease="$(jq -n --argjson id "$blueprint" --arg user "$user" --arg task "smoke-$(date +%s)-$$" \
  '{blueprintId:$id,userId:$user,taskId:$task,ttlSeconds:180}' | request -d @- "$base/runs")"
credential="$(jq -er .id <<<"$lease")"
trap 'request -X DELETE "$base/agent-credentials/$credential" >/dev/null || true' EXIT
run="$(jq -er .runId <<<"$lease")"
name="$(jq -er .containerName <<<"$lease")"
[[ "$run" =~ ^[0-9a-f]{32}$ && "$name" =~ ^ac-[0-9a-f]{8}$ ]]
unit="codex-agent@$run.service"
guest() { sudo systemd-run --machine="$name" --quiet --wait --collect --pipe -- /run/current-system/sw/bin/test "$@"; }
guest -d /workspace
guest -s "/run/agentcluster/runs/$run.token"
sudo systemctl --machine="$name" show "$unit" -p LoadState --value | grep -qx loaded
echo "Testing $unit on $name"
jq -n --arg model "$CODEX_MODEL" '{model:$model,goal:"Reply exactly agentcluster-ok. Do not use tools."}' |
  request -d @- "$base/runs/$run/turn"
for ((i=0; i<200; i++)); do
  result="$(request "$base/runs/$run/turn")"
  if [[ "$(jq -r .status <<<"$result")" != running ]]; then
    jq '{status,runState,error}' <<<"$result"
    jq -e '.status=="succeeded" and .runState=="ended" and (.output | contains("agentcluster-ok"))' <<<"$result" >/dev/null
    guest ! -e "/run/ac-$run/rpc.sock"
    for ((j=0; j<30; j++)); do
      if guest ! -e "/run/agentcluster/runs/$run.token"; then
        echo "Codex returned agentcluster-ok, exited and released its credential."
        exit 0
      fi
      sleep 1
    done
    echo "Credential file still present" >&2
    exit 1
  fi
  sleep 1
done
echo "Codex did not finish. Inspect $unit inside $name." >&2
exit 1
