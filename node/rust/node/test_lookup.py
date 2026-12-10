"""Step 2 checks: Lookup, route choice, sharing rules, failures. Real engine, one machine."""
import re, shutil, signal, subprocess, sys, tempfile, time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

D = Path('/data/ade3-cache/llmms-node')
BIN = str(D / 'build/target-node/release/llmms-node')
RUN = D / 'rust/node/runs'
SMALL, BIG = 'smollm2-135m-instruct-q8_0', 'smollm2-360m-instruct-q8_0'
Q = 'Name three planets in our solar system.'
failed = []

def check(name, ok, detail=''):
    print('ok  ' if ok else 'FAIL', name, '' if ok else str(detail)[:900], flush=True)
    if not ok:
        failed.append(name)

class Net:
    """Askers hold nothing; peers get (memory MB, model folder)."""
    def __init__(self, peers, askers=1, asker_args=()):
        self.asker_args = list(asker_args)
        self.tmp = Path(tempfile.mkdtemp(dir=RUN))
        self.key = str(self.tmp / 'net.key')
        subprocess.run([BIN, 'keygen', self.key], check=True)
        self.procs, self.address = [], {}
        for i in range(askers):
            self.start(f'asker{i}', 0, None)
        for i, (memory, folder) in enumerate(peers, 1):
            self.start(f'peer{i}', memory, folder)
        self.id = {a.rsplit('/', 1)[1]: n for n, a in self.address.items()}
        time.sleep(2.5)                                    # the first announcements

    def start(self, name, memory, folder):
        cmd = [BIN, 'serve', '--memory-mb', str(memory), '--network-key', self.key]
        if folder:
            cmd += ['--models', str(D / folder)]
        if name.startswith('asker'):
            cmd += self.asker_args
        for a in list(self.address.values())[:3]:
            cmd += ['--join', a]
        p = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=open(RUN / f'{name}.log', 'w'), text=True)
        line = p.stdout.readline()
        assert line.startswith('LISTENING'), (name, line, (RUN / f'{name}.log').read_text()[-500:])
        self.procs.append((name, p))
        self.address[name] = line.split()[1]

    def ctl(self, name, *args):
        cmd = [BIN, 'ctl', '--network-key', self.key, self.address[name], *map(str, args)]
        r = subprocess.run(cmd, capture_output=True, text=True, timeout=400)
        return r.returncode, r.stdout + r.stderr[-300:]

    def ask(self, asker='asker0', models=SMALL, q=Q, n=24):
        t = time.time()
        code, out = self.ctl(asker, 'ask', models, q, n)
        named = lambda tag: [[self.id.get(p, p), *map(int, r.split(':'))] for p, r in re.findall(rf'^{tag} (\S+) (\S+)$', out, re.M)]
        get = lambda tag: (re.findall(rf'^{tag} (.*)$', out, re.M) or [None])[0]
        return {'ok': code == 0, 'out': out, 'model': get('MODEL'), 'route': named('ROUTE'), 'loaded': named('LOADED'),
                'tokens': get('TOKENS'), 'tried': re.findall('^TRIED (.*)$', out, re.M), 'wall': time.time() - t}

    def held(self, model=None):
        found = {}
        for name, p in self.procs:
            if name.startswith('peer') and p.poll() is None:
                out = self.ctl(name, 'status')[1]
                found[name] = [[int(a), int(b)] for m, a, b in re.findall(r'^HELD (\S+) (\d+):(\d+)', out, re.M)
                               if model in (None, m)]
        return found

    def layers(self, model=None):
        return sum(b - a for parts in self.held(model).values() for a, b in parts)

    def kill(self, name):
        p = dict(self.procs)[name]
        p.send_signal(signal.SIGKILL)
        p.wait()

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        for _, p in self.procs:
            p.kill()
            p.wait()
        shutil.rmtree(self.tmp)

shutil.rmtree(RUN, ignore_errors=True)
RUN.mkdir(parents=True)
S = 'models-small'

with Net([(600, S)]) as net:
    reference = net.ask()
    check('one peer: the question alone is enough', reference['ok'] and reference['route'] == [['peer1', 0, 30]], reference['out'])

with Net([(600, S), (600, S)], askers=2) as net:
    a, b = net.ask('asker0'), net.ask('asker1')
    check('a second asker uses what the first loaded', b['ok'] and not b['loaded'] and b['route'] == a['route'], b['out'])
    check('no second copy', net.layers() == 30, net.held())
    print(f"      first {a['wall']:.2f} s (with loading), second {b['wall']:.2f} s")

with Net([(600, S), (600, S)], askers=2) as net:
    with ThreadPoolExecutor(2) as pool:
        results = list(pool.map(net.ask, ('asker0', 'asker1')))
    check('two askers at the same moment are both answered', all(r['ok'] for r in results), [r['out'] for r in results])
    print(f"      layers held afterwards: {net.layers()} of 30 needed")

