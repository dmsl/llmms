"""Try to break it: bad input, bad files, hostile messages, deaths at awkward moments,
load, and nodes started in the wrong order."""
import json, os, re, signal, subprocess, sys, threading, time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
exec((Path(__file__).parent / 'test_lookup.py').read_text().split('shutil.rmtree(RUN')[0])

OUT = D / 'zoo-test'
S = 'models-small'
only = sys.argv[1:]
RUN.mkdir(parents=True, exist_ok=True)

def section(name):
    run = not only or name in only
    if run:
        print(f'== {name}', flush=True)
    return run

def short(out):
    return ' '.join(out.split())[-220:]

def alive(net):
    return all(p.poll() is None for _, p in net.procs)

def guard(name, fn):
    try:
        fn()
    except Exception as exc:
        check(f'{name}: test ran to the end', False, f'{type(exc).__name__}: {str(exc)[:300]}')

def raw(net, peer, request, timeout=60):
    cmd = [BIN, 'ctl', '--network-key', net.key, net.address[peer], 'raw', json.dumps(request)]
    try:
        r = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout)
    except subprocess.TimeoutExpired:
        return None, 'no reply within the time limit'
    return r.returncode, r.stdout + r.stderr[-300:]

def inputs():
    with Net([(600, S)]) as net:
        for label, q, n in [('empty question', '', 8), ('only spaces', '     ', 8), ('emoji and mixed scripts', '🙂 Καλημέρα 你好 مرحبا', 8),
                            ('zero words asked', 'hi', 0), ('one word asked', 'hi', 1)]:
            r = net.ask(q=q, n=n)
            check(f'{label}: handled', r['ok'], short(r['out']))
        r = net.ask(q='word ' * 3000, n=8)
        check('a question longer than the context is refused clearly', not r['ok'] and 'too long' in r['out'], short(r['out']))
        print(f"      refused after {len(re.findall('try ', r['out']))} tries")
        r = net.ask(q='hi', n=100000)
        check('asking for more words than fit is refused clearly', not r['ok'] and 'too long' in r['out'], short(r['out']))
        r = net.ask(q='hi', n=18446744073709551615)
        check('an absurd word count does not slip past the limit', not r['ok'] and 'too long' in r['out'], short(r['out']))
        r = net.ask(q='Write a very long story.', n=900)
        check('a long answer (up to 900 words) works', r['ok'], short(r['out']))
        for cut in range(1, 7):
            r = net.ask(q='Γράψε μια πρόταση στα ελληνικά. 🙂🙂🙂', n=cut)
            if not r['ok']:
                break
        check('an answer cut in the middle of a character is still returned', r['ok'], (cut, short(r['out'])))
        r = net.ask(models=','.join(['nothing'] * 40 + [SMALL]), n=4)
        check('a long list of unknown models is walked through', r['ok'], short(r['out']))
        check('the node survived', alive(net))

def files():
    bad = OUT / 'bad-files'
    bad.mkdir(parents=True, exist_ok=True)
    for old in bad.iterdir():
        old.unlink()
    good = D / 'models/SmolLM2-135M-Instruct-Q8_0.gguf'
    (bad / 'good.gguf').symlink_to(good)
    (bad / 'good.model.json').write_text('{this is not json')
    (bad / 'good.rust-costs.json').write_text('{"prompt_s": -1, "token_s": "fast"}')
    (bad / 'garbage.gguf').write_bytes(os.urandom(5000))
    (bad / 'empty.gguf').write_bytes(b'')
    with open(good, 'rb') as f:
        (bad / 'truncated.gguf').write_bytes(f.read(3_000_000))
    try:
        with Net([(900, str(bad.relative_to(D)))]) as net:
            status = net.ctl('peer1', 'status')[1]
            check('broken files do not stop the node from starting', 'FILE good' in status, short(status))
            check('unreadable files are not offered', 'FILE garbage' not in status and 'FILE empty' not in status, short(status))
            r = net.ask(models='good', n=4)
            check('the good file works despite bad side files', r['ok'], short(r['out']))
            if 'FILE truncated' in status:
                r = net.ask(models='truncated', n=4)
                check('a truncated file gives an error, not a crash', not r['ok'] and alive(net), short(r['out']))
                check('and the node still serves the good one', net.ask(models='good', n=4)['ok'])
    except AssertionError as exc:
        check('broken files do not stop the node from starting', False, str(exc)[-300:])

