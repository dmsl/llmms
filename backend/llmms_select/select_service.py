"""LLMMS Select as a FastAPI router, loaded only when it is first used.

In your own backend:
    from llmms_select.select_service import router
    app.include_router(router)                      # or include_router(router, prefix='/llmms')
Or alone (what run.sh does):
    python llmms_select/select_service.py --port 8070

POST /select {"prompt": ...} -> the capabilities the question needs and a ranked shortlist of
                                the models installed in Ollama
GET  /select/status          -> whether the scorer is in memory now

Importing this file loads neither PyTorch nor the model. The first question loads them (a few
seconds); after SELECT_IDLE_UNLOAD seconds without a question they are released.

Environment: OLLAMA_URL (default http://127.0.0.1:11434),
             SELECT_IDLE_UNLOAD (seconds, default 900; 0 = keep loaded)
Needs: fastapi, pydantic, httpx, numpy, torch, transformers

Next to this file, as used in the thesis work and unchanged:
  scorer.pt     the trained D2 scorer (head, capability prototypes, fine-tuned last layer)
  minilm/       the MiniLM encoder it was trained from
  modeldb.npz   ModelDB lite: per model its capability scores, size and open-weight flag
In the thesis Select runs on the querying peer; running it once is a shortcut of the demo.
"""
import ctypes
import gc
import os
import threading
from pathlib import Path

import httpx
import numpy as np
from fastapi import APIRouter, FastAPI, HTTPException
from pydantic import BaseModel, Field

DATA = Path(__file__).resolve().parent
SIZE_PREFERENCE, TOP = 0.25, 5
OLLAMA_URL = os.environ.get('OLLAMA_URL', 'http://127.0.0.1:11434')
IDLE_UNLOAD = float(os.environ.get('SELECT_IDLE_UNLOAD', '900'))
# Ollama's names are not ModelDB's: a short list checked by hand. A model that is not listed can
# still be found and asked, but Select never picks it.
MODELDB_NAMES = {
    'llama3.2:1b': 'meta-llama/Llama-3.2-1B-Instruct',
    'llama3.2:3b': 'meta-llama/Llama-3.2-3B-Instruct',
    'qwen2.5:1.5b': 'Qwen/Qwen2.5-1.5B-Instruct',
    'qwen2.5:3b': 'Qwen/Qwen2.5-3B-Instruct',
    'qwen3.5:2b': 'Qwen/Qwen3.5-2B',
    'smollm2:1.7b': 'HuggingFaceTB/SmolLM2-1.7B-Instruct',
    'stablelm2:1.6b': 'stabilityai/stablelm-2-1_6b-chat',
    'gemma3:1b': 'ext/gemma-3-1b-it',
    'gemma3:4b': 'ext/gemma-3-4b-it',
    'hf.co/mradermacher/GML-Mistral-merged-v1-GGUF:Q4_K_M': 'zyh3826/GML-Mistral-merged-v1',
    'hf.co/mradermacher/L-MChat-7b-GGUF:Q4_K_M': 'Artples/L-MChat-7b',
    'hf.co/QuantFactory/MAmmoTH2-7B-Plus-GGUF:Q4_K_M': 'TIGER-Lab/MAmmoTH2-7B-Plus',
    'hf.co/mradermacher/Monarch-7B-i1-GGUF:Q4_K_M': 'mlabonne/Monarch-7B',
    'hf.co/MaziyarPanahi/Yi-1.5-6B-Chat-GGUF:Q4_K_M': '01-ai/Yi-1.5-6B-Chat',
    'hf.co/bartowski/OpenBioLLM-Llama3-8B-GGUF:Q4_K_M': 'aaditya/Llama3-OpenBioLLM-8B',
}


class Scorer:
    """query -> weight per capability (softmax of the D2 logits)."""
    def __init__(self):
        import torch
        from transformers import AutoModel, AutoTokenizer
        self.torch = torch
        state = torch.load(DATA / 'scorer.pt', map_location='cpu', weights_only=False)   # our own checkpoint
        self.tokenizer = AutoTokenizer.from_pretrained(DATA / 'minilm', local_files_only=True)
        self.encoder = AutoModel.from_pretrained(DATA / 'minilm', local_files_only=True).eval()
        self.encoder.encoder.layer[5].load_state_dict(state['block'])

        class Head(torch.nn.Module):               # attention_head in train_v3_prototype_guided
            def __init__(self, dim=384, width=state['head']['mlp.0.weight'].shape[0]):
                super().__init__()
                self.align_query, self.align_capability = torch.nn.Linear(dim, dim), torch.nn.Linear(dim, dim)
                self.key, self.probe = torch.nn.Linear(dim, dim), torch.nn.Linear(dim, dim)
                self.norm = torch.nn.LayerNorm(4 * dim + 1)
                self.mlp = torch.nn.Sequential(torch.nn.Linear(4 * dim + 1, width), torch.nn.GELU(),
                                               torch.nn.Dropout(0.1), torch.nn.Linear(width, 1))

            def forward(self, h, mask, x):
                s = torch.einsum('btd,cd->bct', self.key(h), self.probe(x)) / h.shape[-1] ** 0.5
                a = s.masked_fill(mask[:, None, :] == 0, float('-inf')).softmax(-1)
                q = self.align_query(torch.einsum('bct,btd->bcd', a, h))
                v = self.align_capability(x)[None].expand(q.shape[0], -1, -1)
                cos = torch.nn.functional.cosine_similarity(q, v, dim=-1)[..., None]
                return self.mlp(self.norm(torch.cat([q, v, q * v, (q - v).abs(), cos], -1))).squeeze(-1)

        self.head = Head()
        self.head.load_state_dict(state['head'])
        self.head.eval()
        self.prototypes = torch.as_tensor(state['inputs'], dtype=torch.float32)
        self.capabilities = list(state['capabilities'])

    def weights(self, query):
        torch = self.torch
        t = self.tokenizer([query], return_tensors='pt', padding=True, truncation=True, max_length=512)
        with torch.no_grad():
            z = self.head(self.encoder(**t).last_hidden_state, t['attention_mask'], self.prototypes)[0]
        return torch.softmax(z.double(), 0).numpy()


