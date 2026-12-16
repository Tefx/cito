# purpose: Gate real loopback Hub inventory responses by identity, credential, and binding state.
# usage: python3 inventory-proxy.py LISTEN_PORT HUB_PORT
# effects: Loopback HTTP only; Fixture owns and reaps the process.
# requires: Python standard library and the sandbox Hub.
import http.server, json, socketserver, sys, threading, urllib.error, urllib.request
lock = threading.Lock()
gates = []
pending = {}
completed = []
class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args): pass
    def reply(self, body, status=200):
        self.send_response(status)
        self.send_header('Content-Length', str(len(body)))
        self.end_headers()
        try: self.wfile.write(body)
        except (BrokenPipeError, ConnectionResetError): pass
    def do_GET(self):
        if self.path == '/v1/events' and any(spec['name'] == 'events' for spec in gates):
            request = urllib.request.Request('http://127.0.0.1:' + sys.argv[2] + self.path,
                headers={'X-Cito-User': self.headers['X-Cito-User']})
            with urllib.request.urlopen(request, timeout=15) as response:
                self.send_response(200)
                self.send_header('Content-Type', 'text/event-stream')
                self.end_headers()
                for line in response:
                    if line.startswith(b'data:'):
                        with lock: gate = pending.setdefault('events', threading.Event())
                        if not gate.wait(12): return
                    self.wfile.write(line)
            return
        with lock:
            if self.path.startswith('/release/'):
                pending[self.path.rsplit('/', 1)[1]].set()
            body = json.dumps({'waiting': [name for name, gate in pending.items() if not gate.is_set()],
                'started': list(pending), 'completed': completed}).encode()
        self.reply(body)
    def do_POST(self):
        body = self.rfile.read(int(self.headers['Content-Length']))
        if self.path == '/gate':
            with lock: gates.append(json.loads(body))
            self.reply(b'{}')
            return
        request = urllib.request.Request('http://127.0.0.1:' + sys.argv[2] + '/v1/rpc', data=body,
            headers={k: v for k, v in self.headers.items() if k.lower() in ('authorization', 'x-cito-user', 'content-type')})
        try:
            with urllib.request.urlopen(request, timeout=2) as response: result = response.read()
        except urllib.error.HTTPError as error:
            with error: self.reply(error.read(), error.code)
            return
        gate = None
        name = None
        if json.loads(body)['op'] == 'human_channels_list':
            channels = json.loads(result)['result']['channels']
            with lock:
                for spec in gates:
                    if (spec['name'] != 'events' and spec['name'] not in pending and
                        ('user' not in spec or spec['user'] == self.headers.get('X-Cito-User')) and
                        ('token' not in spec or 'Bearer ' + spec['token'] == self.headers.get('Authorization')) and
                        ('configured' not in spec or spec['configured'] == channels[0]['configured'])):
                        name = spec['name']
                        gate = pending[name] = threading.Event()
                        break
            if gate and not gate.wait(10): return
            if gate and spec.get('fail'):
                self.reply(b'{"ok":false,"error":{"message":"Inventory unavailable"}}', 400)
                return
        self.reply(result)
        if gate:
            with lock: completed.append(name)
socketserver.ThreadingTCPServer.allow_reuse_address = True
server = socketserver.ThreadingTCPServer(('127.0.0.1', int(sys.argv[1])), Handler)
print(json.dumps({'op': 'ready'}), flush=True)
server.serve_forever()
