"""Peers that are far away (a delay on every message they receive): does everything still
work, what does distance cost per word, and are near holders preferred?"""
import os, re, sys, time
from pathlib import Path
exec((Path(__file__).parent / 'test_lookup.py').read_text().split('shutil.rmtree(RUN')[0])
S = 'models-small'
RUN.mkdir(parents=True, exist_ok=True)

def start_far(net, name, memory, delay):
    os.environ['LLMMS_TEST_DELAY_MS'] = str(delay)
    try:
        net.start(name, memory, S)
        net.id[net.address[name].rsplit('/', 1)[1]] = name
    finally:
        del os.environ['LLMMS_TEST_DELAY_MS']

def per_word(r):
    return float(re.search(r'per_token_ms (\S+)', r['out']).group(1))

print('      round trip | parts | ms per word | first answer (loading) s | words equal')
reference = None
for delay in (0, 20, 100):
    for parts, memory in ((1, 600), (2, 90 if False else 100), (4, 50)):
        with Net([], askers=1) as net:
            for i in range(1, parts + 1):
                start_far(net, f'peer{i}', memory, delay)
            time.sleep(4)
            first = net.ask(n=32)
            r = net.ask(n=32)
            reference = reference or r['tokens']
            ok = first['ok'] and r['ok']
            print(f"      {delay:7} ms | {len(r['route']):5} | {per_word(r) if ok else 0:11.1f} | {first['wall']:24.2f} | {r['tokens'] == reference}")
            check(f'{delay} ms away, {parts} parts: answered, same words', ok and r['tokens'] == reference, r['out'][-400:])

# Two holders of the whole model, one far: the near one must be used.
for far_first in (True, False):
    with Net([], askers=1) as net:
        names = ('peer1', 'peer2') if far_first else ('peer2', 'peer1')
        start_far(net, names[0], 600, 400)
        start_far(net, names[1], 600, 0)
        time.sleep(4)
        for n in names:
            net.ctl(n, 'load', SMALL, 0, 30)
        used = []
        for _ in range(6):
            r = net.ask(n=4)
            speeds = {m: re.search(r'^SPEED (\S+)', net.ctl(m, 'status')[1], re.M).group(1) for m in sorted(names)}
            used.append((r['route'][0][0], speeds))
        check(f'the nearer of two holders is chosen every time ({"far" if far_first else "near"} one started first)',
              {u[0] for u in used} == {names[1]}, used)
# Second halves held near and far: the near one completes the route.
with Net([], askers=1) as net:
    for name, delay in (('peer1', 0), ('peer2', 80), ('peer3', 0)):
        start_far(net, name, 600, delay)
    time.sleep(4)
    net.ctl('peer1', 'load', SMALL, 0, 16)
    net.ctl('peer2', 'load', SMALL, 16, 30)
    net.ctl('peer3', 'load', SMALL, 16, 30)
    r = net.ask(n=8)
    check('of two holders of a part, the nearer one is in the route', r['ok'] and r['route'] == [['peer1', 0, 16], ['peer3', 16, 30]], r['route'])
    check('and nothing is loaded for it', r['ok'] and not r['loaded'], r['loaded'])
with Net([], askers=1) as net:
    start_far(net, 'peer1', 600, 4000)
    time.sleep(6)
    r = net.ask(n=4)
    check('a peer slower than the ping limit is treated as absent, with a clear message', not r['ok'] and 'no peer offers' in r['out'], r['out'][-300:])
left = subprocess.run(['pgrep', '-c', '-f', '[l]lmms-node serve'], capture_output=True, text=True).stdout.strip()
check('no node left running', left == '0', left)
print('failed:', failed or 'none')
