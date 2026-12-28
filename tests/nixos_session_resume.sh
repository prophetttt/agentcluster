#!/usr/bin/env bash
# Exercise Codex against DeepSeek directly across two nspawn containers.
set +x
set -euo pipefail
key="${DEEPSEEK_API_KEY:-}"
unset DEEPSEEK_API_KEY
cd "$(dirname "$0")/.."

die() { echo "FAIL: $*" >&2; exit 1; }
model="${DEEPSEEK_MODEL:-deepseek-flash}"
base="${AGENTCLUSTER_NODE_URL:-${AGENTCLUSTER_CONTROL_URL:-http://127.0.0.1:8080}}"
[[ "$base" =~ ^https?://(127\.0\.0\.1|localhost|\[::1\])(:[0-9]+)?/?$ ]] ||
  die "Use a local node URL for the temporary DeepSeek credential"
api="${base%/}/internal/v1"
token="${AGENTCLUSTER_NODE_TOKEN:-${AGENTCLUSTER_ADMIN_TOKEN:-}}"
auth=(-H "Accept: application/json")
case "${AGENTCLUSTER_NO_AUTH:-0}" in
  1|true) ;;
  *) [[ -n "$token" ]] || die "Set AGENTCLUSTER_NODE_TOKEN or AGENTCLUSTER_NO_AUTH=1"
     auth=(-H "Authorization: Bearer $token") ;;
esac
list_containers() {
  if (( EUID == 0 )); then nixos-container list; else sudo nixos-container list; fi
}
# Ensure this terminal can inspect the local host before allocating resources.
list_containers >/dev/null
random_hex() { od -An -N12 -tx1 /dev/urandom | tr -d ' \n'; }
suffix="$(random_hex)"
tenant="ten_resume_$suffix"
ws="ws_resume_$suffix"
rev="rev_resume_$suffix"
session="ses_$suffix"
credential="cred_resume_$suffix"
credential_pending=false
run=""
registered=false
cleanup_success=""

