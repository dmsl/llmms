"""Every real model: (1) whole on our node against Skippy's own server, (2) split in
several ways against whole, (3) real memory use against the node's estimate."""
import json, os, re, signal, subprocess, sys, time, urllib.request
from pathlib import Path
exec((Path(__file__).parent / 'test_lookup.py').read_text().split('shutil.rmtree(RUN')[0])

OUT = D / 'zoo-test'
ENGINE = D / 'vendor/runtime/meshllm-native-runtime-linux-x86_64-cpu'
QUESTIONS = ['What is 17 multiplied by 23? Answer with the number.',
             'Write a Python function that reverses a string.',
             'Ποια είναι η πρωτεύουσα της Ελλάδας; 🙂']
N = 32
FOLDERS = [D / 'models', D / 'models-llama', *sorted((D / 'zoo').glob('*'))]

def available_gb():
    return int(re.search(r'MemAvailable:\s+(\d+)', Path('/proc/meminfo').read_text()).group(1)) / 2**20

def rss_mb(pid):
    return int(re.search(r'VmRSS:\s+(\d+)', Path(f'/proc/{pid}/status').read_text()).group(1)) // 1024

def referee(path, name):
    """Skippy's own server, greedy: [(prompt tokens, text)] per question."""
    log = OUT / f'referee-{name}.log'
    env = dict(os.environ, HOME=str(D / 'home'), HF_HOME=str(D / 'hf'),
               LD_LIBRARY_PATH=str(D / 'vendor/syslib/usr/lib/x86_64-linux-gnu'))
    p = subprocess.Popen([str(D / 'build/target/release/skippy'), 'serve', '--runtime-bundle', str(ENGINE), '--model-path',
                          str(path.resolve()), '--model-id', name, '--ctx-size', '1024', '--bind-addr', '127.0.0.1:18999',
                          '--threads', '4'], stdout=open(log, 'w'), stderr=subprocess.STDOUT, env=env)
    try:
        deadline = time.time() + 120
        while '"type":"ready"' not in log.read_text(errors='replace'):
            if p.poll() is not None or time.time() > deadline:
                return None
            time.sleep(.2)
        answers = []
        for q in QUESTIONS:
            body = {'model': name, 'messages': [{'role': 'user', 'content': q}], 'temperature': 0, 'max_tokens': N}
            r = json.load(urllib.request.urlopen(urllib.request.Request(
                'http://127.0.0.1:18999/v1/chat/completions', json.dumps(body).encode(),
                {'Content-Type': 'application/json'}), timeout=600))
            answers.append((r['usage']['prompt_tokens'], r['choices'][0]['message'].get('content') or ''))
        return answers
    finally:
        p.send_signal(signal.SIGKILL)
        p.wait()

def parts(out, tag):
    m = re.findall(rf'^{tag} (.*)$', out, re.M)
    return m[0] if m else None

RUN.mkdir(parents=True, exist_ok=True)
only = sys.argv[1:]
for folder in FOLDERS:
    for path in sorted(folder.glob('*.gguf')):
        name = path.stem.lower()
        if only and not any(o in name for o in only):
            continue
        size = path.stat().st_size >> 20
        print(f'== {name} ({size} MB, {available_gb():.0f} GB RAM available)', flush=True)
        assert available_gb() > 10, 'not enough free memory, stopping'
        theirs = referee(path, name)
        # A folder with just this model, so nodes do not read the others.
        one = OUT / 'one' / name
        one.mkdir(parents=True, exist_ok=True)
        for f in folder.glob(path.stem + '.*'):
            if not (one / f.name).exists():
                (one / f.name).symlink_to(f.resolve())
        rel = str(one.relative_to(D))
        try:
            with Net([(8000, rel)] * 4) as net:
                status = net.ctl('peer1', 'status')[1]
                layers = int(re.search(r'^FILE \S+ (\d+) layers', status, re.M).group(1))
                a = net.address
                before = rss_mb(dict(net.procs)['peer1'].pid)
                code, out = net.ctl('peer1', 'load', name, 0, layers)
                check(f'{name}: loads whole ({layers} layers)', code == 0, out)
                if code:
                    continue
                estimate = int(re.search(r'^HELD \S+ \S+ (\d+) MB', net.ctl('peer1', 'status')[1], re.M).group(1))
                whole = []
                for i, q in enumerate(QUESTIONS):
                    code, out = net.ctl('peer1', 'generate', name, q, N, f"{a['peer1']}@0:{layers}")
                    whole.append((code, parts(out, 'TOKENS'), parts(out, 'TEXT'), parts(out, 'PROMPT_TOKENS'), out, parts(out, 'TIMING')))
                    check(f'{name}: answers question {i + 1} whole', code == 0, out[:400])
                used = rss_mb(dict(net.procs)['peer1'].pid) - before
                print(f'      memory: estimate {estimate} MB, process grew by {used} MB | {whole[0][5]}')
                for i, w in enumerate(whole):
                    if w[0] == 0:
                        print(f'      Q{i + 1}: {w[2][:110]}')
                if theirs is None:
                    print('      referee (Skippy server) could not run this model')
                else:
                    for i, ((count, text), w) in enumerate(zip(theirs, whole)):
                        if w[0]:
                            continue
                        mine = json.loads(w[2])
                        check(f'{name}: Q{i + 1} prompt has the same length as the referee', int(w[3]) == count,
                              f'ours {w[3]} tokens, referee {count}')
                        check(f'{name}: Q{i + 1} same text as the referee', mine.strip() == text.strip(),
                              f'ours {mine[:120]!r} referee {text[:120]!r}')
                net.ctl('peer1', 'unload', name, 0, layers)
                cut = lambda *c: list(zip((0, *c), (*c, layers)))
                half = layers // 2 // 4 * 4
                splits = {'2 parts': cut(half), '3 parts': cut(layers // 3, 2 * layers // 3),
                          '4 parts, uneven': cut(1, 2, layers - 1)}
                for label, ranges in splits.items():
                    hops, ok = [], True
                    for k, (s, e) in enumerate(ranges):
                        code, out = net.ctl(f'peer{k + 1}', 'load', name, s, e)
                        ok &= code == 0
                        hops.append(f"{a[f'peer{k + 1}']}@{s}:{e}")
                    if not ok:
                        check(f'{name}: {label} loads', False, out)
                        continue
                    same = []
                    for i, q in enumerate(QUESTIONS):
                        code, out = net.ctl('peer1', 'generate', name, q, N, *hops)
                        same.append(code == 0 and parts(out, 'TOKENS') == whole[i][1])
                        if not same[-1]:
                            detail = f'Q{i + 1} split {out[:250]!r} whole {whole[i][2][:100]}'
                    check(f'{name}: {label} {ranges} gives the same words as whole', all(same), detail if not all(same) else '')
                    for k, (s, e) in enumerate(ranges):
                        net.ctl(f'peer{k + 1}', 'unload', name, s, e)
                check(f'{name}: all nodes still running', all(p.poll() is None for _, p in net.procs))
        except Exception as exc:
            check(f'{name}: test ran to the end', False, f'{type(exc).__name__}: {exc}')
print('failed:', json.dumps(failed, indent=1) if failed else 'none')
