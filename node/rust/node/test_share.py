"""Passing model files between devices: pieces from several holders, lying and dying holders,
resuming, and what is not shared stays put."""
import hashlib, json, os, queue, re, shutil, subprocess, sys, tempfile, threading, time
from pathlib import Path
exec((Path(__file__).parent / 'test_lookup.py').read_text().split('class Net')[0])
RUN.mkdir(parents=True, exist_ok=True)
procs = []
tmp = Path(tempfile.mkdtemp(dir=RUN))
SOURCE = D / 'models-small/SmolLM2-135M-Instruct-Q8_0.gguf'
DATA = SOURCE.read_bytes()
SHA = hashlib.sha256(DATA).hexdigest()
S = SOURCE.stem.lower()
PIECES = (len(DATA) + (4 << 20) - 1) // (4 << 20)

def folder(name, model=False, **notes):
    f = tmp / name
    shutil.rmtree(f, ignore_errors=True)
    f.mkdir()
    if model:
        shutil.copy(SOURCE, f)
        for extra in ('.rust-costs.json',):
            shutil.copy(SOURCE.with_suffix(extra), f)
        (f / SOURCE.name).with_suffix('.model.json').write_text(json.dumps(notes))
    return f

class Node:
    def __init__(self, name, models, *args, delay=0):
        env = dict(os.environ, LLMMS_TEST_DELAY_MS=str(delay)) if delay else None
        self.p = subprocess.Popen([BIN, 'serve', '--public', '--listen', '/ip4/127.0.0.1/tcp/0', '--models', str(models),
                                   '--memory-mb', '600', *map(str, args)], stdout=subprocess.PIPE,
                                  stderr=open(RUN / f'{name}.log', 'w'), text=True, env=env)
        procs.append(self.p)
        self.lines = queue.Queue()
        threading.Thread(target=lambda: [self.lines.put(l.strip()) for l in self.p.stdout], daemon=True).start()
        self.address = self.wait('LISTENING', 60).split()[1]

    def wait(self, start, seconds=90):
        end = time.time() + seconds
        while time.time() < end:
            try:
                line = self.lines.get(timeout=0.2)
            except queue.Empty:
                continue
            if line.startswith(start):
                return line
        return ''

    def kill(self):
        self.p.kill()
        self.p.wait()

def ctl(address, *args):
    r = subprocess.run([BIN, 'ctl', address, *map(str, args)], capture_output=True, text=True, timeout=200)
    return r.returncode, r.stdout + r.stderr[-300:]

def ask(address, what):
    return ctl(address, 'raw', json.dumps(what))

def same(f):
    return (f / SOURCE.name).exists() and (f / SOURCE.name).read_bytes() == DATA

def stop_all():
    while procs:
        p = procs.pop()
        p.kill()
        p.wait()

