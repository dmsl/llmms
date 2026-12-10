"""Pack what the Rust node's Select needs into one folder:
minilm.gguf (D2's encoder), libllmms_embed.so (built by build.sh) and select.bin
(attention head, capability prototypes, ModelDB lite table).

select.bin: u64 header length, JSON header, then raw little-endian arrays.
"""
import json, shutil, struct, subprocess, sys
from pathlib import Path
import numpy as np, torch

D = Path('/data/ade3-cache/llmms-node')
OUT = D / 'select'
OUT.mkdir(exist_ok=True)
state = torch.load(D / 'modeldb/scorer.pt', map_location='cpu', weights_only=False)
table = np.load(D / 'modeldb/modeldb.npz')

blob, arrays = bytearray(), {}
def put(name, array, kind):
    a = np.ascontiguousarray(array, dtype=kind)
    arrays[name] = {'offset': len(blob), 'shape': list(a.shape), 'type': a.dtype.name}
    blob.extend(a.tobytes())

for name, tensor in state['head'].items():
    put(name, tensor.numpy(), '<f4')
put('prototypes', np.asarray(state['inputs']), '<f4')
put('scores', table['scores'], '<f8')                    # NaN where not measured
put('parameters', table['parameters'], '<f8')            # NaN where unknown
put('open_weight', table['open_weight'], 'u1')
assert list(state['capabilities']) == [str(c) for c in table['capabilities']]
header = json.dumps({'capabilities': [str(c) for c in table['capabilities']], 'models': [str(m) for m in table['models']],
                     'min_coverage': float(table['min_coverage']), 'arrays': arrays}).encode()
(OUT / 'select.bin').write_bytes(struct.pack('<Q', len(header)) + header + bytes(blob))
shutil.copy(D / 'embed/minilm-d2.gguf', OUT / 'minilm.gguf')
print('wrote', OUT, f'{(OUT / "select.bin").stat().st_size >> 10} KB')
