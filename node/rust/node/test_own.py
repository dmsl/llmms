"""Tools, thinking and pictures in the node's own engine, with a model held whole and with
one split across two nodes. Needs small real models: Qwen3-0.6B in models-tools and
SmolVLM-500M in models-vision and
Qwen3-VL-2B in models-mrope, each with its .mmproj."""
import base64, json, os, shutil, struct, subprocess, tempfile, time, urllib.error, urllib.request, zlib
from pathlib import Path

D = Path('/data/ade3-cache/llmms-node')
NODE = D / 'build/target-node/release/llmms-node'
engine = D / 'vendor/runtime/meshllm-native-runtime-linux-x86_64-cpu/lib'
env = dict(os.environ, LLMMS_ENGINE=str(engine), LD_LIBRARY_PATH=f'{engine}:{D}/vendor/syslib/usr/lib/x86_64-linux-gnu')
QWEN, VLM = 'qwen3-0.6b-q8_0', 'smolvlm-500m-instruct-q8_0'
VL = 'qwen3vl-2b-instruct-q4_k_m'  # positions in pictures work differently (M-RoPE)
failed, nodes = 0, []
RUN = D / 'rust/node/runs/own'
shutil.rmtree(RUN, ignore_errors=True)
RUN.mkdir(parents=True)

def check(label, good, detail=''):
    global failed
    failed += not good
    print(f"{'ok  ' if good else 'FAIL'} {label}" + ('' if good else f'  {str(detail)[:900]}'), flush=True)

def folder(name, source, projector=True):
    """A model folder of its own for a node, holding links."""
    out = RUN / name
    out.mkdir()
    for f in (D / source).iterdir():
        if f.suffix == '.gguf' or (projector and f.suffix == '.mmproj'):
            (out / f.name).symlink_to(f)
    return out

def start(name, port, models, memory, *extra):
    p = subprocess.Popen([str(NODE), 'serve', '--models', str(models), '--memory-mb', str(memory), '--threads', '8',
                          '--api', f'127.0.0.1:{port}', *extra],
                         env=env, stdout=subprocess.PIPE, stderr=open(RUN / f'{name}.log', 'w'), text=True)
    nodes.append(p)
    line = p.stdout.readline()
    assert line.startswith('LISTENING'), (line, (RUN / f'{name}.log').read_text()[-1000:])
    return line.split()[1]

def stop():
    for p in nodes:
        p.kill()
        p.wait()
    nodes.clear()
    time.sleep(1)

def get(port, path):
    return json.load(urllib.request.urlopen(f'http://127.0.0.1:{port}{path}', timeout=60))

def post(port, body, raw=False):
    request = urllib.request.Request(f'http://127.0.0.1:{port}/v1/chat/completions', json.dumps(body).encode(),
                                     {'Content-Type': 'application/json'})
    try:
        with urllib.request.urlopen(request, timeout=900) as reply:
            return reply.read().decode() if raw else json.load(reply)
    except urllib.error.HTTPError as error:
        return error.read().decode() if raw else {'error': error.read().decode()}

def message(reply):
    return reply.get('choices', [{}])[0].get('message', {})

def finish(reply):
    return reply.get('choices', [{}])[0].get('finish_reason')

def route(reply):
    return reply.get('llmms', {}).get('route') or reply.get('route')

def listed(port, model):
    return next((m for m in get(port, '/v1/models')['data'] if m['id'] == model), {})

def picture(size=224):
    """A red square on white, as a PNG."""
    rows = b''.join(b'\0' + b''.join(b'\xff\0\0' if 56 <= x < 168 and 56 <= y < 168 else b'\xff\xff\xff'
                                       for x in range(size)) for y in range(size))
    def piece(kind, data):
        return struct.pack('>I', len(data)) + kind + data + struct.pack('>I', zlib.crc32(kind + data))
    png = (b'\x89PNG\r\n\x1a\n' + piece(b'IHDR', struct.pack('>IIBBBBB', size, size, 8, 2, 0, 0, 0))
           + piece(b'IDAT', zlib.compress(rows)) + piece(b'IEND', b''))
    return 'data:image/png;base64,' + base64.b64encode(png).decode()

TOOLS = [{'type': 'function', 'function': {'name': 'get_weather', 'description': 'The weather in a city now.',
          'parameters': {'type': 'object', 'properties': {'city': {'type': 'string'}}, 'required': ['city']}}}]
ASK = {'role': 'user', 'content': 'What is the weather in Nicosia right now? Use the tool.'}

