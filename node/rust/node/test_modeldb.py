"""ModelDB lite: (1) is the packed table what the full catalogue says today (read only)?
(2) does the Rust ranking agree with the benchmark's own ranker, edge cases included?"""
import ast, json, os, subprocess, sys, sqlite3
from pathlib import Path
import numpy as np

D = Path('/data/ade3-cache/llmms-node')
REPO = Path('/home/ade3/llmedge_master_thesis')
OUT = D / 'zoo-test'
failed = []

def check(name, ok, detail=''):
    print('ok  ' if ok else 'FAIL', name, '' if ok else str(detail)[:600], flush=True)
    if not ok:
        failed.append(name)

sys.dont_write_bytecode = True
# ---- (1) a fresh export from the catalogue against what the node ships ----
src = (D / 'node/export_modeldb.py').read_text().replace("OUT = Path(os.environ.get('LLMMS_HOME', '/data/ade3-cache/llmms-node')) / 'modeldb'",
                                                       f"OUT = Path({str(OUT / 'fresh')!r})")
src = src.replace("    shutil.copyfile(root / SCORER, OUT / 'scorer.pt')\n", '')
ns = {'__name__': 'export', '__file__': str(D / 'node/export_modeldb.py')}
exec(compile(src, 'export', 'exec'), ns)
ns['main']()
fresh = np.load(OUT / 'fresh/modeldb.npz')

raw = (D / 'select/select.bin').read_bytes()
n = int.from_bytes(raw[:8], 'little')
header, data = json.loads(raw[8:8 + n]), raw[8 + n:]
def array(name, kind):
    a = header['arrays'][name]
    return np.frombuffer(data, kind, int(np.prod(a['shape'])), a['offset']).reshape(a['shape'])
scores, params, opened = array('scores', '<f8'), array('parameters', '<f8'), array('open_weight', 'u1').astype(bool)
check('same models and capabilities as the catalogue',
      header['models'] == [str(m) for m in fresh['models']] and header['capabilities'] == [str(c) for c in fresh['capabilities']])
check('same scores, including which are missing', np.array_equal(scores, fresh['scores'].astype(float), equal_nan=True))
check('same sizes and open-weight flags', np.array_equal(params, fresh['parameters'], equal_nan=True) and np.array_equal(opened, fresh['open_weight']))
print(f'      {len(header["models"])} models x {len(header["capabilities"])} capabilities, '
      f'{(~np.isnan(scores)).sum()} measured scores')

# ---- (2) the Rust ranking against the benchmark ranker ----
tree = ast.parse((REPO / '4-benchmarks/run_selection_benchmark.py').read_text())
space = {'np': np, 'Any': None, 'sqlite3': None, 'MIN_COVERAGE': header['min_coverage']}
exec(compile(ast.Module([x for x in tree.body if isinstance(x, ast.ClassDef) and x.name == 'Ranker'], []), 'ranker', 'exec'), space)
models, rows = header['models'], {m: i for i, m in enumerate(header['models'])}
rng = np.random.default_rng(5)
unknown_size = [i for i in range(len(models)) if np.isnan(params[i])]
cases = []
for trial in range(3000):
    kind = trial % 6
    size = int(rng.integers(1, 5)) if kind == 0 else int(rng.integers(3, 300))
    pool = rng.choice(len(models), size, replace=False)
    if kind == 1 and unknown_size:                         # many models of unknown size
        pool = np.unique(np.concatenate([pool[:5], rng.choice(unknown_size, min(20, len(unknown_size)), replace=False)]))
    w = rng.random(19) ** (1 if kind != 2 else 12)
    if kind == 3:                                          # one capability only
        w = np.eye(19)[rng.integers(19)]
    cases.append({'weights': (w / w.sum()).tolist(), 'offered': [models[i] for i in pool],
                  'size_preference': float(rng.choice([0, 0.25, 0.5, 1, rng.random()]))})
extra = [{'weights': [1 / 19] * 19, 'offered': [], 'size_preference': 0.25},
         {'weights': [1 / 19] * 19, 'offered': ['no/such-model'], 'size_preference': 0.25},
         {'weights': [1 / 19] * 19, 'offered': [models[0], models[0], 'no/such-model'], 'size_preference': 0.25}]
(OUT / 'cases.json').write_text(json.dumps(cases + extra))
engine = D / 'vendor/runtime/meshllm-native-runtime-linux-x86_64-cpu/lib'
env = dict(os.environ, LLMMS_ENGINE=str(engine), LD_LIBRARY_PATH=f'{engine}:{D}/vendor/syslib/usr/lib/x86_64-linux-gnu')
r = subprocess.run([str(D / 'build/target-node/release/llmms-node'), 'rank', '--select', str(D / 'select'), str(OUT / 'cases.json')],
                   capture_output=True, text=True, env=env, check=True)
rust = [json.loads(l) for l in r.stdout.splitlines() if l.startswith('[')]
assert len(rust) == len(cases) + len(extra)

ref = space['Ranker'].__new__(space['Ranker'])
differ, empty, worst = [], 0, 0.0
for i, (case, mine) in enumerate(zip(cases, rust)):
    pool = sorted(case['offered'])
    idx = [rows[m] for m in pool]
    lam = case['size_preference']
    ref.memory, ref.quality, ref.min_coverage = lam, 1 - lam, header['min_coverage']
    ref.names, ref.measured, ref.perf0 = np.array(pool), ~np.isnan(scores[idx]), np.nan_to_num(scores[idx])
    ref.size_arr, ref.closed_arr = params[idx], ~opened[idx]
    theirs = [x['model_id'] for x in ref.pick(np.array(case['weights']), 5)]
    empty += not theirs
    if theirs != [m for m, _ in mine]:
        differ.append((i, i % 6, theirs, [m for m, _ in mine]))
check(f'same top five as the benchmark ranker in {len(cases)} random cases', not differ, f'{len(differ)} differ, first {differ[:1]}')
print(f'      of these, {empty} cases had no eligible model')
check('nothing offered, or unknown names only, gives an empty list', rust[-3] == [] and rust[-2] == [], rust[-3:-1])
check('a model offered twice is listed once', len(rust[-1]) <= 1, rust[-1])
print('failed:', failed or 'none')
