{ pkgs, ... }:
{
  schemaVersion = 1;
  metadata = { name = "smoke-listener"; version = "1.0.0"; };
  engine = { type = "test"; package = pkgs.hello; executable = "hello"; };
  listeners.inbox = {
    package = pkgs.python3;
    executable = "python3";
    events = [ "mail.received.v1" ];
    restartSec = 10;
    args = [
      "-c"
      ''
        import http.client, json, os, signal, socket
        from pathlib import Path

        env = os.environ
        assert os.getuid() != 0
        assert Path(env["AGENTCLUSTER_SOURCE_CREDENTIAL_FILE"]).read_text() == "fixture-secret"
        event = {
            "type": "mail.received.v1",
            "sourceEventId": "msg_42",
            "occurredAt": "2026-01-01T00:00:00Z",
            "cursor": "msg_42",
            "payload": {"previous": env["AGENTCLUSTER_RESUME_CURSOR"]},
        }
        conn = http.client.HTTPConnection("localhost")
        conn.sock = socket.socket(socket.AF_UNIX)
        conn.sock.settimeout(10)
        conn.sock.connect(env["AGENTCLUSTER_LISTENER_SOCKET"])
        conn.request("POST", "/v1/events", json.dumps(event), {"Content-Type": "application/json"})
        response = conn.getresponse()
        assert response.status in (200, 202)
        assert json.load(response)["eventId"]
        conn.close()
        signal.pause()
      ''
    ];
  };
}
