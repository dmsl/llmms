"""Word-by-word output, continuing after a death, sampling, and guessing words ahead."""
import http.client, json, os, re, shutil, subprocess, sys, threading, time
from pathlib import Path
exec((Path(__file__).parent / 'test_lookup.py').read_text().split('shutil.rmtree(RUN')[0])
RUN.mkdir(parents=True, exist_ok=True)
S, PORT = 'models-small', 18791
API = ['--api', f'127.0.0.1:{PORT}']
STORY = 'Write a very long story about the sea.'
REPEAT = 'Repeat this exactly, twice: The old stone bridge over the river was built by the old stone masons of the river town.'
CODE = 'Write Python functions add_one, add_two and add_three, each with the same docstring style.'

def post(body, on_word=None):
    """(status, text, last event or reply, arrival time of each piece)"""
    c = http.client.HTTPConnection('127.0.0.1', PORT, timeout=300)
    c.request('POST', '/v1/chat/completions', json.dumps(body), {'Content-Type': 'application/json'})
    r = c.getresponse()
    if r.status != 200 or not body.get('stream'):
        data = json.loads(r.read())
        text = data['choices'][0]['message']['content'] if r.status == 200 else None
        return r.status, text, data, []
    text, times, last, done = '', [], None, False
    for line in r:
        line = line.decode().strip()
        if not line.startswith('data:'):
            continue
        data = line[5:].strip()
        if data == '[DONE]':
            done = True
            break
        last = json.loads(data)
        piece = last.get('choices', [{}])[0].get('delta', {}).get('content')
        if piece:
            text += piece
            times.append(time.time())
            if on_word:
                on_word(len(times))
    last = dict(last or {}, complete=done)
    return 200, text, last, times

def body(q, model=SMALL, n=60, **kw):
    return dict(model=model, messages=[{'role': 'user', 'content': q}], max_tokens=n, **kw)

print('--- word by word')
with Net([(900, S)], asker_args=API) as net:
    _, whole, plain, _ = post(body(STORY, n=300))
    started = time.time()
    code, text, last, times = post(body(STORY, n=300, stream=True))
    end = time.time()
    check('streamed text equals the text given at once', code == 200 and text == whole, (text[-100:], whole[-100:]))
    check('it arrives in many pieces, spread over the writing', len(times) > 20 and times[0] - started < (end - started) / 3
          and times[-1] - times[0] > (end - started) / 3, (len(times), times and times[0] - started, end - started))
    check('the stream ends with the finish reason, usage and [DONE]', last['complete'] and last['choices'][0]['finish_reason']
          and last['usage']['completion_tokens'] == plain['usage']['completion_tokens'], last)
    print(f'      {len(times)} pieces, first after {times[0] - started:.2f} s of {end - started:.2f} s')
    for q in ['Write the Greek alphabet in Greek letters.', 'Say hello in Japanese, Russian and with emoji.']:
        _, a, _, _ = post(body(q))
        _, b, _, _ = post(body(q, stream=True))
        check(f'characters of several bytes stream unbroken ({q[:30]})', a == b and '�' not in b, (a, b))
    code, text, last, _ = post(body('word ' * 3000, stream=True))
    check('an error before the first word is an ordinary error', code == 400, (code, text, last))
    code, text, _, _ = post(body('hi', n=0, stream=True))
    check('a stream with nothing to say still ends', code == 200 and text == '', (code, text))
    # reference for the deaths below
    _, story, _, _ = post(body(STORY, n=220))

print('--- a peer dies while writing')
for which, stream in (('later', True), ('first', True), ('later', False), ('first', False)):
    with Net([(90, S)] * 4, asker_args=API) as net:
        _, _, r, _ = post(body('hi', n=4))
        route = [net.id[p] for p, _, _ in r['llmms']['route']]
        victim = route[0] if which == 'first' else route[-1]
        killed = []
        seen = []
        def kill(n=0):
            if n >= 25 and not killed:
                killed.append(n)
                net.kill(victim)
        def word(n):
            seen.append(n)
            kill(n)
        if stream:
            code, text, last, times = post(body(STORY, n=220, stream=True), word)
            ok = code == 200 and last['complete'] and 'llmms' in last
        else:
            timer = threading.Timer(0.8, kill, (25,))
            timer.start()
            code, text, last, _ = post(body(STORY, n=220))
            ok = code == 200
        info = last.get('llmms', {})
        label = f'{which} peer of the route dies, {"streaming" if stream else "answer at once"}'
        # Words written before the death stay; later ones may differ by rounding (read in one go).
        same = len(os.path.commonprefix([text or '', story]))
        full = ok and (last.get('usage') or {}).get('completion_tokens') == 220
        check(f'{label}: a full answer that keeps the words written before', full and killed and info.get('failed')
              and same >= 60, (code, killed, info.get('failed'), same, text and text[-80:], last if not ok else ''))
        print(f'      identical to the undisturbed answer for {same} of {len(story)} characters')
        if stream and ok:
            gaps = [b - a for a, b in zip(times, times[1:])]
            print(f'      longest pause {max(gaps):.2f} s')

