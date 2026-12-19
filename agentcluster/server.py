"""Small streaming gateway and container worker; Python standard library only."""
import argparse
import http.client
import itertools
import json
import os
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import urlsplit

MAX_BODY = 4 * 1024 * 1024


class Handler(BaseHTTPRequestHandler):
    def reply(self, status, value):
        data = json.dumps(value).encode()
        self.send_response(status)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        if self.path == '/healthz':
            self.reply(200, {'status': 'ok', 'role': self.server.role})
        elif self.path == '/agents' and self.server.role == 'gateway':
            self.reply(200, {'agents': list(self.server.agents)})
        else:
            self.reply(404, {'error': 'not found'})

    def do_POST(self):
        if self.path != '/v1/chat/completions':
            return self.reply(404, {'error': 'not found'})
        if self.headers.get('Transfer-Encoding'):
            return self.reply(400, {'error': 'Content-Length required'})
        try:
            size = int(self.headers.get('Content-Length', '-1'))
            if not 0 < size <= MAX_BODY:
                return self.reply(413, {'error': 'body must be 1..4194304 bytes'})
            self.connection.settimeout(60)
            body = self.rfile.read(size)
            payload = json.loads(body)
            if not isinstance(payload, dict):
                raise ValueError('expected JSON object')
        except (ValueError, OSError):
            return self.reply(400, {'error': 'invalid request body'})
        if self.server.role == 'gateway':
            name = self.headers.get('X-Agent-ID')
            with self.server.route_lock:
                if name is None:
                    name = next(self.server.rotation)
            if name not in self.server.agents:
                return self.reply(404, {'error': 'unknown agent'})
            target = self.server.agents[name]
        else:
            name = self.server.agent_id
            target = self.server.upstream
            if not target:
                if not payload.get('stream'):
                    return self.reply(200, {'id': 'mock', 'object': 'chat.completion',
                        'choices': [{'index': 0, 'message': {'role': 'assistant',
                        'content': f'Hello from {name}'}, 'finish_reason': 'stop'}]})
                self.send_response(200)
                self.send_header('Content-Type', 'text/event-stream')
                self.send_header('X-Agent-ID', name)
                self.end_headers()
                try:
                    for token in ['Hello ', 'from ', name]:
                        chunk = {'id': 'mock', 'object': 'chat.completion.chunk',
                                 'choices': [{'index': 0, 'delta': {'content': token},
                                              'finish_reason': None}]}
                        self.wfile.write(('data: ' + json.dumps(chunk) + '\n\n').encode())
                        self.wfile.flush()
                        time.sleep(0.03)
                    self.wfile.write(b'data: [DONE]\n\n')
                    self.wfile.flush()
                except (BrokenPipeError, ConnectionResetError):
                    pass
                return
        url = urlsplit(target)
        connection_type = http.client.HTTPSConnection if url.scheme == 'https' else http.client.HTTPConnection
        conn = connection_type(url.hostname, url.port, timeout=120)
        started = False
        try:
            headers = {'Content-Type': 'application/json', 'Accept': 'text/event-stream',
                       'Accept-Encoding': 'identity'}
            # Credentials belong to the worker, never to incoming client headers.
            if self.server.role == 'worker' and self.server.api_key:
                headers['Authorization'] = 'Bearer ' + self.server.api_key
            conn.request('POST', url.path.rstrip('/') + '/chat/completions', body, headers)
            response = conn.getresponse()
            self.send_response(response.status)
            self.send_header('Content-Type', response.getheader('Content-Type', 'application/json'))
            self.send_header('Cache-Control', 'no-cache')
            self.send_header('X-Accel-Buffering', 'no')
            self.send_header('X-Agent-ID', name)
            self.end_headers()
            started = True
            while data := response.read1(65536):
                self.wfile.write(data)
                self.wfile.flush()
        except (OSError, http.client.HTTPException):
            # Never replay a partially delivered generation or append JSON to SSE.
            if not started:
                self.reply(502, {'error': 'upstream unavailable', 'agent': name})
        finally:
            conn.close()


def make_server(host, port, role, agents=None, agent_id='agent-1', upstream='', api_key=''):
    server = ThreadingHTTPServer((host, port), Handler)
    server.daemon_threads = True
    server.role = role
    server.agents = agents or {}
    server.rotation = itertools.cycle(server.agents)
    server.route_lock = threading.Lock()
    server.agent_id = agent_id
    server.upstream = upstream
    server.api_key = api_key
    if role == 'gateway' and not server.agents:
        server.server_close()
        raise ValueError('gateway requires at least one agent')
    for target in [*server.agents.values(), *([upstream] if upstream else [])]:
        parsed = urlsplit(target)
        if parsed.scheme not in ('http', 'https') or not parsed.hostname or parsed.query or parsed.fragment or parsed.username:
            server.server_close()
            raise ValueError('target must be an http(s) base URL without credentials/query/fragment')
    return server


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('role', choices=['gateway', 'worker'])
    parser.add_argument('--host', default='127.0.0.1')
    parser.add_argument('--port', type=int, default=8080)
    args = parser.parse_args()
    server = make_server(args.host, args.port, args.role,
        agents=json.loads(os.environ.get('AGENTCLUSTER_AGENTS', '{}')),
        agent_id=os.environ.get('AGENT_ID', 'agent-1'),
        upstream=os.environ.get('LLM_BASE_URL', ''), api_key=os.environ.get('LLM_API_KEY', ''))
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()


if __name__ == '__main__':
    main()
