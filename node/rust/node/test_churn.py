"""Real models, four minutes: questions keep coming while peers are killed and new ones
join. Every answer is compared with the same model run whole on one node."""
import os, random, re, sys, threading, time
from collections import Counter
from pathlib import Path
exec((Path(__file__).parent / 'test_lookup.py').read_text().split('shutil.rmtree(RUN')[0])

OUT = D / 'zoo-test'
SECONDS = int(os.environ.get('CHURN_SECONDS', 240))
MODELS = {'smollm2-135m-instruct-q8_0': D / 'models', 'smollm2-360m-instruct-q8_0': D / 'models',
          'qwen1_5-0_5b-chat-q8_0': D / 'zoo/qwen05'}
QUESTIONS = ['Name three planets in our solar system.', 'What is 17 multiplied by 23?', 'Write a Python function that reverses a string.',
             'Why is the sky blue?', 'Tell me about the sea.']
N = 24
shelf = OUT / 'churn-models'
shelf.mkdir(parents=True, exist_ok=True)
for name, folder in MODELS.items():
    for f in folder.glob('*'):
        if f.name.lower().startswith(name) and not (shelf / f.name).exists():
            (shelf / f.name).symlink_to(f.resolve())
rel = str(shelf.relative_to(D))
rng = random.Random(3)
RUN.mkdir(parents=True, exist_ok=True)

# Reference answers from one node that holds each model whole.
reference = {}
with Net([(3000, rel)]) as ref:
    for model in MODELS:
        for q in QUESTIONS:
            r = ref.ask(models=model, q=q, n=N)
            assert r['ok'], r['out']
            reference[model, q] = r['tokens']

results, events, stop = [], [], threading.Event()
# 360M needs about 420 MB and Qwen about 730 MB: no peer can hold either alone.
with Net([(300, rel)] * 7, askers=2) as net:
    def questions(asker):
        while not stop.is_set():
            model, q = rng.choice(list(MODELS)), rng.choice(QUESTIONS)
            r = net.ask(asker, models=model, q=q, n=N)
            results.append((time.time(), model, q, r))
    threads = [threading.Thread(target=questions, args=(f'asker{i % 2}',)) for i in range(4)]
    for t in threads:
        t.start()
    started, next_peer = time.time(), 8
    while time.time() - started < SECONDS:
        time.sleep(rng.uniform(5, 12))
        live = [n for n, p in net.procs if n.startswith('peer') and p.poll() is None]
        if len(live) > 6 and rng.random() < 0.6 or len(live) > 8:
            victim = rng.choice(live)
            net.kill(victim)
            events.append((round(time.time() - started), 'killed', victim))
        else:
            net.start(f'peer{next_peer}', 300, rel)
            net.id[net.address[f'peer{next_peer}'].rsplit('/', 1)[1]] = f'peer{next_peer}'
            events.append((round(time.time() - started), 'joined', f'peer{next_peer}'))
            next_peer += 1
    stop.set()
    for t in threads:
        t.join()
    good = [x for x in results if x[3]['ok']]
    different = [x for x in good if x[3]['tokens'] != reference[x[1], x[2]]]
    errors = Counter(re.sub(r'12D3\w+', 'P', x[3]['out'].strip())[-200:] for x in results if not x[3]['ok'])
    tried = Counter(re.sub(r'12D3\w+', 'P', t).split(': ', 1)[1][:90] for x in good for t in x[3]['tried'])
    walls = sorted(x[3]['wall'] for x in good)
    print(f"{SECONDS} s: {sum(e[1] == 'killed' for e in events)} peers killed, {sum(e[1] == 'joined' for e in events)} joined")
    print(f'questions {len(results)}, answered {len(good)}, different words {len(different)}')
    print(f'time: median {walls[len(walls) // 2]:.1f} s, 95% under {walls[int(.95 * (len(walls) - 1))]:.1f} s, longest {walls[-1]:.1f} s')
    print(f'models: {dict(Counter(x[1].split("-")[0] for x in good))} | split answers {sum(len(x[3]["route"]) > 1 for x in good)}')
    print(f'retried because: {dict(tried.most_common(6))}')
    check('every question answered', len(good) == len(results), errors.most_common(3))
    check('every answer equals the whole model', not different, [(x[1], x[3]['route']) for x in different[:2]])
    check('surviving nodes did not crash', all(p.poll() in (None, -9) for _, p in net.procs),
          [(n, p.poll()) for n, p in net.procs if p.poll() not in (None, -9)])
left = subprocess.run(['pgrep', '-c', '-f', '[l]lmms-node serve'], capture_output=True, text=True).stdout.strip()
check('no node left running', left == '0', left)
print('failed:', failed or 'none')
