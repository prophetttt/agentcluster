#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."
token="${AGENTCLUSTER_NODE_TOKEN:-${AGENTCLUSTER_ADMIN_TOKEN:?Set AGENTCLUSTER_NODE_TOKEN}}"
base="${AGENTCLUSTER_NODE_URL:-${AGENTCLUSTER_CONTROL_URL:-http://127.0.0.1:8080}}"
suffix="$(date +%s)-$$"
tenant="smoke-tenant-$suffix"
ws="ws-smoke-$suffix"
rev_a="rev-smoke-a-$suffix"
rev_b="rev-smoke-b-$suffix"
callbacks=false
case "${1:-}" in
  --callbacks) callbacks=true ;;
  "") ;;
  *) echo "Usage: $0 [--callbacks]" >&2; exit 2 ;;
esac

request() {
  curl --fail-with-body -sS --connect-timeout 5 --max-time 900 \
    -H "Authorization: Bearer $token" \
    -H 'Content-Type: application/json' "$@"
}

confirm_delivery() {
  local queue="$1" target="$2" event_id attempt
  event_id="$(jq -ser --arg target "$target" \
    'map(select((.runId // .listenerId) == $target))[0].eventId' "$scratch/events")"
  for ((attempt=0; attempt<15; attempt++)); do
    if request "$base/internal/v1/outbox?queue=$queue&state=delivered" |
      jq -e --arg id "$event_id" --arg target "$target" --arg tenant "$tenant" '
        any(.events[]; .eventId == $id and .targetId == $target and .tenantId == $tenant
          and .attempts >= 2 and .deliveryState == "delivered")' >/dev/null; then
      return 0
    fi
    sleep 1
  done
  echo "Node did not confirm delivery for $queue event $event_id" >&2
  return 1
}

cleanup() {
  local id
  if [[ -n "$listener_url" ]]; then
    request -X DELETE "$listener_url?generation=1" >/dev/null 2>&1 || true
  fi
  for id in "${peer_run:-}" "${run_id:-}" "${rep_run:-}"; do
    if [[ -n "$id" ]]; then
      request -X DELETE "$base/internal/v1/executions/$id" >/dev/null 2>&1 || true
    fi
  done
  if [[ -n "${registered:-}" ]]; then
    request -X POST -d "$(jq -n --arg t "$tenant" '{tenantId:$t}')" \
      "$base/internal/v1/instances/retire" >/dev/null 2>&1 || true
    for ((i=0; i<30; i++)); do
      if request -X DELETE "$base/internal/v1/workspaces/$ws" >/dev/null 2>&1; then
        registered=""
        break
      fi
      sleep 1
    done
  fi
  if [[ -n "${receiver:-}" ]]; then
    kill "$receiver" 2>/dev/null || true
    wait "$receiver" 2>/dev/null || true
  fi
  if [[ -n "${scratch:-}" ]]; then
    rm -f "$scratch/events" "$scratch/ready"
    rmdir "$scratch"
  fi
  if [[ -n "${registered:-}" ]]; then
    echo "Failed to clean up workspace $ws for tenant $tenant" >&2
    exit 1
  fi
}
scratch=""
receiver=""
registered=""
listener_url=""
run_id="" peer_run="" rep_run=""
trap cleanup EXIT

if $callbacks; then
  scratch="$(mktemp -d)"
  python3 tests/callback_receiver.py "$tenant" "$scratch" &
  receiver=$!
  for ((i=0; i<100; i++)); do
    [[ -e "$scratch/ready" ]] && break
    kill -0 "$receiver"
    sleep 0.1
  done
  [[ -e "$scratch/ready" ]] || { echo "Callback receiver failed to start" >&2; exit 1; }
fi

# 1. Verify JWKS endpoint is publicly readable and serves an Ed25519 key.
curl --fail-with-body -sS "$base/internal/v1/jwks.json" |
  jq -e '.keys | length >= 1 and .[0].kty == "OKP" and .[0].crv == "Ed25519" and .[0].alg == "EdDSA"' >/dev/null

# 2. Register workspace and optionally pin an explicit /32 IP.
request -X PUT -d "$(jq -n --arg t "$tenant" '{tenantId:$t,epoch:1}')" \
  "$base/internal/v1/workspaces/$ws" >/dev/null
