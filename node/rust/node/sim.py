"""50 real Rust nodes on one machine, real engine, tiny random models with real ModelDB names.
Tests Select, the DHT, Lookup, routing, loading, sharing, fallback and recovery. Every
answer is compared with the same model run whole by a separate reference node."""
import json, os, random, re, shutil, signal, statistics, subprocess, sys, threading, time
from collections import Counter
from pathlib import Path
from make_tiny_models import make

D = Path('/data/ade3-cache/llmms-node')
BIN = str(D / 'build/target-node/release/llmms-node')
SIM = D / 'sim-rust'
PEERS, ASKERS, SEED, WORDS = 50, 4, int(os.environ.get('SIM_SEED', 7)), 16
# file name, ModelDB name, layers, width (made up: different sizes, to force some splits)
MODELS = [('gemma-2b-it', 'google/gemma-2b-it', 16, 64), ('phi-3-mini-4k', 'microsoft/Phi-3-mini-4k-instruct', 32, 64),
          ('granite-3.1-2b', 'ibm-granite/granite-3.1-2b-instruct', 40, 48), ('llama-3.2-1b', 'meta-llama/Llama-3.2-1B-Instruct', 16, 48),
          ('deepseek-coder-1.3b', 'deepseek-ai/deepseek-coder-1.3b-instruct', 24, 48),
          ('llama-3.2-3b', 'meta-llama/Llama-3.2-3B-Instruct', 28, 80), ('smollm2-1.7b', 'HuggingFaceTB/SmolLM2-1.7B-Instruct', 24, 56)]
LAYERS = {m[0]: m[2] for m in MODELS}
QUESTIONS = ['What is 17 multiplied by 23?', 'Write a Python function that reverses a string.',
             'What are the side effects of ibuprofen?', 'Summarise this: the sea was calm and the sailors waited.',
             'Can a landlord keep a deposit without giving a reason?', 'Name three planets in our solar system.',
             'Is it true that we only use ten percent of our brain?', 'Balance the equation for burning methane.',
             'What is the derivative of x squared?', 'Explain why the sky is blue, step by step.']

class Network:
    def __init__(self, rng, tag):
        self.rng, self.tag, self.nodes, self.address = rng, tag, {}, {}
        self.key = str(SIM / f'{tag}.key')
        Path(self.key).unlink(missing_ok=True)
        subprocess.run([BIN, 'keygen', self.key], check=True)

    def start(self, name, memory, models, select=False, seeds=()):
        folder = SIM / 'peers' / name
        folder.mkdir(parents=True, exist_ok=True)
        for m in models:
            for suffix in ('.gguf', '.model.json', '.rust-costs.json'):
                os.link(SIM / 'models' / f'{m}{suffix}', folder / f'{m}{suffix}')
        cmd = [BIN, 'serve', '--network-key', self.key, '--memory-mb', str(memory), '--threads', '1', '--models', str(folder)]
        if select:
            cmd += ['--select', str(D / 'select')]
        for a in seeds:
            cmd += ['--join', a]
        p = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=open(SIM / 'logs' / f'{name}.log', 'w'), text=True)
        line = p.stdout.readline()
        assert line.startswith('LISTENING'), (name, line, (SIM / 'logs' / f'{name}.log').read_text()[-600:])
        self.nodes[name], self.address[name] = p, line.split()[1]

    def ctl(self, name, *args):
        r = subprocess.run([BIN, 'ctl', '--network-key', self.key, self.address[name], *map(str, args)],
                           capture_output=True, text=True, timeout=700)
        return r.returncode, r.stdout + r.stderr[-300:]

    def alive(self):
        return [n for n, p in self.nodes.items() if p.poll() is None]

    def copies(self):
        """Layers held by more than one peer, per model; and the number of parts held."""
        held = {}
        for n in self.alive():
            for model, a, b in re.findall(r'^HELD (\S+) (\d+):(\d+)', self.ctl(n, 'status')[1], re.M):
                held.setdefault(model, []).append((int(a), int(b)))
        extra = {}
        for model, parts in held.items():
            count = Counter(layer for a, b in parts for layer in range(a, b))
            if more := sum(c - 1 for c in count.values() if c > 1):
                extra[model] = more
        return extra, sum(map(len, held.values()))

    def kill(self, count, keep):
        victims = self.rng.sample([n for n in self.alive() if n not in keep], count)
        for n in victims:
            self.nodes[n].send_signal(signal.SIGKILL)
        return victims

    def stop(self):
        for p in self.nodes.values():
            p.kill()
        for p in self.nodes.values():
            p.wait()
        Path(self.key).unlink(missing_ok=True)

def field(out, tag):
    return (re.findall(rf'^{tag} (.*)$', out, re.M) or [None])[0]

