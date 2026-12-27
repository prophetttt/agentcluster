"""Loopback Scheduler/Trigger double for a single NixOS smoke tenant."""

import json
import sys
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path


class Receiver(BaseHTTPRequestHandler):
    def do_POST(self):
        self.connection.settimeout(5)
        try:
            length = int(self.headers.get("Content-Length", "0"))
            if not 0 < length <= 512 * 1024:
                return self.send_error(413)
            event = json.loads(self.rfile.read(length))
            if event["tenantId"] != tenant:
                # Never acknowledge another tenant's deliveries.
                return self.send_error(503)
            if not event["eventId"] or not event["nodeId"]:
                return self.send_error(400)
            if self.headers.get("X-Agentcluster-Node-Id") != event["nodeId"]:
                return self.send_error(400)
            if self.path == "/internal/v1/run-events":
                key = ("run", event["runId"])
            elif self.path == "/internal/v1/listener-events":
                key = ("listener", event["listenerId"], event["sourceEventId"])
            else:
                return self.send_error(404)
        except (KeyError, ValueError, TypeError):
            return self.send_error(400)

        with (directory / "events").open("a") as stream:
            print(json.dumps(event), file=stream)
        if key in seen:
            self.send_response(202)
        else:
            seen.add(key)
            self.send_response(503)
            self.send_header("Retry-After", "2")
        self.send_header("Content-Length", "0")
        self.end_headers()


if __name__ == "__main__":
    tenant, scratch = sys.argv[1:]
    directory = Path(scratch)
    seen = set()
    with HTTPServer(("127.0.0.1", 18787), Receiver) as server:
        (directory / "events").touch()
        (directory / "ready").touch()
        server.serve_forever()
