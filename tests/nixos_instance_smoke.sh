#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."
: "${AGENTCLUSTER_ADMIN_TOKEN:?Set the token used by the running control service}"
base="${AGENTCLUSTER_CONTROL_URL:-http://127.0.0.1:8080}"
source_id="smoke-$(date +%s)-$$"

request() {
  curl --fail-with-body -sS \
    -H "Authorization: Bearer $AGENTCLUSTER_ADMIN_TOKEN" \
    -H 'Content-Type: application/json' "$@"
}

show_run_failure() {
  local database="${AGENTCLUSTER_DB:-$PWD/agentcluster.sqlite3}"
  local query="SELECT id, state, failure FROM agent_instances WHERE blueprint_id=$blueprint_id ORDER BY rowid DESC LIMIT 1;"
  local record sqlite_bin

  echo "Run creation failed for blueprint $blueprint_id." >&2
  if ! sqlite_bin="$(command -v sqlite3)"; then
    echo "Install sqlite3 to inspect the instance failure." >&2
    return
  fi
  if record="$("$sqlite_bin" -readonly -list -noheader "$database" "$query" 2>/dev/null)"; then
    if [[ -n "$record" ]]; then
      echo "Instance failure: $record" >&2
      return
    fi
    echo "No instance record found in $database; set AGENTCLUSTER_DB to the control service's database path." >&2
  elif command -v sudo >/dev/null && record="$(sudo -n "$sqlite_bin" -readonly -list -noheader "$database" "$query" 2>/dev/null)"; then
    if [[ -n "$record" ]]; then
      echo "Instance failure: $record" >&2
      return
    fi
  fi
  echo "Inspect the control database with:" >&2
  echo "  sudo '$sqlite_bin' -readonly -list -noheader '$database' '$query'" >&2
}

source_body="$(jq -n --arg id "$source_id" '{id:$id,name:"Instance smoke test",protocol:"openai-chat",upstreamBase:"https://example.invalid/v1",providerKey:"smoke"}')"
request -X POST -d "$source_body" "$base/api/v1/llm-sources" >/dev/null

package="$(cargo run --quiet --locked -- pack tests/nix/runtime)"
preview="$(request -X POST -d "$package" "$base/api/v1/agent-blueprints/preview")"
settings="$(jq --arg id "$source_id" '.settings | .llm.sourceRef=$id | .instancePolicy.idleTimeoutSeconds=0' <<<"$preview")"
body="$(jq -n --argjson package "$package" --argjson settings "$settings" '{package:$package,settings:$settings}')"
blueprint="$(request -X POST -d "$body" "$base/api/v1/agent-blueprints")"
blueprint_id="$(jq -r '.id' <<<"$blueprint")"

run_body="$(jq -n --argjson id "$blueprint_id" '{blueprintId:$id,userId:"smoke-user",taskId:"smoke-task",ttlSeconds:60}')"
if ! lease="$(request -X POST -d "$run_body" "$base/api/v1/runs")"; then
  if [[ -n "$lease" ]]; then
    echo "Run response: $lease" >&2
  fi
  show_run_failure
  exit 1
fi
instance_id="$(jq -r '.instanceId' <<<"$lease")"
container_name="$(jq -r '.containerName' <<<"$lease")"
run_id="$(jq -r '.runId' <<<"$lease")"
credential_id="$(jq -r '.id' <<<"$lease")"
if jq -e 'has("token")' <<<"$lease" >/dev/null; then
  echo "Run response exposed the gateway token" >&2
  exit 1
fi
[[ "$container_name" =~ ^ac-[0-9a-f]{8}$ && "$run_id" =~ ^[0-9a-f]{32}$ ]] || {
  echo "Invalid container name in Run response: $container_name" >&2
  exit 1
}
systemctl is-active --quiet "container@${container_name}.service"
guest() {
  local tool="$1"
  shift
  sudo systemd-run --machine="$container_name" --quiet --wait --collect --pipe -- "/run/current-system/sw/bin/$tool" "$@"
}
guest test -s "/run/agentcluster/runs/${run_id}.token"
permissions="$(guest stat -c '%a:%U:%G' "/run/agentcluster/runs/${run_id}.token")"
[[ "$permissions" == "600:agent:agent" ]] || {
  echo "Unexpected credential permissions: $permissions" >&2
  exit 1
}
request -X DELETE "$base/api/v1/agent-credentials/$credential_id" >/dev/null

echo "Container ${container_name} for instance ${instance_id} started, received its credential file, and Run credential was revoked."
echo "The control service will reap the idle container on its next cleanup cycle."