def tools_and_thinking(port, how):
    info = listed(port, QWEN)
    check(f'{how}: the model is listed with tools and thinking and its own context',
          {'tools', 'thinking'} <= set(info.get('capabilities', [])) and info.get('context_length', 0) > 1024, info)
    first = post(port, {'model': QWEN, 'messages': [ASK], 'tools': TOOLS, 'think': False, 'max_tokens': 200})
    calls = message(first).get('tool_calls') or []
    check(f'{how}: the model asks for the tool',
          finish(first) == 'tool_calls' and calls and calls[0]['function']['name'] == 'get_weather'
          and 'nicosia' in calls[0]['function']['arguments'].lower() and calls[0].get('id'), first)
    if calls:
        answer = post(port, {'model': QWEN, 'tools': TOOLS, 'think': False, 'max_tokens': 200, 'messages': [
            ASK, {'role': 'assistant', 'content': None, 'tool_calls': calls},
            {'role': 'tool', 'tool_call_id': calls[0]['id'], 'content': '{"temperature_c": 31, "sky": "clear"}'}]})
        check(f'{how}: it answers using the result', '31' in message(answer).get('content', ''), answer)
        check(f'{how}: tokens are counted', answer.get('usage', {}).get('completion_tokens', 0) > 0
              and answer['usage'].get('prompt_tokens', 0) > 20, answer)
    thought = post(port, {'model': QWEN, 'messages': [{'role': 'user', 'content': 'What is 2+3?'}], 'think': True,
                          'max_tokens': 600})
    m = message(thought)
    check(f'{how}: thinking comes apart from the answer',
          m.get('reasoning', m.get('reasoning_content')) and '<think>' not in m.get('content', ''), thought)
    plain = post(port, {'model': QWEN, 'messages': [{'role': 'user', 'content': 'What is 2+3?'}], 'think': False,
                        'max_tokens': 100})
    m = message(plain)
    check(f'{how}: thinking can be switched off', not m.get('reasoning') and '5' in m.get('content', ''), plain)
    stream = post(port, {'model': QWEN, 'messages': [ASK], 'tools': TOOLS, 'think': False, 'max_tokens': 200,
                         'stream': True}, raw=True)
    events = [json.loads(l[6:]) for l in stream.splitlines() if l.startswith('data: {')]
    deltas = [c['delta'] for e in events for c in e.get('choices', [])]
    check(f'{how}: streamed, the tool call arrives and no markup as text',
          any(d.get('tool_calls') for d in deltas) and 'tool_call' not in ''.join(d.get('content') or '' for d in deltas),
          stream)
    long = {'role': 'user', 'content': 'Read this and reply with the single word OK. ' + 'The ship sailed on. ' * 300}
    reply = post(port, {'model': QWEN, 'messages': [long], 'think': False, 'max_tokens': 20})
    check(f'{how}: a conversation over 1024 tokens works', reply.get('usage', {}).get('prompt_tokens', 0) > 1024
          and message(reply).get('content'), reply)
    return calls

def pictures(port, how, model):
    info = listed(port, model)
    check(f'{how}: the model is listed with pictures', 'vision' in info.get('capabilities', []), info)
    look = {'role': 'user', 'content': [{'type': 'text', 'text': 'What colour is the square in this picture?'},
                                        {'type': 'image_url', 'image_url': {'url': picture()}}]}
    first = post(port, {'model': model, 'max_tokens': 40, 'messages': [look]})
    text = message(first).get('content', '')
    check(f'{how}: it sees the red square', 'red' in text.lower(), first)
    # A later turn: the picture is in the middle of what is read, and the answer is long
    # enough that positions matter.
    again = post(port, {'model': model, 'max_tokens': 60, 'messages': [look, {'role': 'assistant', 'content': text},
        {'role': 'user', 'content': 'Describe the shapes and colours in the same picture in one sentence.'}]})
    later = message(again).get('content', '')
    check(f'{how}: a later question about the same picture is answered', 'red' in later.lower() or 'square' in later.lower(), again)
    return (text, later), (first.get('usage'), again.get('usage'))

try:
    print('--- whole model on one node')
    a = start('whole', 18461, folder('m-whole', 'models-tools'), 8000)
    time.sleep(1)
    tools_and_thinking(18461, 'whole')
    stop()

    print('--- one model split across two nodes (neither can hold it)')
    models = folder('m-split', 'models-tools')
    a = start('split-a', 18462, models, 480)
    b = start('split-b', 18463, folder('m-split-b', 'models-tools'), 480, '--join', a)
    time.sleep(2)
    tools_and_thinking(18462, 'split')
    status = [subprocess.run([str(NODE), 'ctl', x, 'status'], capture_output=True, text=True, env=env).stdout
              for x in (a, b)]
    check('split: each node holds a part of the layers', all(QWEN in s for s in status), status)
    stop()

    for n, (model, source, whole_mb, first_mb, other_mb) in enumerate([
            (VLM, 'models-vision', 8000, 520, 420), (VL, 'models-mrope', 9000, 1500, 1400)]):
        print(f'--- pictures, whole: {model}')
        start(f'see{n}', 18464, folder(f'm-see{n}', source), whole_mb)
        time.sleep(1)
        whole = pictures(18464, f'whole {model}', model)
        stop()
        print('--- pictures, split; only the first node has the picture reader')
        a = start(f'see-a{n}', 18465, folder(f'm-see-a{n}', source), first_mb)
        b = start(f'see-b{n}', 18466, folder(f'm-see-b{n}', source, projector=False), other_mb, '--join', a)
        time.sleep(2)
        split = pictures(18465, f'split {model}', model)
        check(f'split {model}: the same words as on one node', split == whole, (whole, split))
        status = [subprocess.run([str(NODE), 'ctl', x, 'status'], capture_output=True, text=True, env=env).stdout
                  for x in (a, b)]
        check(f'split {model}: each node holds a part', all(model in s for s in status), status)
        stop()
finally:
    stop()
print('failed', failed)
raise SystemExit(bool(failed))
