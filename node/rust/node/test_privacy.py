"""What each device of a route gets to see of the words. Nodes report it with LLMMS_TEST_SEEN."""
import json, os, re, subprocess, sys
from pathlib import Path
exec((Path(__file__).parent / 'test_lookup.py').read_text().split('class Net')[0])
RUN.mkdir(parents=True, exist_ok=True)
procs = []
S = 'smollm2-135m-instruct-q8_0'
Q = 'Name three planets of our solar system.'

def node(name, *join):
    p = subprocess.Popen([BIN, 'serve', '--listen', '/ip4/127.0.0.1/tcp/0', '--models', str(D / 'models-small'),
                          '--memory-mb', '600', *(['--join', join[0]] if join else [])], stdout=subprocess.PIPE,
                         stderr=open(RUN / f'{name}.log', 'w'), text=True, env=dict(os.environ, LLMMS_TEST_SEEN='1'))
    line = p.stdout.readline()
    assert line.startswith('LISTENING'), (name, line)
    procs.append(p)
    return line.split()[1]

def ctl(address, *args):
    r = subprocess.run([BIN, 'ctl', address, *map(str, args)], capture_output=True, text=True, timeout=200)
    return r.returncode, r.stdout + r.stderr[-300:]

def seen(name, kind):
    return [l for l in (RUN / f'{name}.log').read_text(errors='replace').splitlines() if l.startswith(f'SEEN {kind}')]

def tokens(out):
    m = re.search(r'^TOKENS \[(.*)\]$', out, re.M)
    return [int(x) for x in m[1].split(',')] if m else []

try:
    a = node('a')
    b = node('b', a)
    c = node('c', a)
    whole = node('w', a)
    for address, s, e in ((a, 0, 10), (b, 10, 20), (c, 20, 30), (whole, 0, 30), (a, 20, 30)):
        ctl(address, 'load', S, s, e)

    def generate(first, *route, extra=()):
        return ctl(first, 'generate', S, Q, 20, *[f'{p}@{s}:{e}' for p, s, e in route], *extra)[1]

    reference = tokens(generate(whole, (whole, 0, 30)))
    check('the whole model answers', len(reference) > 5, reference)
    out = generate(a, (a, 0, 10), (b, 10, 20), (c, 20, 30))
    check('three devices give the same words', tokens(out) == reference, out)
    blank = [l.endswith(' 0 not blank') for l in seen('a', 'sends') + seen('b', 'sends')]
    check('the second and third device are sent blanks, not the words', blank and all(blank), seen('b', 'sends')[:3])
    passed = [int(x) for l in seen('b', 'passes') for x in re.findall(r'-?\d+', l.split('back')[1])]
    check('the middle device passes back as many numbers as words were picked', len(passed) >= len(reference), len(passed))
    check('and cannot read them: none of the answer is among them', not set(passed) & set(reference)
          and sum(0 <= x < 49152 for x in passed) <= 1, (passed[:6], reference[:6]))
    check('the answer is still readable where it was asked', 'planet' in out.lower() or 'Mercury' in out, out)

    out = generate(a, (a, 0, 10), (b, 10, 20), (a, 20, 30))
    check('a route that comes back to the first device: same words', tokens(out) == reference, out)
    out = generate(a, (a, 0, 10), (c, 10, 30)) if ctl(c, 'load', S, 10, 30)[1].startswith('OK') else ''
    check('two devices, nobody between: same words', tokens(out) == reference, out)

    warm = ('--temperature', 0.9, '--seed', 7)
    one = tokens(generate(whole, (whole, 0, 30), extra=warm))
    many = tokens(generate(a, (a, 0, 10), (b, 10, 20), (c, 20, 30), extra=warm))
    check('with sampling and the same seed, split = whole', one and one == many and one != reference, (one, many))
    before = len(seen('b', 'sends'))
    check('and the words are still not sent on', all(l.endswith(' 0 not blank') for l in seen('b', 'sends')[before - 10:]))

    guessed = tokens(generate(a, (a, 0, 10), (b, 10, 20), (c, 20, 30), extra=('--guess', 8)))
    check('guessing ahead (which does send words on) gives the same words', guessed == reference, guessed)

    key = list(range(32))
    first = ctl(c, 'raw', json.dumps({'Secret': {'session': 99, 'key': key}}))[1]
    again = ctl(c, 'raw', json.dumps({'Secret': {'session': 99, 'key': key[::-1]}}))[1]
    check('a key for an answer cannot be replaced by someone else', first.startswith('OK') and 'cannot be taken' in again, (first, again))
    check('all nodes still running', all(p.poll() is None for p in procs))
finally:
    for p in procs:
        p.kill()
        p.wait()
print('failed:', failed or 'none')