registered=yes

network_url="$base/internal/v1/tenants/$tenant/network"
if [[ -n "${AGENTCLUSTER_SMOKE_CIDR:-}" ]]; then
  request -X PUT -d "$(jq -n --arg cidr "$AGENTCLUSTER_SMOKE_CIDR" '{cidr:$cidr}')" "$network_url" >/dev/null
fi

# 3. Cache runtime test revision A (port 8080).
package="$(cargo run --quiet --locked -- pack tests/nix/runtime)"
preview="$(request -X POST -d "$package" "$base/internal/v1/revisions/preview")"
settings="$(jq '.settings | .instancePolicy.idleTimeoutSeconds=600' <<<"$preview")"
request -X PUT -d "$(jq -n --argjson p "$package" '{package:$p}')" \
  "$base/internal/v1/revisions/$rev_a" >/dev/null

# 4. Provision first container and verify no raw JWT is leaked in HTTP response.
exec_body="$(jq -n \
  --arg t "$tenant" --arg w "$ws" --arg r "$rev_a" --argjson s "$settings" \
  '{tenantId:$t,workspaceId:$w,workspaceEpoch:1,revisionId:$r,settings:$s,poolKey:"primary",ttlSeconds:600}')"
lease="$(request -X POST -d "$exec_body" "$base/internal/v1/executions")"
if jq -e 'has("token")' <<<"$lease" >/dev/null; then
  echo "Execution response exposed the Run JWT" >&2
  exit 1
fi
instance_id="$(jq -er '.instanceId' <<<"$lease")"
container_name="$(jq -er '.containerName' <<<"$lease")"
run_id="$(jq -er '.runId' <<<"$lease")"
[[ "$container_name" =~ ^ac-[0-9a-f]{8}$ ]] || {
  echo "Invalid container name: $container_name" >&2
  exit 1
}

unit="container@${container_name}.service"
systemctl is-active --quiet "$unit"

# 5. Live cgroup resize without restarting container leader.
pid_before="$(systemctl show "$unit" -p MainPID --value)"
request -X PUT -d '{"cpuPercent":75,"memoryBytes":536870912,"tasksMax":144}' \
  "$base/internal/v1/tenants/$tenant/instances/$instance_id/resources" >/dev/null
request "$base/internal/v1/tenants/$tenant/resources" | jq -e --arg id "$instance_id" \
  'any(.instances[]; .instanceId==$id and .cpuPercent==75 and .tasksMax==144)' >/dev/null
[[ "$(systemctl show "$unit" -p TasksMax --value)" == 144 ]]
[[ "$(systemctl show "$unit" -p MemoryMax --value)" == 536870912 ]]
[[ "$(systemctl show "$unit" -p MainPID --value)" == "$pid_before" ]]

guest() {
  local tool="$1"
  shift
  sudo systemd-run --machine="$container_name" --quiet --wait --collect --pipe -- "/run/current-system/sw/bin/$tool" "$@"
}

assigned="$(request "$network_url" | jq -er '.cidr')"
[[ "$assigned" == */32 && "$(jq -er '.assignedCidr' <<<"$lease")" == "$assigned" ]]
guest ip -j -4 addr show dev eth0 | jq -e --arg ip "${assigned%/32}" 'any(.[0].addr_info[]; .local==$ip)' >/dev/null
[[ "$(guest cat /run/agentcluster/assigned-cidr)" == "$assigned" ]]

# 6. Verify Ed25519 Run JWT format and permissions inside container.
token_file="/run/agentcluster/runs/${run_id}.token"
guest test -s "$token_file"
permissions="$(guest stat -c '%a:%U:%G' "$token_file")"
[[ "$permissions" == "600:agent:agent" ]] || {
  echo "Unexpected credential permissions: $permissions" >&2
  exit 1
}
dot_count="$(guest tr -cd '.' < <(guest cat "$token_file") | wc -c)"
[[ "$dot_count" == 2 ]] || {
  echo "Expected compact 3-part JWT in $token_file" >&2
  exit 1
}

