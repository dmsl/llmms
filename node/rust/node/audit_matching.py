"""How do popular Hugging Face GGUF repositories map to ModelDB? Asks the node about live
search results (needs the internet; a report, not a pass/fail test)."""
import json, re, struct, subprocess, urllib.request
from pathlib import Path

raw = Path('/data/ade3-cache/llmms-node/select/select.bin').read_bytes()
table = json.loads(raw[8:8 + struct.unpack('<Q', raw[:8])[0]])['models']
known = {m.lower(): m for m in table}

def get(url):
    return json.load(urllib.request.urlopen(urllib.request.Request(url, headers={'User-Agent': 'llmms-node'}), timeout=30))

BIN = '/data/ade3-cache/llmms-node/build/target-node/release/llmms-node'

def match(repo, tags):
    """The node's own rule (`files --select`), and what the repository states as origin."""
    base = []
    for t in tags:
        if t.startswith('base_model:'):
            t = t[len('base_model:'):]
            if t.startswith('quantized:') or ':' not in t:
                base.append(t.removeprefix('quantized:'))
    out = subprocess.run([BIN, 'files', repo, '--select', '/data/ade3-cache/llmms-node/select'], capture_output=True,
                         text=True, timeout=60).stdout
    found = re.search(r'^MODELDB (.*)$', out, re.M)
    return (found and found[1]) or None, base

seen = {}
for words in ('', 'instruct', 'qwen', 'llama', 'gemma', 'mistral', 'phi', 'smollm', 'deepseek', 'granite'):
    for m in get(f'https://huggingface.co/api/models?filter=gguf&sort=downloads&limit=15&search={words}'):
        seen.setdefault(m['id'], None)
hit, miss = [], []
for repo in list(seen):
    d = get(f'https://huggingface.co/api/models/{repo}')
    got, base = match(repo, d.get('tags', []))
    (hit if got else miss).append((repo, got, base))
print(f'repositories {len(seen)} | matched {len(hit)} | not matched {len(miss)}')
print('--- matched')
for repo, got, _ in hit:
    print(f'{repo}  ->  {got}')
print('--- not matched: why')
for repo, _, base in miss:
    if not base:
        why = 'uploader names no origin'
    elif not any(b.lower() in known for b in base):
        short = base[0].rsplit('/', 1)[-1].lower()
        near = [k for k in table if k.lstrip('*').rsplit('/', 1)[-1].lower() == short]
        why = f'origin {base[0]} not in ModelDB' + (f' (but has {near[:3]})' if near else '')
    else:
        why = f'repository name adds more than packaging to {base[0]}'
    print(f'{repo}: {why}')
print('ModelDB entries:', len(table), '| written with owner/name:', sum('/' in m for m in table))
