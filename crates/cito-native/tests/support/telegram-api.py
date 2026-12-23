# purpose: provide a loopback-only Bot API for the persistent channel contract test.
# usage: python3 telegram-api.py; prints the ephemeral port on stdout.
# effects: appends sent messages to temporary HOME/api-sends.jsonl.
# requires: Python 3 and a cleanroom HOME.
import http.server
import json
import os
import pathlib
import socketserver
import threading

sent = []
polls = 0
attempts = {}
HOME = pathlib.Path(os.environ['HOME'])

class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass
    def do_POST(self):
        global polls
        body = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        method = self.path.split('/')[-1]
        with (pathlib.Path(os.environ['HOME']) / 'api-methods.jsonl').open('a') as log:
            log.write(json.dumps(method) + '\n')
        token = self.path.split('/')[1]
        if method == 'getUpdates' and (
            token == 'botpoll401'
            or (token == 'botpoll409' and (pathlib.Path(os.environ['HOME']) / 'poll-conflict').exists())
        ):
            status = int(token[-3:])
            data = json.dumps(dict(ok=False, description='Polling rejected by fixture', error_code=status)).encode()
            self.send_response(status)
            self.send_header('Content-Length', str(len(data)))
            self.end_headers()
            self.wfile.write(data)
            return
        result = True
        rejection = None
        approval = token in ('botapprovals:test', 'botreplacement:test')
        if approval and method in ('sendMessage', 'editMessageText') and (HOME / ('reject-' + method)).exists():
            rejection = 'Unavailable: ' + self.path
        elif method == 'getMe':
            if token == 'botverify-once:fixture-secret':
                attempts[token] = attempts.get(token, 0) + 1
                if attempts[token] == 1:
                    data = json.dumps(dict(ok=False, error_code=503, description=f'Could not reach {self.path}')).encode()
                    self.send_response(503)
                    self.send_header('Content-Length', str(len(data)))
                    self.end_headers()
                    self.wfile.write(data)
                    return
            result = dict(username='example_bot')
        elif method == 'sendMessage':
            chat = str(body['chat_id'])
            if chat in ('bare-400', 'bare-408'):
                self.send_response(int(chat[-3:]))
                self.send_header('Content-Length', '0')
                self.end_headers()
                return
            if chat == 'stall':
                threading.Event().wait(3)
            attempts[chat] = attempts.get(chat, 0) + 1
            # Exercise immediate chunk resume without the separate 429 cooldown.
            status = int(chat.split(':')[1]) if chat.startswith('status:') else (408 if chat == 'partial' and attempts[chat] == 2 else None)
            # Reject one POST after a chosen number of confirmed parts.
            if chat.startswith('reject-once:'):
                _, code, *prefix = chat.split(':')
                if attempts[chat] == 1 + (int(prefix[0]) if prefix else 1):
                    status = int(code)
            if status:
                delay = 0 if chat.startswith('reject-once:') else 7
                data = json.dumps(dict(ok=False, description='Rejected by fixture', error_code=status, parameters={'retry_after': delay} if status == 429 else {})).encode()
                self.send_response(status)
                self.send_header('Content-Length', str(len(data)))
                self.end_headers()
                self.wfile.write(data)
                return
            if chat == 'uncertain':
                self.close_connection = True
                self.connection.shutdown(2)
                return
            sent.append(body)
            with (pathlib.Path(os.environ['HOME']) / 'api-sends.jsonl').open('a') as log:
                log.write(json.dumps(body) + '\n')
            result = dict(message_id=100 + len(sent))
        elif method == 'answerCallbackQuery':
            if body['callback_query_id'] == 'stale-query':
                rejection = 'Bad Request: query is too old'
        elif method == 'editMessageText':
            preedited = HOME / 'api-preedited-message'
            if preedited.exists() and preedited.read_text() == str(body['message_id']):
                rejection = 'Bad Request: message is not modified: content is unchanged'
            result = dict(message_id=body['message_id'])
        elif method == 'getUpdates':
            polls += 1
            with (pathlib.Path(os.environ['HOME']) / 'api-polls.jsonl').open('a') as log:
                log.write(json.dumps(dict(path=self.path, **body)) + '\n')
            if approval:
                # Deliberately replay the supplied page, including IDs below offset.
                # The plugin, not the fixture, must fence already accepted updates.
                threading.Event().wait(0.05)
                result = json.loads((HOME / 'api-updates.json').read_text())
            elif polls == 1:
                result = [dict(update_id=12, message=dict(chat=dict(id=9, type='private'), **{'from': dict(id=9)}, text='/start cito-abcdefghij')),dict(update_id=15,message=dict(chat=dict(id=9,type='private'),**{'from':dict(id=9)},text='ship',reply_to_message=dict(message_id=101)))]
            else:
                threading.Event().wait(0.5)
                result = []
        status = 503 if rejection and rejection.startswith('Unavailable:') else 400 if rejection else 200
        if approval and method in ('sendMessage', 'answerCallbackQuery', 'editMessageText'):
            with (HOME / 'api-approval-calls.jsonl').open('a') as log:
                log.write(json.dumps(dict(method=method, body=body, result=result, status=status)) + '\n')
        data = json.dumps(dict(ok=False, error_code=status, description=rejection) if rejection else dict(ok=True, result=result)).encode()
        self.send_response(status)
        self.send_header('Content-Length', str(len(data)))
        self.end_headers()
        try:
            self.wfile.write(data)
        except OSError:
            pass
# A loopback fixture must not perform HTTPServer's reverse-DNS lookup at bind time.
class Server(socketserver.ThreadingTCPServer):
    daemon_threads = True
server = Server(('127.0.0.1',0),Handler)
print(json.dumps(dict(port=server.server_address[1])), flush=True)
server.serve_forever()