# 7. Same tenant, different pool, identical listener => 409 conflict.
conflict_body="$(jq '.poolKey="conflict"' <<<"$exec_body")"
status="$(curl -sS -o /dev/null -w '%{http_code}' -H "Authorization: Bearer $token" \
  -H 'Content-Type: application/json' -d "$conflict_body" "$base/internal/v1/executions")"
[[ "$status" == 409 ]] || { echo "Expected listener conflict, got HTTP $status" >&2; exit 1; }

# 8. Second Agent on distinct port 8081 joins the same user netns.
second_package="$(jq '.files["agent.nix"] |= (sub("8080";"8081") | sub("runtime-smoke-agent";"runtime-smoke-peer"))' <<<"$package")"
second_settings="$(request -X POST -d "$second_package" "$base/internal/v1/revisions/preview" |
  jq '.settings | .instancePolicy.idleTimeoutSeconds=60')"
request -X PUT -d "$(jq -n --argjson p "$second_package" '{package:$p}')" \
  "$base/internal/v1/revisions/$rev_b" >/dev/null
peer_body="$(jq -n --arg t "$tenant" --arg w "$ws" --arg r "$rev_b" --argjson s "$second_settings" \
  '{tenantId:$t,workspaceId:$w,workspaceEpoch:1,revisionId:$r,settings:$s,poolKey:"peer",ttlSeconds:600}')"
peer="$(request -X POST -d "$peer_body" "$base/internal/v1/executions")"
peer_name="$(jq -er '.containerName' <<<"$peer")"
peer_run="$(jq -er '.runId' <<<"$peer")"
[[ "$peer_name" != "$container_name" && "$(jq -er '.assignedCidr' <<<"$peer")" == "$assigned" ]]

netns() {
  local leader
  leader="$(machinectl show "$1" --property=Leader --value)"
  sudo readlink "/proc/$leader/ns/net"
}
first_ns="$(netns "$container_name")"
peer_ns="$(netns "$peer_name")"
[[ -n "$first_ns" && "$first_ns" == "$peer_ns" && "$first_ns" != "$(readlink /proc/self/ns/net)" ]]

# 9. Both guests must see the configured workspace policy as the agent user.
agent_command() {
  local machine="$1" tool="$2"
  shift 2
  sudo systemd-run --machine="$machine" --uid=agent --quiet --wait --collect --pipe -- \
    "/run/current-system/sw/bin/$tool" "$@"
}
check_shared() {
  agent_command "$1" test -r /workspace/shared
  agent_command "$1" test ! -w /workspace/shared
  agent_command "$1" test -w "/workspace/out/$1"
  agent_command "$1" test ! -e "/workspace/out/$2"
}
marker="/workspace/.smoke-$run_id"
if [[ "${AGENTCLUSTER_WORKSPACE_MODE:-}" == append-only ]]; then
  check_shared "$container_name" "$peer_name"
  check_shared "$peer_name" "$container_name"
  for machine in "$container_name" "$peer_name"; do
    output="/workspace/out/$machine/.smoke-$run_id"
    agent_command "$machine" touch "$output"
    agent_command "$machine" unlink "$output"
  done
else
  guest touch "$marker"
fi
guest grep -Fx 'PORT="8080"' /opt/agentcluster.env

request -X DELETE "$base/internal/v1/executions/$peer_run" >/dev/null
request -X DELETE "$base/internal/v1/executions/$run_id" >/dev/null
request -X POST -d "$(jq -n --arg t "$tenant" '{tenantId:$t}')" \
  "$base/internal/v1/instances/retire" | jq -e '.retiredCount == 2' >/dev/null

replacement="$(request -X POST -d "$exec_body" "$base/internal/v1/executions")"
[[ "$(jq -er '.instanceId' <<<"$replacement")" != "$instance_id" ]]
container_name="$(jq -er '.containerName' <<<"$replacement")"
rep_run="$(jq -er '.runId' <<<"$replacement")"
if [[ "${AGENTCLUSTER_WORKSPACE_MODE:-}" == append-only ]]; then
  check_shared "$container_name" "$peer_name"
else
  guest test -f "$marker"
  guest unlink "$marker"