print('--- sampling')
with Net([(900, S)], asker_args=API) as net:
    q = body(STORY, n=50, temperature=0.9, seed=7)
    a, b = post(q)[1], post(q)[1]
    c = post(body(STORY, n=50, temperature=0.9, seed=8))[1]
    greedy = post(body(STORY, n=50))[1]
    check('the same seed gives the same words', a == b, (a, b))
    check('another seed gives other words', a != c and a != greedy, (a, c, greedy))
    check('temperature 0 is the plain most likely word', post(body(STORY, n=50, temperature=0))[1] == greedy)
    check('sampled answers stream the same', post(dict(q, stream=True))[1] == a)
    for bad in (dict(temperature=-1), dict(temperature=99), dict(temperature=1, top_p=0), dict(temperature=1, top_k=-5)):
        code, _, r, _ = post(body('hi', **bad))
        check(f'bad values are refused: {bad}', code == 400, (code, r))
    seeded = a
with Net([(90, S)] * 4, asker_args=API) as net:
    code, text, r, _ = post(body(STORY, n=50, temperature=0.9, seed=7))
    check('split over peers, the same seed gives the same words', code == 200 and len(r['llmms']['route']) > 1 and text == seeded,
          (text, seeded))

print('--- guessing words ahead (must never change the words)')
def compare(net, model, questions, n=80):
    wrong, tried, right = [], 0, 0
    for q in questions:
        a = net.ask(models=model, q=q, n=n)
        code, out = net.ctl('asker0', 'ask', model, q, n, '--guess', 8)
        tokens = (re.findall('^TOKENS (.*)$', out, re.M) or [None])[0]
        g = re.findall(r'^GUESSED (\d+) right (\d+)$', out, re.M)
        tried += int(g[0][0]) if g else 0
        right += int(g[0][1]) if g else 0
        if not a['ok'] or code or a['tokens'] != tokens:
            wrong.append((q[:30], a['tokens'], tokens, out[-400:] if code else ''))
    return wrong, tried, right

QUESTIONS = [REPEAT, CODE, STORY, Q, 'Count from 1 to 40, separated by commas.']
for label, peers in (('one holder', [(900, S)]), ('split over peers', [(60, S)] * 5)):
    with Net(peers) as net:
        wrong, tried, right = compare(net, SMALL, QUESTIONS)
        check(f'{label}: same words with guessing', not wrong and tried > 0 and right > 0, wrong[:1] or (tried, right))
        print(f'      guesses {tried}, right {right}')
        wrong, _, _ = compare(net, SMALL, [REPEAT], n=1)
        wrong += compare(net, SMALL, [REPEAT], n=2)[0] + compare(net, SMALL, [REPEAT], n=11)[0]
        check(f'{label}: same words at very short word limits', not wrong, wrong[:1])

ROUNDING = {'deepseek', 'granite'}
zoo = sorted(p for p in (D / 'zoo').iterdir() if p.is_dir())
for folder in zoo + [D / 'models-llama']:
    gguf = next(folder.glob('*.gguf'))
    name, size = gguf.stem.lower(), gguf.stat().st_size >> 20
    for label, peers in (('whole', [(size + 600, folder.relative_to(D))]), ('split', [(size * 2 // 5 + 60, folder.relative_to(D))] * 4)):
        with Net(peers) as net:
            wrong, tried, right = compare(net, name, [REPEAT, CODE, 'Count from 1 to 40, separated by commas.'], n=60)
            if folder.name in ROUNDING:
                # Words computed several at once round differently, which changes some picks on these.
                check(f'{folder.name} {label}: answers with guessing (words may differ)', all(w[2] for w in wrong), wrong[:1])
                print(f'      {len(wrong)} of 3 answers differ from word-by-word')
            else:
                check(f'{folder.name} {label}: same words with guessing', not wrong, wrong[:1])
            print(f'      guesses {tried}, right {right}')

print('--- guessing with peers 40 ms away')
os.environ['LLMMS_TEST_DELAY_MS'] = '40'
with Net([(60, S)] * 5) as net:
    net.ask(q=Q, n=4)
    for q, label in ((REPEAT, 'repeating text'), (CODE, 'code'), (STORY, 'a story')):
        per = []
        for guess in (0, 8):
            out = net.ctl('asker0', 'ask', SMALL, q, 100, '--guess', guess)[1]
            per.append(float(re.search(r'per_token_ms ([\d.]+)', out)[1]))
        print(f'      {label}: {per[0]:.0f} ms per word without guessing, {per[1]:.0f} ms with')
del os.environ['LLMMS_TEST_DELAY_MS']
left = subprocess.run(['pgrep', '-c', '-f', '[l]lmms-node serve'], capture_output=True, text=True).stdout.strip()
check('no node left running', left == '0', left)
print('failed:', failed or 'none')