def phase(net, askers, reference, label, count, together=1, named=0.0):
    results = []

    def one():
        question = net.rng.choice(QUESTIONS)
        models = net.rng.choice(MODELS)[0] if net.rng.random() < named else 'auto'
        started = time.perf_counter()
        code, out = net.ctl(net.rng.choice(askers), 'ask', models, question, WORDS)
        results.append((time.perf_counter() - started, code, out, question))

    started = time.perf_counter()
    for k in range(0, count, together):
        threads = [threading.Thread(target=one) for _ in range(min(together, count - k))]
        for t in threads:
            t.start()
        for t in threads:
            t.join()
    seconds = time.perf_counter() - started
    good = [r for r in results if r[1] == 0]
    wrong_routes = different = split = longest = no_load = fallback = failed_tries = 0
    answering = Counter()
    for _, _, out, question in good:
        model = field(out, 'MODEL')
        route = [tuple(map(int, r.split(':'))) for r in re.findall(r'^ROUTE \S+ (\S+)$', out, re.M)]
        edges = [0] + [x for part in route for x in part] + [LAYERS[model]]
        wrong_routes += any(edges[i] != edges[i + 1] for i in range(0, len(edges), 2))
        different += field(out, 'TOKENS') != reference(model, question)
        split += len(route) > 1
        longest = max(longest, len(route))
        no_load += not re.search('^LOADED', out, re.M)
        tried = re.findall(r'^TRIED (\S+)', out, re.M)
        failed_tries += len(tried)
        fallback += bool(tried) and tried[0] != model
        answering[model] += 1
    errors = Counter()
    for _, code, out, _ in results:
        if code:
            errors['no model with enough evidence' if 'enough benchmark evidence' in out else
                   'no model could be served' if 'no model of the list' in out else out.strip()[-120:]] += 1
    times = sorted(r[0] for r in good)
    extra, parts = net.copies()
    summary = {'phase': label, 'alive': len(net.alive()), 'requests': count, 'answered': len(good), 'errors': dict(errors),
               'wrong_routes': wrong_routes, 'words_differ_from_whole': different,
               'median_s': round(statistics.median(times), 3) if times else None,
               'p90_s': round(times[int(.9 * (len(times) - 1))], 3) if times else None,
               'no_load': no_load, 'split': split, 'longest': longest, 'fallback': fallback, 'failed_tries': failed_tries,
               'extra_layer_copies': extra, 'parts_held': parts, 'models': dict(answering), 'seconds': round(seconds, 1)}
    print(json.dumps(summary), flush=True)
    return summary

def main():
    shutil.rmtree(SIM, ignore_errors=True)
    for folder in ('models', 'peers', 'logs'):
        (SIM / folder).mkdir(parents=True)
    for i, (name, catalog_id, layers, width) in enumerate(MODELS):
        make(SIM / 'models' / f'{name}.gguf', catalog_id, layers, width, i)
    rng = random.Random(SEED)
    net, ref = Network(rng, 'net'), Network(rng, 'reference')
    cache, lock = {}, threading.Lock()

    def reference(model, question):
        with lock:
            if (model, question) not in cache:
                code, out = ref.ctl('reference', 'generate', model, question, WORDS,
                                    f"{ref.address['reference']}@0:{LAYERS[model]}")
                assert code == 0, out
                cache[model, question] = field(out, 'TOKENS')
            return cache[model, question]

    def add(i, select=False):
        seeds = rng.sample([net.address[n] for n in list(net.address)[:5]], min(3, len(net.address)))
        memory = rng.choice([12, 20, 30, 50, 90])
        net.start(f'n{i:02d}', memory, rng.sample([m[0] for m in MODELS], rng.choice([2, 3, 4])), select, seeds)

    report = {'seed': SEED, 'phases': []}
    try:
        ref.start('reference', 4000, [m[0] for m in MODELS])
        for name, _, layers, _ in MODELS:
            code, out = ref.ctl('reference', 'load', name, 0, layers)
            assert code == 0, out
        started = time.perf_counter()
        askers = [f'n{i:02d}' for i in range(ASKERS)]
        for i in range(PEERS):
            add(i, select=i < ASKERS)
        print(f'{len(net.alive())}/{PEERS} nodes up in {time.perf_counter() - started:.1f} s', flush=True)
        time.sleep(25)
        for label, count, together, named in [('first requests (Select)', 20, 1, 0), ('same kind again', 40, 1, 0),
                                              ('named models', 30, 1, 1), ('6 at the same time', 60, 6, .3)]:
            report['phases'].append(phase(net, askers, reference, label, count, together, named))
        for label, kill in [('after 10 peers die', 10), ('after 15 more die', 15)]:
            victims = net.kill(kill, askers)
            print(f'killed {len(victims)}', flush=True)
            time.sleep(2)
            report['phases'].append(phase(net, askers, reference, label, 30, 1, .3))
        for i in range(PEERS, PEERS + 10):
            add(i)
        time.sleep(25)
        report['phases'].append(phase(net, askers, reference, '10 new peers join', 30, 1, .3))
        lengths = sorted(len(t.strip('[]').split(',')) if t.strip('[]') else 0 for t in cache.values())
        print(f'checked against the whole model: {len(cache)} (model, question) pairs, words per answer '
              f'lowest {lengths[0]} median {lengths[len(lengths) // 2]} highest {lengths[-1]}', flush=True)
        (SIM / f'report-{SEED}.json').write_text(json.dumps(report, indent=2))
    finally:
        net.stop()
        ref.stop()

if __name__ == '__main__':
    main()