fi
request -X DELETE "$base/internal/v1/executions/$rep_run" >/dev/null
request -X POST -d "$(jq -n --arg t "$tenant" '{tenantId:$t}')" \
  "$base/internal/v1/instances/retire" >/dev/null
if $callbacks; then
  for id in "$run_id" "$peer_run" "$rep_run"; do
    for ((i=0; i<45; i++)); do
      kill -0 "$receiver"
      if jq -se --arg id "$id" --arg ws "$ws" '
        map(select(.runId == $id)) |
        .[0] as $first | length >= 2 and all(. == $first) and
        $first.type == "run.ended.v1" and $first.workspaceId == $ws and
        $first.workspaceEpoch == 1 and $first.outcome == "cancelled"' "$scratch/events" >/dev/null; then
        break
      fi
      sleep 1
    done
    ((i < 45)) || { echo "Missing stable Run callback retry for $id" >&2; exit 1; }
    confirm_delivery run "$id"
  done

  listener="lst-$suffix"
  listener_url="$base/internal/v1/listeners/$listener"
  revision="rev-listener-$suffix"
  package="$(cargo run --quiet --locked -- pack tests/nix/listener)"
  request -X PUT -d "$(jq -n --argjson p "$package" '{package:$p}')" \
    "$base/internal/v1/revisions/$revision" >/dev/null
  expires="$(date -u -d '+15 minutes' +%FT%TZ)"
  body="$(jq -n --arg id "$listener" --arg t "$tenant" --arg w "$ws" \
    --arg rev "$revision" --arg expires "$expires" '{
      listenerId:$id, generation:1, tenantId:$t, triggerId:$id, revision:1,
      workspaceId:$w, workspaceEpoch:1, revisionId:$rev, listenerKey:"inbox",
      credentialRef:"smoke", sourceCredential:"fixture-secret", resumeCursor:"msg_41",
      leaseExpiresAt:$expires, limits:{cpuPercent:25,memoryBytes:268435456,tasksMax:64}
    }')"
  request -X PUT -d "$body" "$listener_url" | jq -e '.generation == 1' >/dev/null
  for ((i=0; i<840; i++)); do
    view="$(request "$listener_url")"
    jq -e 'has("sourceCredential") | not' <<<"$view" >/dev/null
    case "$(jq -er .state <<<"$view")" in
      running) break ;;
      failed|expired|stopped)
        jq '{state,lastErrorCode}' <<<"$view" >&2
        exit 1 ;;
    esac
    sleep 1
  done
  ((i < 840)) || { echo "Listener did not start" >&2; exit 1; }
  renewed="$(date -u -d '+20 minutes' +%FT%TZ)"
  request -X PUT -d "$(jq -n --arg exp "$renewed" \
    '{generation:1,workspaceEpoch:1,leaseExpiresAt:$exp}')" "$listener_url/lease" |
    jq -e --arg exp "$renewed" '.generation == 1 and .leaseExpiresAt == $exp' >/dev/null
  for ((i=0; i<60; i++)); do
    kill -0 "$receiver"
    if jq -se --arg id "$listener" '
      map(select(.listenerId == $id)) | .[0] as $first |
      length >= 2 and all(. == $first) and $first.generation == 1 and
      $first.type == "mail.received.v1" and $first.sourceEventId == "msg_42" and
      $first.payload == {"previous":"msg_41"} and $first.cursor == "msg_42" and
      ($first | tostring | contains("fixture-secret") | not)' "$scratch/events" >/dev/null; then
      break
    fi
    sleep 1
  done
  ((i < 60)) || { echo "Missing stable Listener callback retry for $listener" >&2; exit 1; }
  confirm_delivery listener "$listener"
  request -X DELETE "$listener_url?generation=1" >/dev/null
  for ((i=0; i<60; i++)); do
    if request "$listener_url" | jq -e '.state == "stopped"' >/dev/null; then
      break
    fi
    sleep 1
  done
  ((i < 60)) || { echo "Listener did not stop" >&2; exit 1; }
  listener_url=""
  echo "Verified Run and Listener callback retries, guest socket delivery, lease renewal and shutdown."
fi
echo "Verified JWKS, Run JWT, shared netns, port conflict, cgroup resize, retirement and workspace mounts."
