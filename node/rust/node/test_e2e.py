"""Question only -> Select -> Lookup -> load -> inference, with nine real models spread over
four peers. Each Select result is compared with the original Python (PyTorch) D2."""
import json, os, re, sys, time, threading
from pathlib import Path
exec((Path(__file__).parent / 'test_lookup.py').read_text().split('shutil.rmtree(RUN')[0])
sys.path.insert(0, str(D / 'node'))
from select_local import Scorer, Table

OUT = D / 'zoo-test'
FILES = {p.stem.lower(): p for f in (D / 'models', D / 'models-llama', *sorted((D / 'zoo').glob('*'))) for p in f.glob('*.gguf')}
CATALOG = {n: json.loads(p.with_suffix('.model.json').read_text())['catalog_id'] for n, p in FILES.items()}
pick = lambda part: next(n for n in FILES if part in n)
PEERS = [['smollm2-135', 'smollm2-360', 'qwen1_5'], ['tinyllama', 'deepseek', 'llama-3.2'],
         ['granite', 'gemma', 'smollm2-360'], ['gemma', 'phi-3', 'qwen1_5']]
QUESTIONS = ['Name three planets in our solar system.', 'What is the capital of France?',
    'Explain the theory of natural selection as taught in a university course.', 'Is it true that we only use ten percent of our brain?',
    'What is 17 multiplied by 23? Answer with the number.', 'Integrate x squared from 0 to 3.', 'Write a Python function that reverses a string.',
    'What does this code do: for i in range(10): print(i*i)', 'Fix the bug: def add(a, b): return a - b',
    'According to the passage "The sea was calm and the sailors waited", what were the sailors doing?',
    'Summarise only what this text says: The shop opens at nine and closes at five.', 'Answer in exactly five words: why is the sky blue?',
    'Return a JSON object with keys name and age for a person called Ann who is 30.',
    'If all cats are animals and Tom is a cat, what is Tom? Think step by step.', 'What are the side effects of ibuprofen?',
    'Can a landlord keep a deposit without giving a reason?', 'How is compound interest calculated on a savings account?',
    'How does the person feel in this sentence: I cannot believe they cancelled it again.', 'A ball is thrown upward at 10 m/s. How high does it go?',
    'Balance the equation for burning methane.', 'Call the weather tool for Nicosia tomorrow.',
    'Τι είναι η φωτοσύνθεση;', 'hi', 'asdf qwer zxcv']

def folder(i, names):
    f = OUT / 'peers' / f'p{i}'
    f.mkdir(parents=True, exist_ok=True)
    for old in f.iterdir():
        old.unlink()
    for part in names:
        name = pick(part)
        src = FILES[name]
        for s in src.parent.glob(src.stem + '.*'):
            (f / s.name).symlink_to(s.resolve())
    return str(f.relative_to(D))

def available_gb():
    return int(re.search(r'MemAvailable:\s+(\d+)', Path('/proc/meminfo').read_text()).group(1)) / 2**20

lowest, stop = [available_gb()], threading.Event()
def watch():
    while not stop.wait(1):
        lowest[0] = min(lowest[0], available_gb())
threading.Thread(target=watch, daemon=True).start()

RUN.mkdir(parents=True, exist_ok=True)
(OUT / 'peers').mkdir(parents=True, exist_ok=True)
scorer, table = Scorer(), Table()
offered = {CATALOG[pick(p)]: pick(p) for names in PEERS for p in names}
print(f'{len(offered)} different models offered; free RAM {lowest[0]:.1f} GB', flush=True)
start_ram = lowest[0]
with Net([(3200, folder(i, names)) for i, names in enumerate(PEERS, 1)], askers=2,
         asker_args=['--select', str(D / 'select')]) as net:
    time.sleep(3)
    same_first = same_list = answered = none = 0
    problems, used, times = [], {}, []
    for i, q in enumerate(QUESTIONS):
        reference = [offered[r[0]] for r in table.rank(scorer.weights(q), offered)]
        r = net.ask(f'asker{i % 2}', models='auto', q=q, n=24)
        ranked = re.findall(r'^RANKED (\S+)', r['out'], re.M)
        needs = (re.findall('^NEEDS (.*)$', r['out'], re.M) or [''])[0]
        no_model = 'enough benchmark evidence' in r['out']
        got = [] if no_model else ranked
        same_list += got == reference
        same_first += got[:1] == reference[:1]
        none += no_model
        if r['ok']:
            answered += 1
            times.append(r['wall'])
            used[r['model']] = used.get(r['model'], 0) + 1
            if r['model'] != ranked[0] or r['tried']:
                problems.append((q, 'did not use the first choice', r['tried'][:2]))
        elif not no_model:
            problems.append((q, r['out'].strip()[-300:]))
        text = (re.findall('^TEXT (.*)$', r['out'], re.M) or [''])[0]
        print(f"  {q[:44]:44} {(r['model'] or ('no eligible model' if no_model else 'ERROR'))[:24]:24} {r['wall']:5.1f}s "
              f"{'load' if r['loaded'] else '    '} {text[:46]}", flush=True)
    check('every question is answered or has no eligible model', answered + none == len(QUESTIONS) and not problems, problems[:3])
    check('Select agrees with Python on the first choice', same_first == len(QUESTIONS), f'{same_first}/{len(QUESTIONS)}')
    print(f'      answered {answered}, no eligible model {none}; same full list as Python {same_list}/{len(QUESTIONS)}')
    print(f"      models used: {used}")
    print(f"      time per question: median {sorted(times)[len(times) // 2]:.1f} s, longest {max(times):.1f} s")
    held = net.held()
    over = []
    for name, p in net.procs:
        if name.startswith('peer'):
            out = net.ctl(name, 'status')[1]
            total = sum(int(x) for x in re.findall(r'^HELD \S+ \S+ (\d+) MB', out, re.M))
            over += [(name, total)] if total > 3200 else []
            rss = int(re.search(r'VmRSS:\s+(\d+)', Path(f'/proc/{p.pid}/status').read_text()).group(1)) // 1024
            print(f'      {name}: limit 3200 MB, parts counted {total} MB, process uses {rss} MB')
    check('no peer holds more than its limit allows', not over, over)
    check('all nodes still running', all(p.poll() is None for _, p in net.procs))
stop.set()
print(f'      RAM in use by the test at most {start_ram - lowest[0]:.1f} GB')
print('failed:', failed or 'none')