try:
    seed = Node('seed', folder('seed'))
    a = Node('a', folder('a', model=True), '--join', seed.address)
    b_models = folder('b')
    b = Node('b', b_models, '--join', seed.address, '--fetch', SHA)
    line = b.wait('FETCH')
    check('a device copies a model file from another', line.startswith('FETCHED') and same(b_models), line)
    check('nothing half-done is left', not list(b_models.glob('*.pieces')), list(b_models.iterdir()))
    code, out = ctl(b.address, 'status')
    check('and offers it on', f'FILE {S}' in out and SHA in out, out)
    c_models = folder('c')
    c = Node('c', c_models, '--join', seed.address, '--fetch', SHA)
    line = c.wait('FETCH')
    check('with two holders, pieces come from both', line.endswith('from 2 devices') and same(c_models), line)
    code, out = ask(a.address, {'Chunk': {'sha256': SHA, 'index': 10 ** 6}})
    check('a piece that does not exist is refused', 'not here' in out, out)
    code, out = ask(a.address, {'Offer': {'sha256': '../../etc/passwd'}})
    check('only checksums of held models are answered', 'not offered' in out, out)
    a.kill()
    code, out = ctl(c.address, 'ask', S, 'Name a colour.', 8)
    check('(asking another device for an answer is for its owner only)', 'only for its owner' in out, out)
    stop_all()

    print('--- not shared')
    seed = Node('seed', folder('seed'))
    a = Node('a', folder('a', model=True, shared=False), '--join', seed.address)
    code, out = ask(a.address, {'Chunk': {'sha256': SHA, 'index': 0}})
    check('pieces of a model that is not shared are refused', 'not offered' in out, out)
    b_models = folder('b')
    b = Node('b', b_models, '--join', seed.address, '--fetch', SHA)
    line = b.wait('FETCH')
    check('so it cannot be copied', 'no device offers' in line and not list(b_models.iterdir()), line)
    stop_all()

    print('--- a holder that lies')
    def liar(name):
        f = folder(name, model=True)
        bad = f / SOURCE.name
        Node('prep', f).kill()                              # writes the checksum notes
        notes = bad.with_suffix('.hashes.json')
        when = bad.stat().st_mtime_ns
        with open(bad, 'r+b') as h:                         # damage the data after the header
            for at in range(8 << 20, len(DATA), 4 << 20):
                h.seek(at)
                h.write(b'\x55' * 64)
        os.utime(bad, ns=(when, when))                      # the notes still look current
        assert notes.exists()
        return f
    seed = Node('seed', folder('seed'))
    Node('liar', liar('liar'), '--join', seed.address)
    b_models = folder('b')
    b = Node('b', b_models, '--join', seed.address, '--fetch', SHA)
    line = b.wait('FETCH')
    check('damaged pieces are not accepted', line.startswith('FETCH-FAILED') and not (b_models / SOURCE.name).exists(), line)
    Node('honest', folder('honest', model=True), '--join', seed.address)
    c_models = folder('c')
    c = Node('c', c_models, '--join', seed.address, '--fetch', SHA)
    line = c.wait('FETCH')
    check('with an honest holder too, the file is right', line.startswith('FETCHED') and same(c_models), line)
    stop_all()

    print('--- holders that leave')
    seed = Node('seed', folder('seed'))
    a = Node('a', folder('a', model=True), '--join', seed.address, delay=600)
    b_models = folder('b')
    b = Node('b', b_models, '--join', seed.address, '--fetch', SHA)
    part = b_models / (SOURCE.name + '.pieces')
    began = time.time()
    while not part.exists() and time.time() - began < 30:
        time.sleep(0.05)
    time.sleep(3)
    a.kill()
    line = b.wait('FETCH', 120)
    check('the only holder leaves: it says so and keeps what arrived', 'no device has the rest' in line and part.exists(), line)
    kept = sum(hashlib.sha256(part.read_bytes()[i:i + (4 << 20)]).digest() == hashlib.sha256(DATA[i:i + (4 << 20)]).digest()
               for i in range(0, len(DATA), 4 << 20))
    check('some pieces, not all', 0 < kept < PIECES, (kept, PIECES))
    b.kill()
    a = Node('a2', folder('a', model=True), '--join', seed.address)
    b = Node('b2', b_models, '--join', seed.address, '--fetch', SHA)
    line = b.wait('FETCH')
    check('a holder returns: the download finishes', line.startswith('FETCHED') and same(b_models), line)
    stop_all()

    seed = Node('seed', folder('seed'))
    a = Node('a', folder('a', model=True), '--join', seed.address, delay=500)
    keeper = Node('k', folder('k', model=True), '--join', seed.address, delay=500)
    b_models = folder('b')
    b = Node('b', b_models, '--join', seed.address, '--fetch', SHA)
    time.sleep(5)
    a.kill()
    line = b.wait('FETCH', 120)
    check('one of two holders leaves: the other supplies the rest', line.startswith('FETCHED') and same(b_models), line)
    stop_all()

    print('--- sharing while downloading')
    seed = Node('seed', folder('seed'))
    a = Node('a', folder('a', model=True), '--join', seed.address, delay=700)
    b_models, c_models = folder('b'), folder('c')
    b = Node('b', b_models, '--join', seed.address, '--fetch', SHA)
    time.sleep(5)
    c = Node('c', c_models, '--join', seed.address, '--fetch', SHA)
    line_b, line_c = b.wait('FETCH', 150), c.wait('FETCH', 150)
    check('a second downloader takes pieces from the first before it has finished',
          line_c.endswith('from 2 devices') and same(b_models) and same(c_models), (line_b, line_c))
    stop_all()

    print('--- Hugging Face and another device at once')
    sys.path.insert(0, str(Path(__file__).parent))
    sys.dont_write_bytecode = True
    import fake_hub
    os.environ['LLMMS_HUB'] = fake_hub.start()
    wanted = '--fetch-both', f'good/SmolLM2-135M-Instruct-GGUF/{fake_hub.NAME}'
    def holder():
        f = folder('h')
        (f / fake_hub.NAME).write_bytes(fake_hub.DATA)
        return f
    count = (len(fake_hub.DATA) + (4 << 20) - 1) // (4 << 20)
    seed = Node('seed', folder('seed'))
    Node('h', holder(), '--join', seed.address)
    b_models = folder('b')
    b = Node('b', b_models, '--join', seed.address, *wanted)
    line = b.wait('FETCH', 150)
    got = b_models / fake_hub.NAME
    check('a download takes pieces from both', line.endswith('and 1 devices') and got.exists()
          and got.read_bytes() == fake_hub.DATA, line)
    from_hub = len([r for r in fake_hub.ranges if r[0].startswith('good/')])
    check('some from Hugging Face, not all', 1 < from_hub < count, (from_hub, count))
    check('nothing half-done is left', not list(b_models.glob('*.pieces*')), list(b_models.iterdir()))
    stop_all()

    seed = Node('seed', folder('seed'))
    b_models = folder('b')
    b = Node('b', b_models, '--join', seed.address, *wanted)
    line = b.wait('FETCH', 150)
    got = b_models / fake_hub.NAME
    check('nobody else has it: from Hugging Face alone', line.endswith('and 0 devices') and got.exists()
          and got.read_bytes() == fake_hub.DATA and not list(b_models.glob('*.pieces*')), line)
    stop_all()

    print('--- a model that reads pictures is copied with its second file')
    seed = Node('seed', folder('seed'))
    f = folder('a', model=True)
    second = os.urandom(5 << 20)
    (f / SOURCE.name).with_suffix('.mmproj').write_bytes(second)
    Node('a', f, '--join', seed.address)
    b_models = folder('b')
    b = Node('b', b_models, '--join', seed.address, '--fetch', SHA)
    line = b.wait('FETCH', 150)
    copy = (b_models / SOURCE.name).with_suffix('.mmproj')
    # The second file here is random bytes: the engine refuses it, after both have arrived.
    check('both files arrive', 'projector' in line and same(b_models) and copy.exists()
          and copy.read_bytes() == second, (line, list(b_models.iterdir())))
finally:
    stop_all()
    shutil.rmtree(tmp, ignore_errors=True)
print('failed:', failed or 'none')
