"""The full chat through engine models: tools, pictures, thinking, token counts, model
information, and who may send tool calls. A stand-in for Ollama; two real nodes."""
import json, os, queue, subprocess, threading, time, urllib.error, urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

D = Path('/data/ade3-cache/llmms-node')
NODE = D / 'build/target-node/release/llmms-node'
engine = D / 'vendor/runtime/meshllm-native-runtime-linux-x86_64-cpu/lib'
env = dict(os.environ, LLMMS_ENGINE=str(engine), LD_LIBRARY_PATH=f'{engine}:{D}/vendor/syslib/usr/lib/x86_64-linux-gnu')
NAMES = json.loads((D / 'rust/node/engine-names.json').read_text())
failed = 0

def check(label, good, detail=''):
    global failed
    failed += not good
    print(f"{'ok  ' if good else 'FAIL'} {label}" + ('' if good else f'  {str(detail)[:600]}'), flush=True)

TOOLS, EYES, THINKS, UNNAMED = 'llama3.2:1b', 'llama3.2-vision:11b', 'qwen3:1.7b', 'mystery:4b'
CAN = {TOOLS: ['completion', 'tools'], EYES: ['completion', 'vision'],
       THINKS: ['completion', 'tools', 'thinking'], UNNAMED: ['completion']}
NAMES.update({EYES: NAMES.get(EYES, 'meta-llama/Llama-3.2-11B-Vision-Instruct'),
              THINKS: NAMES.get(THINKS, 'Qwen/Qwen3-1.7B'), TOOLS: NAMES.get(TOOLS, 'meta-llama/Llama-3.2-1B-Instruct')})
asked = []  # every request the stand-in engine received

