"""Rust Select against (a) Python with the same llama.cpp token vectors, which should agree
almost exactly, and (b) the original PyTorch D2, which is the reference."""
import ctypes, json, os, subprocess, sys
from pathlib import Path
import numpy as np, torch
D = Path('/data/ade3-cache/llmms-node')
sys.path.insert(0, str(D / 'node'))
from select_local import Scorer, Table

questions = json.loads((D / 'embed/questions.json').read_text())
r = subprocess.run([str(D / 'build/target-node/release/llmms-node'), 'select', '--select', str(D / 'select'),
                    str(D / 'embed/questions.json')], capture_output=True, text=True, check=True)
rust = [json.loads(l) for l in r.stdout.splitlines() if l.startswith('{')]
assert len(rust) == len(questions), (len(rust), len(questions))

lib = ctypes.CDLL(str(D / 'select/libllmms_embed.so'))
lib.llmms_embed_open.restype = ctypes.c_void_p
lib.llmms_embed.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_int, ctypes.POINTER(ctypes.c_float), ctypes.c_int]
handle = lib.llmms_embed_open(str(D / 'select/minilm.gguf').encode(), 4)
buffer = np.zeros(512 * 384, np.float32)
scorer, table = Scorer(), Table()
torch.set_num_threads(4)

def same_vectors(q):
    data = q.replace('\0', '')[:20000].encode()
    n = lib.llmms_embed(handle, data, len(data), buffer.ctypes.data_as(ctypes.POINTER(ctypes.c_float)), len(buffer))
    h = torch.from_numpy(buffer[:n * 384].reshape(1, n, 384).copy())
    with torch.no_grad():
        z = scorer.head(h, torch.ones(h.shape[:2], dtype=torch.long), scorer.prototypes)[0]
    return torch.softmax(z.double(), 0).numpy()

for name, weights_of in (('Python on the same llama.cpp vectors', same_vectors), ('original PyTorch D2', scorer.weights)):
    worst, top1, top5 = 0.0, 0, 0
    for q, mine in zip(questions, rust):
        w = weights_of(q)
        worst = max(worst, float(np.abs(w - np.array(mine['weights'])).max()))
        top = [x[0] for x in table.rank(w, table.models)]
        top1 += top[:1] == mine['top'][:1]
        top5 += top == mine['top']
    print(f'Rust vs {name}: largest weight difference {worst:.2e} | same best model {top1}/{len(questions)} '
          f'| same top five {top5}/{len(questions)}')
print(f"Rust time per question, median {1000 * np.median([x['seconds'] for x in rust]):.1f} ms")
