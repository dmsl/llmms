"""Step 1 checks for the Rust node: real engine, real libp2p, one machine."""
import re, shutil, signal, subprocess, sys, tempfile, time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

D = Path('/data/ade3-cache/llmms-node')
BIN = str(D / 'build/target-node/release/llmms-node')
RUN = D / 'rust/node/runs'
MODEL = 'smollm2-135m-instruct-q8_0'
Q = 'Name three planets in our solar system.'
procs, failed = [], []

def check(name, ok, detail=''):
    print('ok  ' if ok else 'FAIL', name, '' if ok else detail, flush=True)
    if not ok:
        failed.append(name)

def node(name, key, memory=2048, join=()):
    cmd = [BIN, 'serve', '--models', str(D / 'models-small'), '--memory-mb', str(memory), '--network-key', key]
    for address in join:
        cmd += ['--join', address]
    p = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=open(RUN / f'{name}.log', 'w'), text=True)
    procs.append(p)
    line = p.stdout.readline()
    assert line.startswith('LISTENING'), (name, line, (RUN / f'{name}.log').read_text()[-800:])
    return p, line.split()[1]

def ctl(key, address, *args, timeout=150):
    cmd = [BIN, 'ctl'] + (['--network-key', key] if key else []) + [address, *map(str, args)]
    r = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout)
    return r.returncode, r.stdout.strip() + ('' if r.returncode != 1 else r.stderr.strip()[-300:])

def field(out, name):
    m = re.search(rf'^{name} (.*)$', out, re.M)
    return m and m.group(1)

def sessions(key, *addresses):
    return sum(int(n) for a in addresses for n in re.findall(r'sessions (\d+)', ctl(key, a, 'status')[1]))

shutil.rmtree(RUN, ignore_errors=True)
RUN.mkdir(parents=True)
tmp = Path(tempfile.mkdtemp(dir=RUN))
key, other_key = str(tmp / 'net.key'), str(tmp / 'other.key')
for k in (key, other_key):
    subprocess.run([BIN, 'keygen', k], check=True)
try:
    pa, a = node('a', key)
    pb, b = node('b', key, join=['/ip4/127.0.0.1/tcp/1/p2p/12D3KooWDpJ7As7BWAwRMfu1VU2WCqNjvq387JEYKDBj4kx6nXTN', a])
    pc, c = node('c', key, join=[a])
    pw, w = node('whole', key, join=[a])
    pt, tiny = node('tiny', key, memory=20)
    check('a node joins although its first seed is dead', ctl(key, b, 'status')[0] == 0)
    check('a client without the network key cannot talk', ctl(None, a, 'status', timeout=30)[0] == 1)
    check('a client with another network key cannot talk', ctl(other_key, a, 'status', timeout=30)[0] == 1)

    for address, rng in ((w, (0, 30)), (a, (0, 10)), (b, (10, 20)), (c, (20, 30)), (c, (10, 20))):
        code, out = ctl(key, address, 'load', MODEL, *rng)
        check(f'load layers {rng[0]}..{rng[1]}', code == 0 and out.startswith('OK loaded'), out)
    check('the same part is not loaded twice', ctl(key, a, 'load', MODEL, 0, 10)[1] == 'OK already held')
    code, out = ctl(key, tiny, 'load', MODEL, 0, 30)
    check('a part larger than the memory limit is refused', code == 2 and 'not enough memory' in out, out)
    code, out = ctl(key, a, 'load', MODEL, 0, 99)
    check('a bad range is refused', code == 2 and 'bad layer range' in out, out)

    def gen(address, *hops, q=Q, n=40):
        return ctl(key, address, 'generate', MODEL, q, n, *hops)

    code, whole = gen(w, f'{w}@0:30')
    check('whole model on one node answers', code == 0, whole)
    print('     ', field(whole, 'TEXT'), '|', field(whole, 'TIMING'))
    route1 = (f'{a}@0:10', f'{b}@10:20', f'{c}@20:30')
    code, split = gen(a, *route1)
    check('three nodes give the same words', code == 0 and field(split, 'TOKENS') == field(whole, 'TOKENS'), split)
    print('     ', field(split, 'TIMING'), '| hops', len(re.findall('^SPENT', split, re.M)))
    code, other = gen(a, f'{a}@0:10', f'{c}@10:20', f'{c}@20:30')
    check('another route, nothing reloaded, same words', code == 0 and field(other, 'TOKENS') == field(whole, 'TOKENS'), other)
    check('no session left behind', sessions(key, a, b, c, w) == 0)

    questions = [Q, 'What is 2 + 2?', 'Name a colour.', 'What is the capital of France?']
    alone = [field(gen(w, f'{w}@0:30', q=q)[1], 'TOKENS') for q in questions]
    with ThreadPoolExecutor(4) as pool:
        together = list(pool.map(lambda q: gen(a, *route1, q=q), questions))
    check('four questions at once wait their turn and give the same words', [field(o, 'TOKENS') for _, o in together] == alone, [o[:200] for _, o in together])
    code, out = gen(a, *route1, q='Say something about the sea. ' * 60, n=8)
    check('a long prompt (several pieces) works', code == 0 and field(out, 'TOKENS') == field(gen(w, f'{w}@0:30', q='Say something about the sea. ' * 60, n=8)[1], 'TOKENS'), out[:300])
    code, out = gen(a, f'{a}@0:10', f'{c}@20:30')
    check('a route with a gap is refused', code == 2 and 'gap' in out, out)

    ctl(key, c, 'unload', MODEL, 20, 30)
    peer = lambda address: address.rsplit('/', 1)[1]
    code, out = gen(a, *route1)
    check('a missing part names the peer', code == 2 and out.startswith(f'FAILED {peer(c)}') and 'not loaded' in out, out)
    check('a failed request leaves no session', sessions(key, a, b, c) == 0)
    ctl(key, c, 'load', MODEL, 20, 30)
    pb.send_signal(signal.SIGKILL)
    pb.wait()
    t = time.time()
    code, out = gen(a, *route1)
    check('a dead peer is named', code == 2 and out.startswith(f'FAILED {peer(b)}'), out)
    print(f'      noticed in {time.time() - t:.2f} s (connection refused on one machine)')
    code, out = gen(a, f'{a}@0:10', f'{c}@10:20', f'{c}@20:30')
    check('the same question works on another route', code == 0 and field(out, 'TOKENS') == field(whole, 'TOKENS'), out)
    check('all nodes still running', all(p.poll() is None for p in (pa, pc, pw, pt)))
finally:
    for p in procs:
        p.kill()
    shutil.rmtree(tmp)
print('failed:', failed or 'none')