class Ollama(BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def send(self, value):
        data = json.dumps(value).encode()
        self.send_response(200)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        if self.path == '/v1/models':
            self.send({'data': [{'id': m} for m in CAN]})
        else:
            self.send({'models': [{'name': TOOLS, 'context_length': 8192}]})

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        if self.path == '/api/show':
            return self.send({'capabilities': CAN[body['model']], 'model_info': {'x.context_length': 131072}, 'parameters': ''})
        asked.append(body)
        self.send_response(200)
        self.send_header('Content-Type', 'text/event-stream')
        self.end_headers()

        def event(delta, finish=None):
            self.wfile.write(f'data: {json.dumps({"choices": [{"index": 0, "delta": delta, "finish_reason": finish}]})}\n\n'.encode())
            self.wfile.flush()
        last = body['messages'][-1]
        if body.get('tools') and last['role'] != 'tool':
            event({'tool_calls': [{'index': 0, 'id': 'c1', 'type': 'function', 'function': {'name': 'lookup', 'arguments': '{"q":'}}]})
            event({'tool_calls': [{'index': 0, 'function': {'arguments': '"x"}'}}]})
            event({}, 'tool_calls')
        else:
            if 'qwen3' in body['model'] and body.get('reasoning_effort') != 'none':
                event({'reasoning': 'let me think'})
            said = f"tool said {last['content']}" if last['role'] == 'tool' else f"I am {body['model']}"
            for word in said.split(' '):
                event({'content': word + ' '})
                time.sleep(0.05)
            event({}, 'stop')
        self.wfile.write(b'data: {"choices": [], "usage": {"prompt_tokens": 37, "completion_tokens": 5}}\n\ndata: [DONE]\n\n')

fake = ThreadingHTTPServer(('127.0.0.1', 0), Ollama)
threading.Thread(target=fake.serve_forever, daemon=True).start()
ENGINE = f'http://127.0.0.1:{fake.server_port}'
run = D / 'zoo-test'
run.mkdir(exist_ok=True)
(run / 'chat-names.json').write_text(json.dumps(NAMES))
nodes = []

def start(port, *extra):
    p = subprocess.Popen([str(NODE), 'serve', '--public', '--select', str(D / 'select'), '--api', f'127.0.0.1:{port}', *extra],
                         env=env, stdout=subprocess.PIPE, stderr=open(run / f'test_chat-{port}.log', 'w'), text=True)
    nodes.append(p)
    lines = queue.Queue()
    threading.Thread(target=lambda: [lines.put(l) for l in p.stdout], daemon=True).start()
    address = None
    while True:
        line = lines.get(timeout=60)
        if line.startswith('LISTENING '):
            address = line.split()[1]
        if line.startswith('API '):
            return address

def http(port, path, body=None):
    request = urllib.request.Request(f'http://127.0.0.1:{port}{path}', headers={'Content-Type': 'application/json'},
                                     data=None if body is None else json.dumps(body).encode())
    try:
        with urllib.request.urlopen(request, timeout=90) as r:
            text = r.read().decode()
            return r.status, json.loads(text) if text.startswith('{') else text
    except urllib.error.HTTPError as e:
        return e.code, json.loads(e.read().decode())

def chat(port, content, **kw):
    messages = content if isinstance(content, list) and content and 'role' in content[0] else [{'role': 'user', 'content': content}]
    return http(port, '/v1/chat/completions', dict({'messages': messages}, **kw))

def events(text):
    return [json.loads(l[5:]) for l in text.splitlines() if l.startswith('data:') and '[DONE]' not in l]

TOOL = [{'type': 'function', 'function': {'name': 'lookup', 'description': 'look', 'parameters': {'type': 'object'}}}]
PICTURE = [{'type': 'text', 'text': 'What is 17 multiplied by 23?'},
           {'type': 'image_url', 'image_url': {'url': 'data:image/png;base64,' + 'A' * 4_000_000}}]
QUESTION = 'What is 17 multiplied by 23? Answer with the number.'
A, B = 18781, 18782
try:
    # A is the meeting point with the engine; B joins through it and has no model.
    seed = start(A, '--engine', ENGINE, '--engine-names', str(run / 'chat-names.json'))
    b_address = start(B, '--join', seed, '--trust-names', '--no-peer-tools')
    time.sleep(4)
    for port, who in [(A, 'own node'), (B, 'second node')]:
        code, r = http(port, '/v1/models')
        by = {m['id']: m for m in r['data']}
        check(f'{who}: all four models are listed, also the unnamed one', set(by) == {'auto', *CAN}, list(by))
        check(f'{who}: capabilities and context are told, unknown ones left out',
              by.get(TOOLS, {}).get('capabilities') == ['tools'] and by[EYES]['capabilities'] == ['vision']
              and by[THINKS]['capabilities'] == ['tools', 'thinking'] and by[TOOLS]['context_length'] == 8192
              and 'context_length' not in by[EYES] and 'capabilities' not in by[UNNAMED], by)
        code, r = chat(port, QUESTION, tools=TOOL)
        check(f'{who}: Auto with tools picks a model with tools and returns the call', code == 200
              and r['model'] in (TOOLS, THINKS) and r['choices'][0]['finish_reason'] == 'tool_calls'
              and r['choices'][0]['message']['tool_calls'][0]['function']['arguments'] == '{"q":"x"}', r)
        picked = r.get('model', TOOLS)
        turns = [{'role': 'user', 'content': QUESTION},
                 {'role': 'assistant', 'content': None, 'tool_calls': [{'id': 'c1', 'type': 'function',
                  'function': {'name': 'lookup', 'arguments': '{}'}}]},
                 {'role': 'tool', 'tool_call_id': 'c1', 'name': 'lookup', 'content': '391'}]
        code, r = chat(port, turns, model=picked, tools=TOOL)
        check(f'{who}: the tool result is used', code == 200 and r['choices'][0]['message']['content'].strip() == 'tool said 391'
              and asked[-1]['messages'][-1]['tool_call_id'] == 'c1' and asked[-1]['messages'][-2]['tool_calls'], r)
        code, r = chat(port, PICTURE)
        check(f'{who}: a 4 MB picture with Auto goes to the vision model', code == 200 and r['model'] == EYES
              and asked[-1]['messages'][0]['content'][1]['image_url']['url'].startswith('data:image/png'), r)
        code, r = chat(port, PICTURE, model=TOOLS)
        check(f'{who}: a model without vision is refused a picture', code == 400, (code, r))
        code, r = chat(port, QUESTION, model=TOOLS)
        check(f'{who}: no word limit is sent, and real token counts come back', code == 200 and 'max_tokens' not in asked[-1]
              and r['usage'] == {'prompt_tokens': 37, 'completion_tokens': 5, 'total_tokens': 42}, (r, asked[-1]))
        code, text = chat(port, QUESTION, stream=True, tools=TOOL)
        e = events(text)
        calls = [c for x in e for c in x['choices'][0]['delta'].get('tool_calls', [])] if code == 200 else []
        check(f'{who}: streamed: the selection first, then the call, then usage', code == 200
              and e[0]['llmms']['selection']['ranked'] and e[0]['choices'][0]['delta'] == {} and calls[0]['index'] == 0
              and e[-1]['choices'][0]['finish_reason'] == 'tool_calls' and e[-1]['usage']['prompt_tokens'] == 37, text)
        code, text = chat(port, QUESTION, model=THINKS, stream=True, think=True)
        d = [x['choices'][0]['delta'] for x in events(text)]
        check(f'{who}: a model chosen by name sends no selection first', d[0] != {} and
              not any((x.get('llmms') or {}).get('selection') for x in events(text)), text)
        check(f'{who}: reasoning is streamed apart from the answer', ''.join(x.get('reasoning', '') for x in d) == 'let me think'
              and 'think' not in ''.join(x.get('content', '') for x in d) and asked[-1]['reasoning_effort'] == 'medium', text)
        code, r = chat(port, QUESTION, model=THINKS, think=False)
        check(f'{who}: thinking can be turned off', code == 200 and asked[-1]['reasoning_effort'] == 'none'
              and 'reasoning' not in r['choices'][0]['message'], r)
    code, r = chat(A, [{'type': 'image_url', 'image_url': {'url': 'http://example.com/a.png'}}])
    check('a picture given as a web address is refused', code == 400, r)

    # A stranger's tools: A did not join through C, so C's calls are not taken.
    C = 18783
    other = 'granite4:3b'
    CAN2 = {other: ['completion', 'tools']}
    CAN.update(CAN2)
    NAMES2 = run / 'chat-names2.json'
    NAMES2.write_text('{}')
    c_address = start(C, '--join', seed, '--engine', ENGINE, '--private', TOOLS, '--private', EYES, '--private', THINKS, '--private', UNNAMED)
    time.sleep(4)
    nodes[0].terminate(); nodes[0].wait()
    time.sleep(1)
    code, r = http(B, '/v1/models')
    m = {m['id']: m for m in r['data']}
    check("a stranger's model is not offered for tools", other in m and 'tools' not in m[other].get('capabilities', []), r)
    code, r = chat(B, QUESTION, model=other, tools=TOOL)
    check("and is not sent tools", code == 400, (code, r))
    # The same peer, named with --tool-peer by a node that did not join through it.
    E = 18784
    start(E, '--join', b_address, '--no-peer-tools', '--tool-peer', c_address.rsplit('/', 1)[1])
    time.sleep(4)
    code, r = chat(E, QUESTION, model=other, tools=TOOL)
    check("a peer named with --tool-peer is trusted with tools",
          code == 200 and r['choices'][0]['finish_reason'] == 'tool_calls', (code, r))
    # By default any peer's tool calls are taken.
    F = 18785
    start(F, '--join', b_address)
    time.sleep(4)
    code, r = chat(F, QUESTION, model=other, tools=TOOL)
    check("by default any peer is trusted with tools",
          code == 200 and r['choices'][0]['finish_reason'] == 'tool_calls', (code, r))
finally:
    for p in nodes:
        p.terminate()
    fake.shutdown()
print('failed', failed)
