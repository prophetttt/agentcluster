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
settings="$(jq --arg id "$source_id" '.settings | .llm.sourceRef=$id | .instancePolicy.idleTimeoutSeconds=600' <<<"$preview")"
body="$(jq -n --argjson package "$package" --argjson settings "$settings" '{package:$package,settings:$settings}')"
blueprint="$(request -X POST -d "$body" "$base/api/v1/agent-blueprints")"
blueprint_id="$(jq -r '.id' <<<"$blueprint")"

network_url="$base/api/v1/users/smoke-user/network"
if [[ -n "${AGENTCLUSTER_SMOKE_CIDR:-}" ]]; then
  request -X PUT -d "$(jq -n --arg cidr "$AGENTCLUSTER_SMOKE_CIDR" '{cidr:$cidr}')" "$network_url" >/dev/null
fi
run_body="$(jq -n --argjson id "$blueprint_id" '{blueprintId:$id,userId:"smoke-user",taskId:("smoke-"+($id|tostring)),ttlSeconds:600}')"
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
unit="container@${container_name}.service"
resource_url="$base/api/v1/users/smoke-user"
pid_before="$(systemctl show "$unit" -p MainPID --value)"
request -X PUT -d '{"cpuPercent":75,"memoryBytes":536870912,"tasksMax":144}' \
  "$resource_url/instances/$instance_id/resources" >/dev/null
request "$resource_url/resources" | jq -e --arg id "$instance_id" \
  'any(.instances[]; .instanceId==$id and .allocation=="reserved" and .cpuPercent==75 and .tasksMax==144)' >/dev/null
[[ "$(systemctl show "$unit" -p TasksMax --value)" == 144 ]]
[[ "$(systemctl show "$unit" -p MemoryMax --value)" == 536870912 ]]
[[ "$(systemctl show "$unit" -p MainPID --value)" == "$pid_before" ]]
guest() {
  local tool="$1"
  shift
  sudo systemd-run --machine="$container_name" --quiet --wait --collect --pipe -- "/run/current-system/sw/bin/$tool" "$@"
}
assigned="$(request "$network_url" | jq -er '.cidr')"
[[ "$assigned" == */32 && "$(jq -r '.assignedCidr' <<<"$lease")" == "$assigned" ]]
guest ip -j -4 addr show dev eth0 | jq -e --arg ip "${assigned%/32}" 'any(.[0].addr_info[]; .local==$ip)' >/dev/null
[[ "$(guest cat /run/agentcluster/assigned-cidr)" == "$assigned" ]]
# Same user, different task, identical listener. The scheduler must reject it
# before starting any container or allocating another IP.
conflict_body="$(jq '.taskId="smoke-port-conflict"' <<<"$run_body")"
status="$(curl -sS -o /dev/null -w '%{http_code}' -H "Authorization: Bearer $AGENTCLUSTER_ADMIN_TOKEN" \
  -H 'Content-Type: application/json' -d "$conflict_body" "$base/api/v1/runs")"
[[ "$status" == 409 ]] || { echo "Expected listener conflict, got HTTP $status" >&2; exit 1; }
guest test -s "/run/agentcluster/runs/${run_id}.token"
permissions="$(guest stat -c '%a:%U:%G' "/run/agentcluster/runs/${run_id}.token")"
[[ "$permissions" == "600:agent:agent" ]] || {
  echo "Unexpected credential permissions: $permissions" >&2
  exit 1
}
# A second Agent with a distinct listener must join the first network.
second_package="$(jq '.files["agent.nix"] |= (sub("8080";"8081") | sub("runtime-smoke-agent";"runtime-smoke-peer"))' <<<"$package")"
second_settings="$(request -X POST -d "$second_package" "$base/api/v1/agent-blueprints/preview" |
  jq --arg id "$source_id" '.settings | .llm.sourceRef=$id | .instancePolicy.idleTimeoutSeconds=0')"
second_body="$(jq -n --argjson package "$second_package" --argjson settings "$second_settings" '{package:$package,settings:$settings}')"
second_id="$(request -X POST -d "$second_body" "$base/api/v1/agent-blueprints" | jq -er '.id')"
peer_body="$(jq --argjson id "$second_id" '.blueprintId=$id | .taskId=("peer-"+($id|tostring))' <<<"$run_body")"
peer="$(request -X POST -d "$peer_body" "$base/api/v1/runs")"
peer_name="$(jq -er '.containerName' <<<"$peer")"
[[ "$peer_name" != "$container_name" && "$(jq -er '.assignedCidr' <<<"$peer")" == "$assigned" ]]
netns() {
  local leader
  leader="$(machinectl show "$1" --property=Leader --value)"
  sudo readlink "/proc/$leader/ns/net"
}
first_ns="$(netns "$container_name")"
peer_ns="$(netns "$peer_name")"
[[ -n "$first_ns" && "$first_ns" == "$peer_ns" && "$first_ns" != "$(readlink /proc/self/ns/net)" ]]
# The first instance uses a 600-second idle timeout. Editing the port must
# bypass that timeout, and leave the user workspace intact.
settings_url="$base/api/v1/users/smoke-user/agents/$blueprint_id/settings"
config="$(request "$settings_url")"
override="$(jq '{blueprintRevision,configRevision,overrides:{ports:{web:8081}}}' <<<"$config")"
status="$(curl -sS -o /dev/null -w '%{http_code}' -H "Authorization: Bearer $AGENTCLUSTER_ADMIN_TOKEN" \
  -H 'Content-Type: application/json' -X PUT -d "$override" "$settings_url")"
[[ "$status" == 409 ]] || { echo "Expected peer port conflict, got HTTP $status" >&2; exit 1; }
marker="/workspace/.smoke-$run_id"
guest touch "$marker"
guest grep -Fx 'PORT="8080"' /opt/agentcluster.env
request -X DELETE "$base/api/v1/agent-credentials/$(jq -er '.id' <<<"$peer")" >/dev/null
request -X DELETE "$base/api/v1/agent-credentials/$credential_id" >/dev/null
override="$(jq '.overrides.ports.web=8082 | .overrides.idleTimeoutSeconds=0' <<<"$override")"
request -X PUT -d "$override" "$settings_url" | jq -e '.effective.network.ports[0].container == 8082' >/dev/null
for attempt in {1..60}; do
  if ! systemctl is-active --quiet "$unit" && ! systemctl is-active --quiet "container@$peer_name.service"; then break; fi
  sleep 1
done
if systemctl is-active --quiet "$unit"; then echo "Old instance still running after settings edit" >&2; exit 1; fi
replacement="$(request -X POST -d "$run_body" "$base/api/v1/runs")"
[[ "$(jq -er '.instanceId' <<<"$replacement")" != "$instance_id" ]]
container_name="$(jq -er '.containerName' <<<"$replacement")"
guest grep -Fx 'PORT="8082"' /opt/agentcluster.env
guest test -f "$marker"
guest unlink "$marker"
request -X DELETE "$base/api/v1/agent-credentials/$(jq -er '.id' <<<"$replacement")" >/dev/null
echo "Verified shared network, listener conflict, port edit, old instance shutdown and persistent workspace."
