#!/usr/bin/env bash
# Run on an isolated NixOS stateless execution node.
# Verifies pure Nix environment, S3 HTTP PUT/GET final-artifact transfer, dynamic tmpfs profile mount/revoke, and WebSocket stdio.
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
run=""
s3_pid=""

# Start a minimal loopback S3-compatible HTTP PUT/GET mock server for the smoke test.
python3 - "$tmp/s3" "$tmp/s3_addr" <<'PY' &
import http.server, os, sys
root, addr_file = sys.argv[1], sys.argv[2]
os.makedirs(root, exist_ok=True)
class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args): pass
    def _path(self):
        rel = self.path.split('?', 1)[0].lstrip('/')
        full = os.path.realpath(os.path.join(root, rel))
        if not full.startswith(os.path.realpath(root) + os.sep):
            raise ValueError("escape")
        return full
    def do_PUT(self):
        dest = self._path()
        os.makedirs(os.path.dirname(dest), exist_ok=True)
        n = int(self.headers.get("Content-Length", "0"))
        with open(dest, "wb") as f:
            f.write(self.rfile.read(n))
        self.send_response(200); self.end_headers()
    def do_GET(self):
        dest = self._path()
        if not os.path.isfile(dest):
            self.send_response(404); self.end_headers(); return
        data = open(dest, "rb").read()
        self.send_response(200)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)
srv = http.server.HTTPServer(("127.0.0.1", 0), Handler)
with open(addr_file, "w") as f:
    f.write(f"http://127.0.0.1:{srv.server_port}")
srv.serve_forever()
PY
s3_pid=$!

for ((i=0; i<50; i++)); do
  [[ -s "$tmp/s3_addr" ]] && break
  sleep 0.1
done
s3_url="$(cat "$tmp/s3_addr")"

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
  if [[ -n "$s3_pid" ]]; then kill "$s3_pid" 2>/dev/null || true; fi
  for ((i=0; i<20; i++)); do
    if request DELETE "tenants/$tenant/network" >/dev/null 2>&1; then break; fi
    sleep 1
  done
  rm -rf "$tmp"
  if (( rc==0 )); then echo "PASS: stateless node, verified S3 inputs/outputs, dynamic profile and WebSocket stdio"; fi
  exit "$rc"
}
trap cleanup EXIT

"$bin" pack tests/nix/environment > "$tmp/package"
if [[ -n "${AGENTCLUSTER_SMOKE_CIDR:-}" ]]; then
  jq -nc --arg cidr "$AGENTCLUSTER_SMOKE_CIDR" '{cidr:$cidr}' |
    request PUT "tenants/$tenant/network" -d @- >/dev/null
fi

# Run A: dynamic profile mount/revoke + final artifact upload to S3 (scratch file excluded).
run="run_${suffix}_a"
jq -nc --arg r "$run" --arg t "$tenant" --arg rev "rev_$suffix" \
  --slurpfile package "$tmp/package" \
  '{runId:$r,tenantId:$t,userId:"test",revisionId:$rev,ttlSeconds:600,package:$package[0]}' |
  request POST environments -d @- > "$tmp/lease"
jq -er .stdioToken "$tmp/lease" > "$AGENTCLUSTER_STDIO_TOKEN_FILE"
first="$(jq -er .instanceId "$tmp/lease")"

jq -nc '{name:"demo-auth",readOnly:true,source:{mode:"inline_files",files:{"token":"smoke-token-123"}}}' |
  request PUT "environments/$run/profiles/demo-auth" -d @- >/dev/null

"$bin" stdio "$run" shell <<'GUEST'
set -eu
test "$(id -u)" = 1000
test -d /workspace/inputs
test ! -w /workspace/inputs
grep -qx smoke-token-123 /run/profiles/demo-auth/token
echo scratch-only > scratch.tmp
echo published > "$ARTIFACT_DIR/result.txt"
GUEST

request DELETE "environments/$run/profiles/demo-auth" >/dev/null
"$bin" stdio "$run" shell <<'GUEST'
set -eu
test ! -e /run/profiles/demo-auth/token
GUEST

printf '%s\n' '{"jsonrpc":"2.0","method":"tools/list","id":42}' |
  "$bin" stdio "$run" probe | jq -e '.id==42 and .result.tools==[]' >/dev/null

jq -nc --arg ep "$s3_url" --arg pfx "runs/$run" \
  '{outputUpload:{mode:"http_put",endpoint:$ep,objectPrefix:$pfx}}' |
  request POST "environments/$run/complete" -d @- > "$tmp/complete"
jq -e '.outcome=="succeeded" and (.artifacts | length == 1)' "$tmp/complete" >/dev/null
sha="$(jq -er '.artifacts[0].sha256' "$tmp/complete")"
key="$(jq -er '.artifacts[0].objectKey' "$tmp/complete")"
test ! -e "$tmp/s3/runs/$run/scratch.tmp"
run=""

# Run B: hydrate Run A's published S3 artifact by reference + sha256 into read-only /workspace/inputs.
run="run_${suffix}_b"
jq -nc --arg r "$run" --arg t "$tenant" --arg rev "rev_$suffix" \
  --arg sha "$sha" --arg url "$s3_url/$key" \
  --slurpfile package "$tmp/package" \
  '{runId:$r,tenantId:$t,userId:"test",revisionId:$rev,ttlSeconds:600,package:$package[0],
    inputs:[{artifactId:"art_demo",version:1,mountName:"prev/result.txt",sha256:$sha,downloadUrl:$url}]}' |
  request POST environments -d @- > "$tmp/lease"
jq -er .stdioToken "$tmp/lease" > "$AGENTCLUSTER_STDIO_TOKEN_FILE"
second="$(jq -er .instanceId "$tmp/lease")"
[[ "$second" != "$first" ]]
"$bin" stdio "$run" shell <<'GUEST'
set -eu
grep -qx published /workspace/inputs/prev/result.txt
GUEST
request POST "environments/$run/complete" -d '{}' >/dev/null
run=""
