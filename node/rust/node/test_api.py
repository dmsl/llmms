"""The HTTP API: answers, conversations (against Skippy's server), errors, cancelling."""
import json, os, re, signal, socket, subprocess, sys, time, urllib.error, urllib.request
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
exec((Path(__file__).parent / 'test_lookup.py').read_text().split('shutil.rmtree(RUN')[0])
zoo = (Path(__file__).parent / 'test_zoo.py').read_text()
OUT = D / 'zoo-test'
ENGINE = D / 'vendor/runtime/meshllm-native-runtime-linux-x86_64-cpu'
PORT = 18777
S = 'models-small'
RUN.mkdir(parents=True, exist_ok=True)

def http(path, body=None, headers=None, port=PORT, raw=None, timeout=300):
    data = raw if raw is not None else (None if body is None else json.dumps(body).encode())
    request = urllib.request.Request(f'http://127.0.0.1:{port}{path}', data=data,
                                     headers=headers if headers is not None else {'Content-Type': 'application/json'})
    try:
        with urllib.request.urlopen(request, timeout=timeout) as r:
            text = r.read().decode()
            return r.status, json.loads(text) if text.startswith('{') else text
    except urllib.error.HTTPError as e:
        text = e.read().decode()
        return e.code, json.loads(text) if text.startswith('{') else text

def chat(messages, **kw):
    if isinstance(messages, str):
        messages = [{'role': 'user', 'content': messages}]
    return http('/v1/chat/completions', dict({'messages': messages}, **kw))

def abandon(seconds, **body):
    """Send a request and hang up after a while, as a user pressing Ctrl-C would."""
    data = json.dumps(body).encode()
    s = socket.create_connection(('127.0.0.1', PORT))
    s.sendall(f'POST /v1/chat/completions HTTP/1.1\r\nHost: 127.0.0.1:{PORT}\r\nContent-Type: application/json\r\n'
              f'Content-Length: {len(data)}\r\n\r\n'.encode() + data)
    time.sleep(seconds)
    s.close()

CONVERSATION = [{'role': 'system', 'content': 'You are a short and precise assistant.'},
                {'role': 'user', 'content': 'My name is Maria and I live in Limassol.'},
                {'role': 'assistant', 'content': 'Nice to meet you, Maria.'},
                {'role': 'user', 'content': 'Which city do I live in?'}]