with Net([(90, S)] * 4) as net:
    net.ctl('peer2', 'load', SMALL, 8, 20)
    r = net.ask()
    check('three peers share a model none can hold alone', r['ok'] and len(r['route']) >= 3, r['out'])
    check('the same words as one peer', r['tokens'] == reference['tokens'], (r['tokens'], reference['tokens']))
    check('a part already held is used', ['peer2', 8, 20] in r['route'], r['route'])
    check('only the missing layers are loaded', sum(b - a for _, a, b in r['loaded']) == 18 and net.layers() == 30, r['loaded'])
    again = net.ask()
    check('then nothing is loaded', again['ok'] and not again['loaded'], again['out'])
    victim = r['route'][1]
    net.kill(victim[0])
    after = net.ask()
    check('answered after a holder died', after['ok'] and after['tokens'] == reference['tokens'], after['out'])
    check('only the lost layers were loaded', sum(b - a for _, a, b in after['loaded']) == victim[2] - victim[1],
          (victim, after['loaded']))
    print(f"      {after['wall']:.2f} s including recovery, failed tries {len(after['tried'])}")

with Net([(600, S), (600, S)]) as net:
    net.ctl('peer2', 'load', SMALL, 0, 30)
    r = net.ask()
    check('a whole holder is used and nothing loaded', r['route'] == [['peer2', 0, 30]] and not r['loaded'], r['out'])

with Net([(520, 'models')]) as net:
    net.ctl('peer1', 'load', SMALL, 0, 30)
    r = net.ask(models=BIG)
    check('an idle model is unloaded to make room', r['ok'] and net.held(SMALL)['peer1'] == [], (r['out'], net.held()))

with Net([(250, 'models')]) as net:
    r = net.ask(models=f'no-such-model,{BIG},{SMALL}')
    check('falls back to the next model', r['ok'] and r['model'] == SMALL, r['out'])
    check('after three tries each', len(r['tried']) == 6, r['tried'])
    r = net.ask(models=BIG)
    check('no servable model gives a clear error', not r['ok'] and 'no model of the list' in r['out'], r['out'])

with Net([(600, S), (600, S), (600, S)]) as net:
    first = net.ask(n=60, q='Write a story about the sea.')
    served = first['route'][0][0]
    speed = re.search(r'^SPEED (\S+)', net.ctl(served, 'status')[1], re.M).group(1)
    check('the serving peer learns its speed', speed != 'unknown', speed)
    print(f'      slowdown against the calibration: {speed}')

# The second peer is held to one slower core, so its measured speed should be worse.
with Net([(600, S), (600, S)]) as net:
    speeds = {}
    for name, cpus in (('peer1', '0-7'), ('peer2', '20')):
        subprocess.run(['taskset', '-a', '-p', '-c', cpus, str(dict(net.procs)[name].pid)], capture_output=True, check=True)
        net.ctl(name, 'load', SMALL, 0, 30)
        route = f"{net.address[name]}@0:30"
        net.ctl(name, 'generate', SMALL, 'Write a story about the sea.', 60, route)
        speeds[name] = float(re.search(r'^SPEED (\S+)', net.ctl(name, 'status')[1], re.M).group(1).replace('unknown', '0'))
    check('a slow peer measures itself slower', speeds['peer2'] > 1.5 * speeds['peer1'] > 0, speeds)
    r = net.ask()
    check('and the faster holder is chosen', r['route'] == [['peer1', 0, 30]], (r['route'], speeds))
    print(f'      slowdowns: {speeds}')

# No model name: Select on the asker chooses among what the peers offer.
with Net([(600, 'models'), (600, 'models')], asker_args=['--select', str(D / 'select')]) as net:
    r = net.ask(models='auto', q='What is 17 multiplied by 23? Answer with the number.')
    needs = (re.findall('^NEEDS (.*)$', r['out'], re.M) or [''])[0]
    ranked = re.findall(r'^RANKED (\S+)', r['out'], re.M)
    check('a question alone: Select picks an offered model and it answers', r['ok'] and ranked and r['model'] == ranked[0], r['out'])
    print(f"      needs: {needs}\n      ranked: {ranked}")
    print('      ' + ' | '.join(re.findall('^(?:OFFERED|SELECT_SECONDS|TEXT).*$', r['out'], re.M))[:300])
    r = net.ask(models='auto', q='Name three planets in our solar system.')
    print(f"      a second question: ok={r['ok']} {(re.findall('^NEEDS (.*)$', r['out'], re.M) or [r['out'].strip()[:200]])[0]}")
    check('a question no offered model qualifies for says so', r['ok'] or 'enough benchmark evidence' in r['out'], r['out'])

with Net([(600, S)]) as net:
    r = net.ask(models='auto')
    check('without --select the node says what is missing', not r['ok'] and '--select' in r['out'], r['out'])

left = subprocess.run(['pgrep', '-c', '-f', '[l]lmms-node serve'], capture_output=True, text=True).stdout.strip()
check('no node left running', left == '0', left)
print('failed:', failed or 'none')
