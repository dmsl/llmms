"""The open network: joining through a meeting point, relaying for unreachable devices, and
what strangers may not do. Loopback only, so nothing is opened to the local network."""
import json, os, re, subprocess, sys, tempfile, time
from pathlib import Path
exec((Path(__file__).parent / 'test_lookup.py').read_text().split('class Net')[0])
RUN.mkdir(parents=True, exist_ok=True)
procs = []

def node(name, *args):
    p = subprocess.Popen([BIN, 'serve', '--public', '--listen', '/ip4/127.0.0.1/tcp/0', *map(str, args)], stdout=subprocess.PIPE,
                         stderr=open(RUN / f'{name}.log', 'w'), text=True)
    line = p.stdout.readline()
    assert line.startswith('LISTENING'), (name, line, (RUN / f'{name}.log').read_text()[-500:])
    procs.append(p)
    return line.split()[1]

def ctl(address, *args):
    r = subprocess.run([BIN, 'ctl', address, *map(str, args)], capture_output=True, text=True, timeout=300)
    return r.returncode, r.stdout + r.stderr[-300:]

def api(port, body):
    import urllib.request, urllib.error
    r = urllib.request.Request(f'http://127.0.0.1:{port}/v1/chat/completions', json.dumps(body).encode(), {'Content-Type': 'application/json'})
    try:
        return 200, json.load(urllib.request.urlopen(r, timeout=200))
    except urllib.error.HTTPError as e:
        return e.code, json.load(e)

MODELS, S = str(D / 'models-small'), 'smollm2-135m-instruct-q8_0'
Q = {'model': S, 'messages': [{'role': 'user', 'content': 'Name a colour.'}], 'max_tokens': 12}
tmp = Path(tempfile.mkdtemp(dir=RUN))
try:
    seed = node('seed', '--relay-server', '--memory-mb', 0)
    holder = node('holder', '--models', MODELS, '--memory-mb', 600, '--join', seed)
    asker = node('asker', '--join', seed, '--api', '127.0.0.1:18797', '--peers', tmp / 'peers')
    time.sleep(3)
    code, r = api(18797, Q)
    check('devices that only know the meeting point find each other and answer', code == 200 and r['choices'][0]['message']['content'], r)
    reference = r['choices'][0]['message']['content'] if code == 200 else None

    # What a stranger may not do.
    held = lambda: re.findall(r'^HELD (\S+) (\d+):(\d+)', ctl(holder, 'status')[1], re.M)
    before = held()
    code, out = ctl(holder, 'unload', S, 0, 30)
    check('a stranger cannot unload a model', code != 0 and 'only the owner' in out and held() == before and before, out)
    code, out = ctl(holder, 'ask', S, 'hi', 4)
    check('a stranger cannot make a node ask for them', code != 0 and 'only for its owner' in out, out)
    for bad in ([10 ** 9], [-1]):
        code, out = ctl(holder, 'raw', json.dumps({'Run': {'session': 5, 'past': 0, 'model': S, 'tokens': bad, 'step': True,
                        'frame': None, 'route': [{'address': holder, 'start': 0, 'end': 30}]}}))
        check(f'token number {bad[0]} is refused', 'there is no token' in out, out)
    code, r = api(18797, Q)
    check('the node still answers the same', code == 200 and r['choices'][0]['message']['content'] == reference, r)

    # A device nobody can connect to: reached through the meeting point.
    hidden = node('hidden', '--models', str(D / 'models'), '--memory-mb', 900, '--join', seed, '--behind-nat')
    check('an unreachable device gets a relayed address', '/p2p-circuit/' in hidden, hidden)
    time.sleep(3)
    big = dict(Q, model='smollm2-360m-instruct-q8_0', max_tokens=40,
               messages=[{'role': 'user', 'content': 'Describe the sea. ' * 30}])
    code, r = api(18797, big)
    check('a question is answered by the unreachable device', code == 200 and r['choices'][0]['message']['content'], r)

    time.sleep(32)                                       # the asker writes down who it met
    known = (tmp / 'peers').read_text().split() if (tmp / 'peers').exists() else []
    check('peers met are remembered', any(seed.rsplit('/', 1)[1] in k for k in known), known)
    again = node('again', '--api', '127.0.0.1:18798', '--peers', tmp / 'peers')
    time.sleep(3)
    code, r = api(18798, Q)
    check('a device with no meeting point given finds the network from what it remembers', code == 200, r)

    r = subprocess.run([BIN, 'serve', '--listen', '/ip4/0.0.0.0/tcp/0'], capture_output=True, text=True, timeout=30)
    check('without a key or --public it still refuses to listen beyond this machine', r.returncode != 0 and '--public' in r.stderr, r.stderr[-200:])
    check('all nodes still running', all(p.poll() is None for p in procs))
finally:
    for p in procs:
        p.kill()
        p.wait()
print('failed:', failed or 'none')