api = ['--select', str(D / 'select'), '--api', f'127.0.0.1:{PORT}']
with Net([(900, 'models'), (900, 'models')], asker_args=api) as net:
    time.sleep(1)
    check('health', http('/health')[0] == 200)
    code, status = http('/status')
    check('status', code == 200 and status['held'] == [], status)
    code, models = http('/v1/models')
    check('the offered models are listed, after Auto', code == 200 and len(models['data']) == 3 and models['data'][0]['id'] == 'auto', models)
    code, r = chat('What is 17 multiplied by 23? Answer with the number.', max_tokens=20)
    check('a question with no model: Select picks one', code == 200 and r['llmms']['selection']['ranked'][0]['model'] == r['model']
          and '391' in r['choices'][0]['message']['content'], r)
    check('usage and finish reason are reported', r['usage']['prompt_tokens'] > 0 and r['usage']['completion_tokens'] > 0
          and r['choices'][0]['finish_reason'] == 'stop', (r['usage'], r['choices'][0]['finish_reason']))
    code, r = chat('Write a long story.', model=SMALL, max_tokens=3)
    check('the word limit is respected', code == 200 and r['usage']['completion_tokens'] == 3
          and r['choices'][0]['finish_reason'] == 'length', r)
    code, r = chat(CONVERSATION, model=SMALL, max_tokens=24)
    mine = (r['usage']['prompt_tokens'], r['choices'][0]['message']['content']) if code == 200 else None
    # The same conversation through Skippy's own server.
    log = OUT / 'referee-api.log'
    env = dict(os.environ, HOME=str(D / 'home'), HF_HOME=str(D / 'hf'), LD_LIBRARY_PATH=str(D / 'vendor/syslib/usr/lib/x86_64-linux-gnu'))
    ref = subprocess.Popen([str(D / 'build/target/release/skippy'), 'serve', '--runtime-bundle', str(ENGINE), '--model-path',
                            str((D / 'models/SmolLM2-135M-Instruct-Q8_0.gguf').resolve()), '--model-id', 'ref', '--ctx-size', '1024',
                            '--bind-addr', '127.0.0.1:18999', '--threads', '4'], stdout=open(log, 'w'), stderr=subprocess.STDOUT, env=env)
    try:
        while '"type":"ready"' not in log.read_text(errors='replace'):
            assert ref.poll() is None
            time.sleep(.2)
        code2, t = http('/v1/chat/completions', {'model': 'ref', 'messages': CONVERSATION, 'temperature': 0, 'max_tokens': 24}, port=18999)
        theirs = (t['usage']['prompt_tokens'], t['choices'][0]['message']['content'])
    finally:
        ref.kill(); ref.wait()
    check('a conversation with system and earlier turns matches Skippy\'s server',
          mine is not None and mine[0] == theirs[0] and mine[1].strip() == theirs[1].strip(), (mine, theirs))
    print(f'      {mine}')

    for label, expect, call in [
            ('no messages', 400, lambda: chat([], model=SMALL)),
            ('an unknown role', 400, lambda: chat([{'role': 'robot', 'content': 'hi'}], model=SMALL)),
            ('no user message', 400, lambda: chat([{'role': 'system', 'content': 'hi'}], model=SMALL)),
            ('broken JSON', 400, lambda: http('/v1/chat/completions', raw=b'{"messages": [')),
            ('not sent as JSON', 400, lambda: http('/v1/chat/completions', raw=b'{}', headers={'Content-Type': 'text/plain'})),
            ('a too long conversation', 400, lambda: chat('word ' * 9000, model=SMALL)),  # the model holds 8192 tokens
            ('an absurd word limit', 400, lambda: chat('hi', model=SMALL, max_tokens=10 ** 18)),
            ('an unknown model', 502, lambda: chat('hi', model='nothing')),
            ('a question no model qualifies for', 502, lambda: chat('Name three planets in our solar system.')),
            ('an unknown path', 404, lambda: http('/v1/nothing')),
            ('a web page using another host name', 403, lambda: http('/status', headers={'Host': 'evil.example:18777'})),
    ]:
        code, r = call()
        check(f'{label}: {expect}', code == expect, (code, str(r)[:200]))

    with ThreadPoolExecutor(20) as pool:
        results = list(pool.map(lambda i: chat('Name a colour.', model=SMALL, max_tokens=8), range(20)))
    check('20 requests at once', all(c == 200 for c, _ in results)
          and len({x['choices'][0]['message']['content'] for _, x in results}) == 1, results[:2])

    # Hang up in the middle of a long answer (the asker holds nothing: the writer is another peer).
    long = [{'role': 'user', 'content': 'Write a very long story about the sea.'}]
    chat(long, model=SMALL, max_tokens=4)
    abandon(1.0, model=SMALL, messages=long, max_tokens=900)
    t = time.time()
    code, r = chat('hi', model=SMALL, max_tokens=4)
    check('after a hang-up the writing peer stops and is free', code == 200 and time.time() - t < 1.5, f'waited {time.time() - t:.1f} s')
    print(f'      next request took {time.time() - t:.2f} s (the abandoned one would have run about 8 s more)')
    check('nodes still running', all(p.poll() is None for _, p in net.procs))

# The same when the asked node is the one that writes.
one = subprocess.Popen([BIN, 'serve', '--models', str(D / S), '--memory-mb', '600', '--api', f'127.0.0.1:{PORT}'],
                       stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
try:
    one.stdout.readline(); line = one.stdout.readline()
    check('a single node with no network key works on this machine', line.startswith('API http://127.0.0.1'), line)
    long = [{'role': 'user', 'content': 'Write a very long story about the sea.'}]
    code, r = chat('hi', model=SMALL, max_tokens=4)
    check('single node answers', code == 200, r)
    abandon(1.0, model=SMALL, messages=long, max_tokens=900)
    t = time.time()
    code, r = chat('hi', model=SMALL, max_tokens=4)
    check('hang-up on the writing node itself frees it', code == 200 and time.time() - t < 1.5, f'waited {time.time() - t:.1f} s')
    code, r = chat('hi')
    check('auto without --select says what is missing', code == 502 and '--select' in r['error']['message'], r)
finally:
    one.kill(); one.wait()
r = subprocess.run([BIN, 'serve', '--api', '0.0.0.0:18778'], capture_output=True, text=True, timeout=60)
check('the API refuses to listen beyond this machine', r.returncode != 0 and 'only listens on this machine' in r.stderr, r.stderr[-200:])
left = subprocess.run(['pgrep', '-c', '-f', '[l]lmms-node serve'], capture_output=True, text=True).stdout.strip()
check('no node left running', left == '0', left)
print('failed:', failed or 'none')
