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

request() {
  curl --fail-with-body -sS \
    -H "Authorization: Bearer $token" \
    -H 'Content-Type: application/json' "$@"
}

cleanup() {
  request -X DELETE "$base/internal/v1/workspaces/$ws" >/dev/null 2>&1 || true
}
trap cleanup EXIT

# 1. Verify JWKS endpoint is publicly readable and serves an Ed25519 key.
curl --fail-with-body -sS "$base/internal/v1/jwks.json" |
  jq -e '.keys | length >= 1 and .[0].kty == "OKP" and .[0].crv == "Ed25519" and .[0].alg == "EdDSA"' >/dev/null

# 2. Register workspace and optionally pin an explicit /32 IP.
request -X PUT -d "$(jq -n --arg t "$tenant" '{tenantId:$t,epoch:1}')" \
  "$base/internal/v1/workspaces/$ws" >/dev/null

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

# 9. Workspace persistence across instance retirement and replacement.
marker="/workspace/.smoke-$run_id"
guest touch "$marker"
guest grep -Fx 'PORT="8080"' /opt/agentcluster.env

request -X DELETE "$base/internal/v1/executions/$peer_run" >/dev/null
request -X DELETE "$base/internal/v1/executions/$run_id" >/dev/null
request -X POST -d "$(jq -n --arg t "$tenant" '{tenantId:$t}')" \
  "$base/internal/v1/instances/retire" | jq -e '.retiredCount == 2' >/dev/null

replacement="$(request -X POST -d "$exec_body" "$base/internal/v1/executions")"
[[ "$(jq -er '.instanceId' <<<"$replacement")" != "$instance_id" ]]
container_name="$(jq -er '.containerName' <<<"$replacement")"
rep_run="$(jq -er '.runId' <<<"$replacement")"
guest test -f "$marker"
guest unlink "$marker"
request -X DELETE "$base/internal/v1/executions/$rep_run" >/dev/null
request -X POST -d "$(jq -n --arg t "$tenant" '{tenantId:$t}')" \
  "$base/internal/v1/instances/retire" >/dev/null
echo "Verified JWKS, Ed25519 Run JWT, shared netns, listener conflict, cgroup resize, retire and persistent workspace."