class Table:
    """ModelDB lite: per model its capability scores, size and whether its weights are open."""
    def __init__(self):
        d = np.load(DATA / 'modeldb.npz')
        self.models = [str(m) for m in d['models']]
        self.row = {m: i for i, m in enumerate(self.models)}
        self.capabilities = [str(c) for c in d['capabilities']]
        self.measured, self.scores = ~np.isnan(d['scores']), np.nan_to_num(d['scores'].astype(float))
        self.parameters, self.open = d['parameters'], d['open_weight']
        self.min_coverage = float(d['min_coverage'])

    def rank(self, weights, offered):
        """The offered models with enough evidence, best first."""
        w = np.maximum(np.asarray(weights, float), 0.0)
        w = w / w.sum()
        rows = np.array(sorted({self.row[m] for m in offered if m in self.row}), int)
        if not len(rows):
            return []
        coverage = self.measured[rows] @ w
        keep = coverage >= self.min_coverage - 1e-9
        if not keep.any():                      # no model reaches it: rank those with any evidence
            keep = coverage > 0
        rows, coverage = rows[keep], coverage[keep]
        if not len(rows):
            return []
        match = np.round((self.scores[rows] @ w) / np.maximum(coverage, 1e-12), 4)
        qn = (match - match.min()) / (match.max() - match.min()) if match.max() > match.min() else np.ones_like(match)
        size = self.parameters[rows]
        known = ~np.isnan(size)
        lo, hi = (size[known].min(), size[known].max()) if known.any() else (0.0, 1.0)
        scaled = (hi - np.nan_to_num(size, nan=hi)) / (hi - lo) if hi > lo else np.ones_like(size)
        size_term = np.where(known, scaled, np.where(~self.open[rows], 1.0, 0.0))
        final = SIZE_PREFERENCE * size_term + (1 - SIZE_PREFERENCE) * qn
        names = np.array([self.models[i] for i in rows])
        order = np.lexsort((names, -qn, -final))[:TOP]
        return [{'modeldb': str(names[i]), 'score': round(float(final[i]), 4), 'match': round(float(match[i]), 4),
                 'coverage': round(float(coverage[i]), 4),
                 'parameters_b': None if np.isnan(size[i]) else float(size[i])} for i in order]


class Question(BaseModel):
    prompt: str = Field(min_length=1, max_length=4000)


_lock = threading.Lock()      # one load or question at a time
_loaded = None                # (Scorer, Table) once needed
_timer = None


def unload():
    """Release the scorer; the next question loads it again."""
    global _loaded
    with _lock:
        _loaded = None
        gc.collect()
        try:
            ctypes.CDLL('libc.so.6').malloc_trim(0)     # hand freed memory back to the system
        except (OSError, AttributeError):
            pass


def _run(prompt):
    global _loaded, _timer
    with _lock:
        if _timer:
            _timer.cancel()
        if _loaded is None:
            scorer, table = Scorer(), Table()
            if scorer.capabilities != table.capabilities:
                raise RuntimeError('scorer.pt and modeldb.npz do not match')
            _loaded = scorer, table
        scorer, table = _loaded
        weights = scorer.weights(prompt)
        if IDLE_UNLOAD > 0:
            _timer = threading.Timer(IDLE_UNLOAD, unload)
            _timer.daemon = True
            _timer.start()
    return table, weights


router = APIRouter()


# A plain function, so FastAPI runs it in a worker thread and the backend is not blocked.
@router.post('/select')
def select(question: Question):
    try:
        tags = httpx.get(OLLAMA_URL + '/api/tags', timeout=10, trust_env=False).json()['models']
    except (httpx.HTTPError, ValueError, KeyError) as e:
        raise HTTPException(503, 'Ollama not reachable') from e
    installed = [m['name'] for m in tags if 'embed' not in m['name']]
    table, weights = _run(question.prompt)
    offered = {MODELDB_NAMES[t]: t for t in installed if MODELDB_NAMES.get(t) in table.row}
    top = np.argsort(-weights)[:5]
    ranked = table.rank(weights, list(offered))
    return {'capabilities': [{'name': table.capabilities[i], 'weight': round(float(weights[i]), 4)} for i in top],
            'shortlist': [{'model': offered[r['modeldb']], **r} for r in ranked],
            'without_evidence': sorted(t for t in installed if t not in offered.values()),
            'offered': len(offered), 'min_coverage': table.min_coverage, 'size_preference': SIZE_PREFERENCE}


@router.get('/select/status')
def status():
    return {'loaded': _loaded is not None, 'idle_unload_seconds': IDLE_UNLOAD}


if __name__ == '__main__':
    import argparse
    import uvicorn
    p = argparse.ArgumentParser()
    p.add_argument('--port', type=int, default=8070)
    p.add_argument('--ollama', default=OLLAMA_URL)
    args = p.parse_args()
    OLLAMA_URL = args.ollama
    app = FastAPI(docs_url=None, redoc_url=None, openapi_url=None)
    app.include_router(router)
    app.get('/health')(lambda: {'ok': True})
    uvicorn.run(app, host='127.0.0.1', port=args.port)
