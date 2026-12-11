"""Downloading models (against the stand-in in fake_hub.py) and what the share switch means."""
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
folder = tmp / 'models'
folder.mkdir()
S = fake_hub.NAME[:-5].lower()
OWNER = '/SmolLM2-135M-Instruct-GGUF'

def run(*args):
    r = subprocess.run([BIN, *map(str, args)], capture_output=True, text=True, timeout=300)
    return r.returncode, r.stdout + r.stderr[-600:]

def get(repo, name=fake_hub.NAME, *more):
    return run('download', repo, name, '--models', folder, *more)

def clean():
    for f in folder.iterdir():
        f.unlink()

def node(name, models, *args):
    p = subprocess.Popen([BIN, 'serve', '--listen', '/ip4/127.0.0.1/tcp/0', *(['--models', str(models)] if models else []),
                          *map(str, args)], stdout=subprocess.PIPE, stderr=open(RUN / f'{name}.log', 'w'), text=True)
    line = p.stdout.readline()
    assert line.startswith('LISTENING'), (name, line, (RUN / f'{name}.log').read_text()[-500:])
    procs.append(p)
    return p, line.split()[1]

try:
    code, out = run('search', 'smollm2')
    check('search lists repositories', code == 0 and f'REPO good{OWNER}' in out and 'junk' not in out, out)
    code, out = run('files', 'good' + OWNER)
    listed = re.findall(r'^FILE (\S+)', out, re.M)
    check('only whole model files with plain names and a checksum are offered', listed == [fake_hub.NAME], out)
    for bad in ('../x', 'a/b/c', 'noslash', 'a/..'):
        code, out = run('files', bad)
        check(f'"{bad}" is not a repository name', code != 0 and 'not a repository name' in out, out)

    code, out = get('good' + OWNER, fake_hub.NAME, '--select', D / 'select')
    saved = folder / fake_hub.NAME
    check('a download arrives complete', code == 0 and saved.read_bytes() == fake_hub.DATA, out[-400:])
    check('and is matched to its ModelDB name', json.loads(saved.with_suffix('.model.json').read_text())['catalog_id']
          == 'HuggingFaceTB/SmolLM2-135M-Instruct')
    code, out = get('good' + OWNER)
    check('a file already here is not fetched again', code != 0 and 'already here' in out, out)
    clean()
    code, out = get('tuned/Pirate-Talker-GGUF', 'Pirate-' + fake_hub.NAME, '--select', D / 'select')
    check('a retrained model is not given the original\'s test results', code == 0
          and 'catalog_id' not in json.loads((folder / f'Pirate-{fake_hub.NAME}').with_suffix('.model.json').read_text()), out[-400:])
    clean()

    code, out = get('seeing' + OWNER)
    reader = saved.with_suffix('.mmproj')
    check('a model that reads pictures comes with its second file', code == 0 and reader.is_file()
          and reader.read_bytes() == fake_hub.DATA, out[-400:])
    reader.unlink(missing_ok=True)
    clean()

    code, out = get('broken' + OWNER)
    part = folder / (fake_hub.NAME + '.part')
    have = part.stat().st_size if part.exists() else 0
    check('a broken connection keeps what arrived', code != 0 and 0 < have < len(fake_hub.DATA)
          and not (folder / fake_hub.NAME).exists(), (out, have))
    fake_hub.ranges.clear()
    code, out = get('broken' + OWNER)
    check('trying again continues from there, and the file is right',
          code == 0 and fake_hub.ranges[0][1] == have and (folder / fake_hub.NAME).read_bytes() == fake_hub.DATA,
          (out, have, fake_hub.ranges[:2]))
    clean()
    code, out = get('damaged' + OWNER)
    check('a damaged file is refused and removed', code != 0 and 'wrong checksum' in out and not list(folder.iterdir()), out)
    code, out = get('huge' + OWNER)
    check('a file larger than the disk is refused before fetching', code != 0 and 'not enough disk space' in out, out)
    code, out = get('good' + OWNER, '../escape.gguf')
    check('a file name that leaves the folder is refused', code != 0 and not (tmp / 'escape.gguf').exists(), out)

    print('--- sharing')
    clean()
    get('good' + OWNER)
    notes = (folder / fake_hub.NAME).with_suffix('.model.json')
    key = tmp / 'net.key'
    run('keygen', key)

    def pair(shared, *mode):
        notes.write_text(json.dumps({'shared': shared}))
        a, address = node('owner', folder, '--memory-mb', 600, *mode)
        b, other = node('other', None, '--join', address, *mode)
        time.sleep(2)
        return a, b, address, other

    def ctl(address, *args, mode):
        extra = ['--network-key', key] if '--network-key' in mode else []
        return run('ctl', *extra, address, *args)

    for label, mode in (('private network', ['--network-key', key]), ('open network', ['--public'])):
        a, b, address, other = pair(False, *mode)
        code, out = ctl(address, 'status', mode=mode)
        check(f'{label}: others do not see a model that is not shared', code == 0 and 'FILE' not in out, out)
        code, out = ctl(address, 'load', S, 0, 30, mode=mode)
        check(f'{label}: others cannot load it', code != 0 and 'no file for' in out, out)
        route = f'{address}@0:30'
        code, out = ctl(address, 'generate', S, 'hi', 4, route, mode=mode)
        check(f'{label}: others cannot make it answer', code != 0 and 'no file for' in out, out)
        if mode[0] == '--network-key':
            code, out = ctl(address, 'ask', S, 'Name a colour.', 8, mode=mode)
            check('its owner still uses it', code == 0 and 'TEXT' in out, out)
            code, out = ctl(address, 'status', mode=mode)
            check('and others see no part of it while it is loaded', 'HELD' not in out and 'FILE' not in out, out)
            code, out = ctl(other, 'ask', S, 'Name a colour.', 8, mode=mode)
            check('another device cannot get answers from it', code != 0 and 'no peer offers' in out, out)
        for p in (a, b):
            p.kill()
            p.wait()
        a, b, address, other = pair(True, *mode)
        code, out = ctl(address, 'status', mode=mode)
        check(f'{label}: shared, others see it', f'FILE {S}' in out, out)
        if mode[0] == '--network-key':
            code, out = ctl(other, 'ask', S, 'Name a colour.', 8, mode=mode)
            check('and another device gets answers from it', code == 0 and 'TEXT' in out, out)
        for p in (a, b):
            p.kill()
            p.wait()
    print('--- versions and names')
    for p in procs:
        p.kill()
        p.wait()
    def holding(name, file_name, change=False, **about):
        f = tmp / name
        f.mkdir()
        data = bytearray(fake_hub.DATA)
        if change:
            data[-100] ^= 1                              # another version: same name, other bytes
        (f / file_name).write_bytes(data)
        (f / file_name).with_suffix('.model.json').write_text(json.dumps(about))
        return f
    _, seed = node('seed', None, '--public')
    join = ['--public', '--memory-mb', 600, '--join', seed]
    one = holding('v1', fake_hub.NAME)
    many = [holding(f'v2{i}', fake_hub.NAME, change=True) for i in range(2)]
    ids = {}
    for name, f in (('single', one), ('first', many[0]), ('second', many[1])):
        ids[name] = node(name, f, *join)[1].rsplit('/', 1)[1]
    _, asker = node('asker', None, '--join', seed)
    time.sleep(3)
    used = []
    for _ in range(3):
        code, out = run('ctl', asker, 'ask', S, 'Name a colour.', 6)
        used += re.findall(r'^ROUTE (\S+)', out, re.M)
    check('two versions under one name: the more widely held one is used, never mixed',
          len(used) >= 3 and set(used) <= {ids['first'], ids['second']}, (used, ids, out))

    for p in procs:
        p.kill()
        p.wait()
    about = {'catalog_id': 'HuggingFaceTB/SmolLM2-135M-Instruct'}
    _, seed = node('seed2', None)
    node('x', holding('x', 'alpha.gguf', **about), '--memory-mb', 600, '--join', seed)
    node('y', holding('y', 'beta.gguf', **about), '--memory-mb', 600, '--join', seed)
    _, asker = node('asker2', None, '--join', seed, '--select', D / 'select')
    time.sleep(3)
    code, out = run('ctl', asker, 'ask', 'auto', 'What is 17 multiplied by 23? Answer with the number.', 6)
    check('two files of the same ModelDB model are both candidates',
          {'alpha', 'beta'} <= set(re.findall(r'^RANKED (\S+)', out, re.M)), out)
finally:
    for p in procs:
        p.kill()
        p.wait()
    shutil.rmtree(tmp, ignore_errors=True)
print('failed:', failed or 'none')