def hostile():
    with Net([(600, S), (600, S)]) as net:
        net.ctl('peer1', 'load', SMALL, 0, 12)
        net.ctl('peer2', 'load', SMALL, 12, 30)
        hop = lambda p, s, e: {'address': net.address[p], 'start': s, 'end': e}
        run = lambda **kw: {'Run': dict({'session': 7, 'past': 0, 'model': SMALL, 'tokens': [1], 'step': True, 'frame': None,
                                         'route': [hop('peer1', 0, 12), hop('peer2', 12, 30)]}, **kw)}
        frame = {'head': [1, 0, 0, 12, 1, 1, 0, 4], 'identity': [0] * 32, 'parts': [], 'payload': [0, 0, 0, 0]}
        cases = [('token ids outside the vocabulary', run(tokens=[2000000000])), ('negative token id', run(tokens=[-5])),
                 ('no tokens', run(tokens=[])), ('thousands of tokens in one step', run(tokens=[1] * 5000, step=False)),
                 ('second part without input', run(route=[hop('peer2', 12, 30)])),
                 ('made-up activation data', run(route=[hop('peer2', 12, 30)], frame=frame)),
                 ('route that does not start here', run(route=[hop('peer2', 12, 30)])),
                 ('empty route', run(route=[])), ('unknown model', run(model='x')), ('a step whose earlier tokens are not there', run(session=99, past=12)),
                 ('load of an impossible range', {'Load': {'model': SMALL, 'start': 20, 'end': 5, 'keep': []}}),
                 ('load of a huge range', {'Load': {'model': SMALL, 'start': 0, 'end': 4294967295, 'keep': []}}),
                 ('unload of something not held', {'Unload': {'model': SMALL, 'start': 3, 'end': 4}}),
                 ('generate with an empty route', {'Generate': {'session': 1, 'model': SMALL, 'messages': [{'role': 'user', 'content': 'hi'}], 'max_tokens': 4, 'route': []}}),
                 ('generate with a bad address', {'Generate': {'session': 2, 'model': SMALL, 'messages': [{'role': 'user', 'content': 'hi'}], 'max_tokens': 4,
                                                             'route': [{'address': 'nonsense', 'start': 0, 'end': 30}]}}),
                 ('ask with a nonsense size preference', {'Ask': {'models': [SMALL], 'messages': [{'role': 'user', 'content': 'hi'}], 'max_tokens': 4,
                                                                  'size_preference': 1e308}})]
        for label, request in cases:
            code, out = raw(net, 'peer1' if 'second' not in label and 'made-up' not in label else 'peer2', request, 40)
            ok = alive(net) and code is not None
            if 'earlier tokens' in label:
                ok = ok and code == 2 and 'memory was lost' in out
            check(f'{label}: refused or answered, node alive', ok, short(out))
            if not ok:
                return
        # Sessions opened by hand are never ended: the part must not stay blocked for ever.
        t = time.time()
        r = net.ask(n=4)
        check('normal use still works right after the abuse', r['ok'], short(r['out']))
        print(f"      that request waited {time.time() - t:.1f} s")

