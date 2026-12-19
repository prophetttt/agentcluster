import http.client
import json
import threading
import unittest
from agentcluster.server import make_server


class ClusterTest(unittest.TestCase):
    def start(self, role, **kwargs):
        server = make_server('127.0.0.1', 0, role, **kwargs)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        return server

    def setUp(self):
        self.a = self.start('worker', agent_id='a')
        self.b = self.start('worker', agent_id='b')
        self.gateway = self.start('gateway', agents={
            'a': f'http://127.0.0.1:{self.a.server_port}/v1',
            'b': f'http://127.0.0.1:{self.b.server_port}/v1'})

    def request(self, headers=None, stream=True):
        conn = http.client.HTTPConnection('127.0.0.1', self.gateway.server_port, timeout=3)
        self.addCleanup(conn.close)
        conn.request('POST', '/v1/chat/completions',
                     json.dumps({'model': 'mock', 'messages': [], 'stream': stream}),
                     {'Content-Type': 'application/json', **(headers or {})})
        return conn.getresponse()

    def test_round_robin_and_sse(self):
        for name in ['a', 'b', 'a']:
            response = self.request()
            self.assertEqual(response.status, 200)
            self.assertEqual(response.getheader('X-Agent-ID'), name)
            # Reading the first event must work before consuming the rest.
            first = response.readline()
            self.assertIn(b'Hello ', first)
            self.assertIn(b'data: [DONE]', response.read())

    def test_explicit_routing_and_unknown(self):
        response = self.request({'X-Agent-ID': 'b'})
        self.assertEqual(response.getheader('X-Agent-ID'), 'b')
        response.read()
        self.assertEqual(self.request({'X-Agent-ID': 'missing'}).status, 404)

    def test_non_streaming(self):
        response = self.request(stream=False)
        self.assertEqual(response.status, 200)
        self.assertEqual(json.loads(response.read())['choices'][0]['message']['content'], 'Hello from a')

    def test_unavailable_worker(self):
        # Reserve then close a local port, so refusal is immediate.
        import socket
        with socket.socket() as sock:
            sock.bind(('127.0.0.1', 0))
            port = sock.getsockname()[1]
        self.gateway.agents['a'] = f'http://127.0.0.1:{port}/v1'
        self.assertEqual(self.request({'X-Agent-ID': 'a'}).status, 502)

    def test_worker_forwards_provider_stream(self):
        # A mock worker acts as the upstream provider, exercising both proxy hops.
        self.a.upstream = f'http://127.0.0.1:{self.b.server_port}/v1'
        response = self.request({'X-Agent-ID': 'a'})
        self.assertIn(b'"content": "b"', response.read())

    def test_invalid_json(self):
        conn = http.client.HTTPConnection('127.0.0.1', self.gateway.server_port, timeout=3)
        self.addCleanup(conn.close)
        conn.request('POST', '/v1/chat/completions', b'bad')
        self.assertEqual(conn.getresponse().status, 400)


if __name__ == '__main__':
    unittest.main()
