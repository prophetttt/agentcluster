"""Launch a trusted local runtime with a temporary instance credential."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import urllib.request

if len(sys.argv) < 3:
    sys.exit("usage: python3 scripts/run-agent.py scope.json COMMAND [ARGS...]")

endpoint = "http://127.0.0.1:8080/api/v1/agent-credentials"
admin = os.environ.pop("AGENTCLUSTER_ADMIN_TOKEN")
opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))


def control(url, method, data=None):
    request = urllib.request.Request(url, method=method, data=data, headers={
        "Authorization": "Bearer " + admin, "Content-Type": "application/json",
    })
    with opener.open(request, timeout=10) as response:
        return response.read()


with tempfile.TemporaryDirectory() as directory:
    path = Path(directory) / "gateway-token"
    issued = json.loads(control("http://127.0.0.1:8080/api/v1/runs", "POST", Path(sys.argv[1]).read_bytes()))
    try:
        with open(os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600), "w") as token:
            token.write(issued["token"])
        environment = {"AGENT_INSTANCE_ID": issued["instanceId"], "AGENT_RUN_ID": issued["runId"], "PATH": os.environ["PATH"], "GATEWAY_TOKEN_FILE": str(path)}
        try:
            sys.exit(subprocess.call(sys.argv[2:], env=environment,
                                     timeout=max(0, issued["expiresAt"] - time.time())))
        except subprocess.TimeoutExpired:
            sys.exit("Run credential expired")
    finally:
        control(f"{endpoint}/{issued['id']}", "DELETE")
