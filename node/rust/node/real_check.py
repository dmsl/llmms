"""Real models from Hugging Face (needs the internet, ~5.5 GB under /data): download, match to
ModelDB, whole = split across three nodes, then Select + Lookup over devices that hold
different ones. A report with checks; not part of all_tests.sh."""
import json, os, re, shutil, subprocess, sys, tempfile, time
from pathlib import Path
exec((Path(__file__).parent / 'test_lookup.py').read_text().split('class Net')[0])
RUN.mkdir(parents=True, exist_ok=True)
STORE = D / 'real-models'
STORE.mkdir(exist_ok=True)
WANT = [('bartowski/SmolLM2-360M-Instruct-GGUF', r'Q4_K_M'), ('Qwen/Qwen2.5-0.5B-Instruct-GGUF', r'q4_k_m'),
        ('Qwen/Qwen2.5-1.5B-Instruct-GGUF', r'q4_k_m'), ('bartowski/Llama-3.2-1B-Instruct-GGUF', r'Q4_K_M'),
        ('ggml-org/gemma-3-1b-it-GGUF', r'Q4_K_M'), ('microsoft/Phi-3-mini-4k-instruct-gguf', r'Phi-3-mini-4k-instruct-q4'),
        ('bartowski/phi-4-GGUF', None)]
procs = []

def run(*args, timeout=900):
    r = subprocess.run([BIN, *map(str, args)], capture_output=True, text=True, timeout=timeout)
    return r.returncode, r.stdout + r.stderr[-500:]

def node(name, models, *args):
    p = subprocess.Popen([BIN, 'serve', '--listen', '/ip4/127.0.0.1/tcp/0', *(['--models', str(models)] if models else []),
                          *map(str, args)], stdout=subprocess.PIPE, stderr=open(RUN / f'{name}.log', 'w'), text=True)
    line = p.stdout.readline()
    assert line.startswith('LISTENING'), (name, line, (RUN / f'{name}.log').read_text()[-500:])
    procs.append(p)
    return line.split()[1]

def stop():
    while procs:
        p = procs.pop()
        p.kill()
        p.wait()

def linked(folder, names):
    shutil.rmtree(folder, ignore_errors=True)
    folder.mkdir()
    for n in names:
        for f in STORE.glob(Path(n).stem + '.*'):
            (folder / f.name).symlink_to(f)
    return folder

tmp = Path(tempfile.mkdtemp(dir=RUN))
files = []
try:
    print('--- download')
    for repo, quant in WANT:
        if quant is None:
            code, out = run('files', repo, '--select', D / 'select')
            check(f'{repo}: matched (not downloaded, too large here)', 'MODELDB microsoft/phi-4' in out, out[:300])
            continue
        code, out = run('files', repo, '--select', D / 'select')
        name = next(f for f in re.findall(r'^FILE (\S+)', out, re.M) if re.search(quant + r'\.gguf$', f))
        matched = re.search(r'^MODELDB (.*)$', out, re.M)[1]
        if not (STORE / name).exists():
            code, out = run('download', repo, name, '--models', STORE, '--select', D / 'select')
            check(f'{name}: downloaded and checked', code == 0, out[-400:])
        print('     ', name, '->', matched or '(not in ModelDB)', f'{(STORE / name).stat().st_size >> 20} MB')
        files.append((name, matched))
    code, out = run('calibrate', '--models', STORE)
    check('the engine loads and times every one', code == 0 and len(list(STORE.glob('*.rust-costs.json'))) == len(files), out[-400:])

    print('--- whole = split across three nodes')
    folder = linked(tmp / 'all', [f for f, _ in files])
    a = node('a', folder, '--memory-mb', 6000)
    b = node('b', folder, '--memory-mb', 6000, '--join', a)
    c = node('c', folder, '--memory-mb', 6000, '--join', a)
    w = node('w', folder, '--memory-mb', 6000, '--join', a)
    for name, _ in files:
        m = name[:-5].lower()
        code, out = run('ctl', w, 'status')
        layers = int(re.search(rf'^FILE {re.escape(m)} (\d+) layers', out, re.M)[1])
        x, y = layers // 3, 2 * layers // 3
        got = {}
        for label, parts in (('whole', [(w, 0, layers)]), ('split', [(a, 0, x), (b, x, y), (c, y, layers)])):
            for address, s, e in parts:
                code, out = run('ctl', address, 'load', m, s, e)
                if code:
                    print(out)
            code, out = run('ctl', parts[0][0], 'generate', m, 'Name three planets of our solar system.', 24,
                            *[f'{p}@{s}:{e}' for p, s, e in parts])
            got[label] = (re.search(r'^TOKENS (.*)$', out, re.M) or [None, out[-300:]])[1]
            if label == 'whole':
                print('     ', m, '|', (re.search(r'^TEXT (.*)$', out, re.M) or [None, ''])[1][:90])
            for address, s, e in parts:
                run('ctl', address, 'unload', m, s, e)
        check(f'{m}: three parts give the same words as the whole', got['whole'] == got['split'] and got['whole'].startswith('['), got)
    stop()

    print('--- Select and Lookup over devices holding different models')
    held = [[f for f, _ in files][i::3] for i in range(3)]
    seed = node('seed', None)
    for i in range(3):
        # little memory each, and every model on two devices: larger ones must be divided
        node(f'h{i}', linked(tmp / f'h{i}', held[i] + held[(i + 1) % 3]), '--memory-mb', 2200, '--join', seed)
    asker = node('asker', None, '--join', seed, '--select', D / 'select')
    time.sleep(3)
    answered = 0
    questions = ['What is 17 multiplied by 23? Answer with the number.', 'Solve for x: 3x + 5 = 20.',
                 'Write a Python function that reverses a string.', 'What is the capital of France?',
                 'If all cats are animals and Tom is a cat, is Tom an animal? Explain step by step.',
                 'Translate "good morning" into German.', 'Summarise in one sentence: The harbour was busy all day with boats.',
                 'Why does ice float on water?']
    for q in questions:
        code, out = run('ctl', asker, 'ask', 'auto', q, 40, timeout=300)
        answered += code == 0
        model = (re.search(r'^MODEL (\S+)', out, re.M) or [None, '-'])[1]
        route = re.findall(r'^ROUTE \S+ (\S+)', out, re.M)
        offered = (re.search(r'^OFFERED (\d+)', out, re.M) or [None, '?'])[1]
        text = (re.search(r'^TEXT (.*)$', out, re.M) or [None, out.strip().splitlines()[-1][:200]])[1]
        print(f'      Q {q[:60]}\n        offered {offered} | chose {model} | parts {route}\n        {text[:140]}')
    check(f'questions answered through automatic choice ({answered} of {len(questions)}; the rest have no eligible model)', answered > 0)
finally:
    stop()
    shutil.rmtree(tmp, ignore_errors=True)
print('failed:', failed or 'none')