def deaths():
    long = 'Write a very long story about the sea.'
    for label, who in [('a middle peer dies during an answer', 1), ('the first peer dies during an answer', 0)]:
        with Net([(90, S)] * 5) as net:
            first = net.ask(q=long, n=8)
            victim = first['route'][who][0]
            result = {}
            t = threading.Thread(target=lambda: result.update(net.ask(q=long, n=600)))
            t.start()
            time.sleep(1.5)
            net.kill(victim)
            t.join()
            check(f'{label}: the question is still answered', result['ok'] and all(x[0] != victim for x in result['route']),
                  short(result['out']))
            print(f"      {result['wall']:.1f} s in total, failed tries {len(result['tried'])}")
            check(f'{label}: recovery is quick', result['wall'] < 20, f"{result['wall']:.1f} s; {result['tried']}")
    with Net([(600, S), (600, S)]) as net:
        result = {}
        t = threading.Thread(target=lambda: result.update(net.ask(q=long, n=600)))
        t.start()
        time.sleep(1.5)
        holder = next(n for n, parts in net.held().items() if parts)
        net.ctl(holder, 'unload', SMALL, 0, 30)
        t.join()
        check('the part is unloaded during an answer: still answered', result['ok'], short(result['out']))
    with Net([(2000, 'models-llama'), (2000, 'models-llama')]) as net:
        result = {}
        t = threading.Thread(target=lambda: result.update(net.ask(models='llama-3.2-1b-instruct-q8_0', n=8)))
        t.start()
        time.sleep(.25)
        loading = [n for n in ('peer1', 'peer2') if 'loading' in net.ctl(n, 'status')[1]]
        if loading:
            net.kill(loading[0])
        t.join()
        check('a peer dies while loading: answered by another', bool(loading) and result['ok'], (loading, short(result['out'])))
    with Net([(600, S)]) as net:
        net.ask(n=4)
        p = subprocess.Popen([BIN, 'ctl', '--network-key', net.key, net.address['asker0'], 'ask', SMALL, long, '900'],
                             stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        time.sleep(1.5)
        p.kill()
        time.sleep(.5)
        t = time.time()
        r = net.ask(n=4)
        waited = time.time() - t
        # Known limit: the node is not told that the client left, so it finishes the answer.
        check('the client gives up mid-answer: later requests still work', r['ok'], short(r['out']))
        print(f'      the next request waited {waited:.1f} s for the abandoned answer to finish')

def load():
    with Net([(600, S), (600, S)], askers=3) as net:
        net.ask(n=4)
        reference = net.ask(n=16)['tokens']
        for count in (30, 150, 400):
            t = time.time()
            with ThreadPoolExecutor(count) as pool:
                results = list(pool.map(lambda i: net.ask(f'asker{i % 3}', n=16), range(count)))
            good = sum(r['ok'] and r['tokens'] == reference for r in results)
            wrong = sum(r['ok'] and r['tokens'] != reference for r in results)
            why = [short(r['out'])[-120:] for r in results if not r['ok']][:1]
            check(f'{count} questions at once: all answered correctly', good == count, f'{good} right, {wrong} different, {why}')
            print(f'      {time.time() - t:.1f} s; layers held afterwards {net.layers()}')
        check('all nodes still running', alive(net))

def versions():
    with Net([(600, S)]) as net:
        other = OUT / 'other-version'
        other.mkdir(parents=True, exist_ok=True)
        for old in other.iterdir():
            old.unlink()
        # Same file name, different contents.
        (other / 'SmolLM2-135M-Instruct-Q8_0.gguf').symlink_to(D / 'models/SmolLM2-360M-Instruct-Q8_0.gguf')
        net.start('peer2', 600, str(other.relative_to(D)))
        time.sleep(4)
        rs = [net.ask(n=8) for _ in range(6)]
        peers = {tuple(x[0] for x in r['route']) for r in rs if r['ok']}
        check('two files with one name are never mixed in a route', all(r['ok'] for r in rs) and all(len(set(p)) == 1 for p in peers),
              (peers, short(rs[-1]['out'])))
        print(f"      distinct answers: {len({r['tokens'] for r in rs})}; peers used {peers}")

def order():
    tmp = Net([], askers=0)
    try:
        subprocess.run([BIN, 'keygen', str(tmp.tmp / 'k2')], check=True)
        port, ident = 47411, str(tmp.tmp / 'seed.id')
        def seed():
            p = subprocess.Popen([BIN, 'serve', '--network-key', tmp.key, '--listen', f'/ip4/127.0.0.1/tcp/{port}', '--identity', ident],
                                 stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
            address = p.stdout.readline().split()[1]
            tmp.procs.append(('seed', p))
            return p, address
        p, address = seed()
        p.kill(); p.wait()
        # Peer and asker start while the seed is down.
        def start(name, memory, folder):
            cmd = [BIN, 'serve', '--network-key', tmp.key, '--memory-mb', str(memory), '--join', address]
            cmd += ['--models', str(D / folder)] if folder else []
            q = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
            tmp.procs.append((name, q))
            tmp.address[name] = q.stdout.readline().split()[1]
        start('peer1', 600, S)
        start('asker0', 0, None)
        p, _ = seed()
        def eventually(limit=45):
            t = time.time()
            while time.time() - t < limit:
                r = tmp.ask(n=4)
                if r['ok']:
                    return time.time() - t
                time.sleep(3)
            return None
        waited = eventually()
        check('nodes started before their seed still find each other', waited is not None, 'not within 45 s')
        if waited is not None:
            print(f'      after {waited:.0f} s')
        p.kill(); p.wait()
        time.sleep(3)
        check('the network keeps working when the seed dies', tmp.ask(n=4)['ok'])
        p, _ = seed()
        time.sleep(2)
        start('asker1', 0, None)
        t = time.time()
        while time.time() - t < 45 and not tmp.ask('asker1', n=4)['ok']:
            time.sleep(3)
        check('a newcomer joining through a restarted seed reaches the old peers', tmp.ask('asker1', n=4)['ok'], 'not within 45 s')
    finally:
        tmp.__exit__()

for name, fn in [('inputs', inputs), ('files', files), ('hostile', hostile), ('deaths', deaths), ('load', load),
                 ('versions', versions), ('order', order)]:
    if section(name):
        guard(name, fn)
left = subprocess.run(['pgrep', '-c', '-f', '[l]lmms-node serve'], capture_output=True, text=True).stdout.strip()
check('no node left running', left == '0', left)
print('failed:', json.dumps(failed, indent=1) if failed else 'none')
