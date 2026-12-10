"""In the open network: which claimed ModelDB names Select believes, and the upload limit."""
import json, os, re, shutil, subprocess, sys, tempfile, time
from pathlib import Path
sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).parent))
exec((Path(__file__).parent / 'test_lookup.py').read_text().split('class Net')[0])
import fake_hub
RUN.mkdir(parents=True, exist_ok=True)
os.environ['LLMMS_HUB'] = fake_hub.start()
procs = []
tmp = Path(tempfile.mkdtemp(dir=RUN))
SOURCE = D / 'models-small/SmolLM2-135M-Instruct-Q8_0.gguf'
TRUE = 'HuggingFaceTB/SmolLM2-135M-Instruct'
REPO = 'bartowski/SmolLM2-135M-Instruct-GGUF'
Q = 'What is 17 multiplied by 23? Answer with the number.'

def folder(name, file=None, change=False, **about):
    f = tmp / name
    f.mkdir()
    if file:
        data = bytearray(SOURCE.read_bytes())
        if change:
            data[-100] ^= 1                              # another file
        (f / file).write_bytes(data)
        (f / file).with_suffix('.model.json').write_text(json.dumps(about))
    return f

def node(name, models, *args):
    p = subprocess.Popen([BIN, 'serve', '--listen', '/ip4/127.0.0.1/tcp/0', *(['--models', str(models)] if models else []),
                          *map(str, args)], stdout=subprocess.PIPE, stderr=open(RUN / f'{name}.log', 'w'), text=True)
    line = p.stdout.readline()
    assert line.startswith('LISTENING'), (name, line, (RUN / f'{name}.log').read_text()[-500:])
    procs.append(p)
    return p, line.split()[1]

def stop():
    while procs:
        p = procs.pop()
        p.kill()
        p.wait()

def ask(address, *key):
    r = subprocess.run([BIN, 'ctl', *key, address, 'ask', 'auto', Q, '8'], capture_output=True, text=True, timeout=200)
    return r.stdout + r.stderr[-300:]

def ranked(out):
    return set(re.findall(r'^RANKED (\S+)', out, re.M))

def network(*holders, mode=('--public',)):
    """A meeting point, holders (name, file, notes), and an asker's own output for `auto`."""
    _, seed = node('seed', None, *mode)
    for name, file, about in holders:
        node(name, folder(name, file, **about), '--memory-mb', 600, '--join', seed, *mode)
    # The asker's question comes from its owner: in the open network only the owner may ask,
    # so it is asked over its local HTTP interface.
    node('asker', None, '--join', seed, '--select', D / 'select', '--api', '127.0.0.1:18811', *mode)
    time.sleep(3)

def question():
    import urllib.request, urllib.error
    body = json.dumps({'messages': [{'role': 'user', 'content': Q}], 'max_tokens': 8}).encode()
    request = urllib.request.Request('http://127.0.0.1:18811/v1/chat/completions', body, {'Content-Type': 'application/json'})
    try:
        r = json.load(urllib.request.urlopen(request, timeout=200))
        return r['model'], json.dumps(r)
    except urllib.error.HTTPError as e:
        return None, e.read().decode()

try:
    network(('liar', 'huge-model.gguf', {'catalog_id': TRUE}))
    model, out = question()
    check('a label with no repository named is not believed', model is None and '0 offered models' in out, out)
    stop()
    shutil.rmtree(tmp); tmp.mkdir()

    # same bytes, but the repository named does not list them under a name that exists
    network(('liar', 'huge-model.gguf', {'catalog_id': TRUE, 'source': 'good/SmolLM2-135M-Instruct-GGUF'}))
    fake_hub.asked_about.clear()
    model, out = question()
    check('nor when the repository named does not list that file', model is None and '0 offered models' in out, out)
    stop()
    shutil.rmtree(tmp); tmp.mkdir()

    network(('honest', 'small.gguf', {'catalog_id': TRUE, 'source': REPO}),
            ('liar', 'huge-model.gguf', {'change': True, 'catalog_id': 'meta-llama/Llama-3.3-70B-Instruct'}))
    fake_hub.asked_about.clear()
    model, out = question()
    check('a claim Hugging Face bears out is used, the made-up one is ignored', model == 'small', out)
    model, out = question()
    check('Hugging Face is asked once, not for every question', model == 'small' and fake_hub.asked_about.count(REPO) == 1,
          (out, fake_hub.asked_about))
    stop()
    shutil.rmtree(tmp); tmp.mkdir()

    network(('mislabelled', 'small.gguf', {'catalog_id': 'meta-llama/Llama-3.3-70B-Instruct', 'source': REPO}))
    model, out = question()
    check('the name is the one Hugging Face gives the file, whatever the holder says', model == 'small', out)
    stop()
    shutil.rmtree(tmp); tmp.mkdir()

    key = tmp.parent / f'{tmp.name}.key'
    subprocess.run([BIN, 'keygen', key], check=True)
    network(('mine', 'own-file.gguf', {'catalog_id': TRUE}), mode=('--network-key', key))
    model, out = question()
    check('in a private network the labels are taken as given', model == 'own-file', out)
    stop()
    key.unlink()
    shutil.rmtree(tmp); tmp.mkdir()

    print('--- upload limit')
    import hashlib
    SHA = hashlib.sha256(SOURCE.read_bytes()).hexdigest()
    size = SOURCE.stat().st_size

    def copy(limit, downloaders):
        _, seed = node('seed', folder('seed'), '--public')
        node('holder', folder('h', 'small.gguf'), '--public', '--join', seed, '--upload-kbps', limit)
        began = time.time()
        folders = [folder(f'd{i}') for i in range(downloaders)]
        for i, f in enumerate(folders):
            node(f'd{i}', f, '--public', '--join', seed, '--fetch', SHA)
        while not all((f / 'small.gguf').exists() for f in folders) and time.time() - began < 150:
            time.sleep(0.1)
        seconds = time.time() - began - 2                       # it waits two seconds before starting
        lines = [(f / 'small.gguf').exists() for f in folders]
        stop()
        shutil.rmtree(tmp); tmp.mkdir()
        return seconds, lines

    free, lines = copy(0, 1)
    check('without a limit a file is copied quickly', lines[0] and free < 8, (free, lines))
    limit = 8192
    expected = size / (limit * 1024)
    seconds, lines = copy(limit, 1)
    check(f'with 8 MB/s it takes about {expected:.0f} s', lines[0] and 0.85 * expected < seconds < 1.6 * expected,
          (seconds, lines))
    seconds, lines = copy(limit * 2, 2)
    check('the limit is shared by all who copy', all(lines) and seconds > 0.75 * expected,
          (seconds, expected, lines))
finally:
    stop()
    shutil.rmtree(tmp, ignore_errors=True)
print('failed:', failed or 'none')
