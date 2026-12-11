"""A small stand-in for Hugging Face, so that failures can be made on purpose.
It serves one real model file (test-hub/) under several repository names."""
import hashlib, json, re, threading, time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlsplit

FILE = Path('/data/ade3-cache/llmms-node/test-hub/SmolLM2-135M-Instruct-Q4_K_M.gguf')
NAME = FILE.name
DATA = FILE.read_bytes()
SHA = hashlib.sha256(DATA).hexdigest()
JUNK = b'GGUF' + bytes(3 << 20)                  # looks like a model, is none
REPOS = ('good/SmolLM2-135M-Instruct-GGUF', 'broken/SmolLM2-135M-Instruct-GGUF', 'damaged/SmolLM2-135M-Instruct-GGUF',
         'slow/SmolLM2-135M-Instruct-GGUF', 'huge/SmolLM2-135M-Instruct-GGUF', 'junk/Nonsense-GGUF',
         'gated/Secret-GGUF', 'tuned/Pirate-Talker-GGUF', 'seeing/SmolLM2-135M-Instruct-GGUF')
ranges = []                                      # (repository, first byte asked for)
asked_about = []                                 # repositories whose file list was read
# The test models, listed (not served) under the repositories they really come from.
LISTED = {}
for path in Path('/data/ade3-cache/llmms-node/models').glob('*.gguf'):
    LISTED[f'bartowski/{path.stem.removesuffix("-Q8_0")}-GGUF'] = (path.name, path.stat().st_size,
                                                                   hashlib.sha256(path.read_bytes()).hexdigest())
dropped = set()


class Hub(BaseHTTPRequestHandler):
    protocol_version = 'HTTP/1.1'

    def log_message(self, *args):
        pass

    def reply(self, status, body, headers=()):
        self.send_response(status)
        for name, value in headers:
            self.send_header(name, value)
        self.send_header('Content-Length', str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        url = urlsplit(self.path)
        if url.path == '/api/models':
            words = parse_qs(url.query).get('search', [''])[0].lower()
            found = [{'id': r, 'downloads': 1000 - i} for i, r in enumerate(REPOS) if words in r.lower()]
            return self.reply(200, json.dumps(found).encode())
        if url.path.startswith('/api/models/'):
            repo = url.path[len('/api/models/'):]
            asked_about.append(repo)
            if repo in LISTED:
                name, size, sha = LISTED[repo]
                base = 'HuggingFaceTB/' + repo.split('/')[1].removesuffix('-GGUF')
                return self.reply(200, json.dumps({'id': repo, 'tags': ['gguf', f'base_model:{base}'], 'gated': False,
                                  'siblings': [{'rfilename': name, 'size': size, 'lfs': {'sha256': sha}}]}).encode())
            if repo not in REPOS:
                return self.reply(404, b'{}')
            owner = repo.split('/')[0]
            data = JUNK if owner == 'junk' else DATA
            name = 'Nonsense.gguf' if owner == 'junk' else f'Pirate-{NAME}' if owner == 'tuned' else NAME
            size = 10 ** 15 if owner == 'huge' else len(data)
            files = [{'rfilename': name, 'size': size, 'lfs': {'sha256': hashlib.sha256(data).hexdigest()}}]
            # names that must never be offered
            for bad in ('../escape.gguf', 'sub/dir.gguf', '.hidden.gguf', 'x-00001-of-00002.gguf', 'a b.gguf'):
                files.append({'rfilename': bad, 'size': 10, 'lfs': {'sha256': '0' * 64}})
            files.append({'rfilename': 'no-checksum.gguf', 'size': 10})
            if owner == 'seeing':             # a model that reads pictures has a second file
                files.append({'rfilename': 'mmproj-seeing.gguf', 'size': size, 'lfs': {'sha256': SHA}})
            base = 'HuggingFaceTB/SmolLM2-135M-Instruct'
            tags = ['gguf', 'license:apache-2.0', f'base_model:{base}', f'base_model:quantized:{base}']
            if owner == 'tuned':
                tags = ['gguf', f'base_model:finetune:{base}']
            return self.reply(200, json.dumps({'id': repo, 'tags': tags, 'gated': 'manual' if owner == 'gated' else False,
                                               'siblings': files}).encode())
        m = re.match(r'^/([^/]+/[^/]+)/resolve/main/([^/]+)$', url.path)
        if not m or m[1] not in REPOS:
            return self.reply(404, b'')
        owner = m[1].split('/')[0]
        data = JUNK if owner == 'junk' else DATA
        asked = re.match(r'bytes=(\d+)-(\d+)', self.headers.get('Range', ''))
        first, last = (int(asked[1]), min(int(asked[2]), len(data) - 1)) if asked else (0, len(data) - 1)
        ranges.append((m[1], first))
        body = data[first:last + 1]
        if owner == 'damaged' and first == 0:
            body = bytes([body[0] ^ 1]) + body[1:]
        self.send_response(206 if asked else 200)
        self.send_header('Content-Length', str(len(body)))
        self.end_headers()
        if owner == 'broken' and first > 0 and m[1] not in dropped:
            dropped.add(m[1])                    # the line breaks in the second piece, once
            self.wfile.write(body[:len(body) // 2])
            self.close_connection = True
            return
        try:
            if owner == 'slow':
                for at in range(0, len(body), 1 << 20):
                    self.wfile.write(body[at:at + (1 << 20)])
                    time.sleep(0.12)
            else:
                self.wfile.write(body)
        except OSError:
            self.close_connection = True


class Server(ThreadingHTTPServer):
    def handle_error(self, *args):
        pass                                     # a client that stops mid-file is expected


def start(port=0):
    server = Server(('127.0.0.1', port), Hub)
    server.daemon_threads = True
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return f'http://127.0.0.1:{server.server_address[1]}'