request() {
  local method="$1" route="$2" body
  shift 2
  if ! body="$(curl -q --noproxy '*' -sS --fail-with-body --connect-timeout 5 --max-time 900 \
      "${auth[@]}" -H 'Content-Type: application/json' -X "$method" "$api/$route" "$@")"; then
    if [[ "$route" == llm-credentials/* ]]; then
      echo "$method $route failed (credential response suppressed)" >&2
      return 1
    fi
    echo "$method $route failed: $body" >&2
    if [[ "$method" == PUT && "$route" == "tenants/$tenant/network" ]] &&
       jq -e '.status == 409' <<<"$body" >/dev/null 2>&1; then
      echo "$cidr is unavailable. Use a free /32 or set AGENTCLUSTER_PREVIOUS_SMOKE_TENANT to the previous test tenant holding this address." >&2
    fi
    if [[ "$route" == executions && -z "${AGENTCLUSTER_SMOKE_CIDR:-}" ]] &&
       jq -e '.status == 409 and (.code == "conflict" or .code == "ip_pool_missing" or .code == "ip_pool_exhausted")' <<<"$body" >/dev/null 2>&1; then
      echo "Check AGENTCLUSTER_IP_POOL in the node service (including sudo --preserve-env) and available addresses, or set AGENTCLUSTER_SMOKE_CIDR to an unused private /32 for this test." >&2
    fi
    return 1
  fi
  printf '%s\n' "$body"
}

remove_credential() {
  $credential_pending || return 0
  local status
  # The PUT may have succeeded even if the client lost its response.
  status="$(curl -q --noproxy '*' -sS --max-time 10 "${auth[@]}" -X DELETE \
    -o /dev/null -w '%{http_code}' "$api/llm-credentials/$credential")" || return 1
  [[ "$status" == 204 || "$status" == 404 ]] || return 1
  credential_pending=false
}

cleanup() {
  local rc=$? i
  trap - EXIT
  if $registered; then
    echo "Cleaning up $tenant"
    if [[ -n "$run" ]]; then
      request DELETE "executions/$run" >/dev/null 2>&1 || true
    fi
    for ((i=0; i<20; i++)); do
      request POST instances/retire -d "{\"tenantId\":\"$tenant\"}" >/dev/null 2>&1 || true
      # The tenant address survives workspace deletion. Release only our test
      # tenant's allocation, after the node confirms there are no live instances.
      if remove_credential && request DELETE "tenants/$tenant/network" >/dev/null 2>&1 &&
         request DELETE "workspaces/$ws" >/dev/null 2>&1; then
        if [[ -n "${cleanup_success:-}" ]]; then echo "$cleanup_success"; fi
        exit "$rc"
      fi
      sleep 1
    done
    echo "Cleanup incomplete: tenant=$tenant workspace=$ws run=$run credential=$credential pending=$credential_pending" >&2
    exit 1
  fi
  exit "$rc"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

echo "[1/5] Preparing DeepSeek model=$model tenant=$tenant workspace=$ws session=$session"
if [[ -n "${AGENTCLUSTER_BIN:-}" ]]; then
  package="$("$AGENTCLUSTER_BIN" pack agents/codex)"
elif [[ -x ./result/bin/agentcluster ]]; then
  package="$(./result/bin/agentcluster pack agents/codex)"
else
  package="$(cargo run --quiet --locked -- pack agents/codex)"
fi
preview="$(request POST revisions/preview -d "$package")"
settings="$(jq -ce --arg cred "$credential" --arg model "$model" '
  .settings | .llm={mode:"runtime",credentialRef:$cred,model:$model}
  | .instancePolicy.maxConcurrentTasks=1 | .instancePolicy.idleTimeoutSeconds=600' <<<"$preview")"
request PUT "workspaces/$ws" -d "{\"tenantId\":\"$tenant\",\"epoch\":1}" >/dev/null
registered=true
cidr="${AGENTCLUSTER_SMOKE_CIDR:-}"
previous="${AGENTCLUSTER_PREVIOUS_SMOKE_TENANT:-}"
if [[ -n "$previous" ]]; then
  [[ "$previous" =~ ^ten_resume_[0-9a-f]{24}$ && -n "$cidr" ]] ||
    die "Specify a previous session smoke tenant and AGENTCLUSTER_SMOKE_CIDR"
  binding="$(request GET "tenants/$previous/network")"
  if jq -e --arg t "$previous" --arg ip "$cidr" '.tenantId==$t and .cidr==$ip' <<<"$binding" >/dev/null; then
    echo "Releasing $cidr from previous test tenant $previous (idle instances only)"
    jq -nc --arg t "$previous" '{tenantId:$t}' | request POST instances/retire -d @- >/dev/null
    request DELETE "tenants/$previous/network" >/dev/null ||
      die "Cannot release $cidr from $previous. Check its active Runs and instances."
  else
    echo "No matching binding on $previous. Leaving that tenant unchanged."
  fi
fi
if [[ -n "$cidr" ]]; then
  echo "Binding $cidr to $tenant"
  jq -nc --arg cidr "$cidr" '{cidr:$cidr}' |
    request PUT "tenants/$tenant/network" -d @- >/dev/null
fi

if [[ -z "$key" ]]; then
  [[ -t 0 ]] || die "Set DEEPSEEK_API_KEY or run interactively"
  IFS= read -rs -p "DeepSeek API key (hidden): " key
  echo
fi
[[ -n "$key" ]] || die "Missing DeepSeek API key"
jq -nc --argjson p "$package" '{package:$p}' | request PUT "revisions/$rev" -d @- >/dev/null

# Send the secret over stdin only. Both leases must resolve the same credential.
credential_pending=true
printf '%s' "$key" | jq -Rsc --arg t "$tenant" --arg model "$model" \
  '{tenantId:$t,name:"DeepSeek session smoke",apiUrl:"https://api.deepseek.com",
    apiKey:.,wireApi:"responses",defaultModel:$model}' |
  request PUT "llm-credentials/$credential" --data-binary @- >/dev/null
unset key

# Assign run before POST so cleanup also handles a lost lease response.
reserve() {
  local version="$1" lease names
  run="run_${suffix}_$version"
  lease="$(jq -nc --arg t "$tenant" --arg w "$ws" --arg rev "$rev" --arg id "$run" \
    --arg sid "$session" --argjson v "$version" --argjson settings "$settings" \
    '{runId:$id,tenantId:$t,userId:"usr_resume",workspaceId:$w,workspaceEpoch:1,
      revisionId:$rev,settings:$settings,poolKey:"resume",ttlSeconds:600,
      sessionId:$sid,expectedSessionVersion:$v}' | request POST executions -d @-)"
  jq -e --arg r "$run" --arg s "$session" --argjson v "$version" \
    '.runId==$r and .sessionId==$s and .sessionVersion==$v and .state=="leased"' \
    <<<"$lease" >/dev/null || die "Unexpected session lease: $lease"
  instance="$(jq -er '.instanceId' <<<"$lease")"
  name="$(jq -er '.containerName' <<<"$lease")"
  echo "  run=$run instance=$instance container=$name sessionVersion=$version"
  names="$(list_containers)"
  grep -Fxq "$name" <<<"$names" || die "$name missing from local nixos-container list"
}

turn() {
  local goal="$1" expected="$2" result i
  jq -nc --arg model "$model" --arg goal "$goal" '{model:$model,goal:$goal}' |
    request POST "executions/$run/turn" -d @- >/dev/null
  for ((i=0; i<620; i++)); do
    result="$(request GET "executions/$run")"
    if jq -e '.state=="ended"' <<<"$result" >/dev/null; then
      jq '{runId,sessionId,sessionVersion,outcome,turnStatus,error,output}' <<<"$result"
      jq -e --arg r "$run" --arg id "$instance" --arg s "$session" --arg answer "$expected" \
        '.runId==$r and .instanceId==$id and .sessionId==$s and .outcome=="succeeded"
         and .turnStatus=="succeeded" and ((.output | gsub("^\\s+|\\s+$";""))==$answer)' \
        <<<"$result" >/dev/null || die "$run failed or did not return exactly $expected"
      run=""
      return
    fi
    if (( i % 15 == 0 )); then
      jq -r '"  Waiting for \(.runId) state=\(.state) turn=\(.turnStatus) model=\(.turnModel) leaseRemaining=\((.deadline-now)|floor)s"' <<<"$result"
    fi
    if (( i == 15 )); then
      echo "  Node logs: codex_turn run=$run"
      echo "  Guest logs: sudo journalctl -M $name -u codex-agent@$run.service -n 60 -f"
    fi
    sleep 1
  done
  die "Timed out waiting for $run"
}

echo "[2/5] Run A — creating checkpoint"
reserve 0
first_instance="$instance"
first_name="$name"
marker="$(random_hex)"
turn "Remember this verification code in this conversation only: $marker. Do not use tools or write files. Reply exactly SAVED." SAVED

echo "[3/5] Destroying $first_name before requesting Run B"
jq -nc --arg t "$tenant" --arg id "$first_instance" '{tenantId:$t,instanceId:$id}' |
  request POST instances/retire -d @- | jq -e '.retiredCount==1' >/dev/null ||
  die "Runtime did not retire exactly one instance"
for ((i=0; i<30; i++)); do
  names="$(list_containers)"
  if ! grep -Fxq "$first_name" <<<"$names"; then break; fi
  sleep 1
done
(( i < 30 )) || die "$first_name still exists on the host"
echo "  Confirmed $first_name no longer exists"

echo "[4/5] Run B — requiring checkpoint version 1"
reserve 1
[[ "$instance" != "$first_instance" && "$name" != "$first_name" ]] ||
  die "Run B reused the old instance or container"

echo "[5/5] Checking recall without sending the code again"
# The expected value is only used locally, never in the second request.
turn "What verification code did I give you in the previous turn? Return only the exact code. Do not use tools or access files." "$marker"
cleanup_success="PASS: $session restored across $first_name -> $name (version 0 -> 1)"
