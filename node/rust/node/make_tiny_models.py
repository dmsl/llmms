"""Tiny random models that the real engine can run: SmolLM2's tokenizer, llama layers of a
few thousand weights. Answers are nonsense, but split and whole must give the same words."""
import json, os, sys
from pathlib import Path
import numpy as np
sys.path.insert(0, '/data/ade3-cache/llmms-node/embed/llama.cpp/gguf-py')
from gguf import GGUFReader, GGUFValueType, GGUFWriter

SOURCE = '/data/ade3-cache/llmms-node/models/SmolLM2-135M-Instruct-Q8_0.gguf'

def make(path, catalog_id, layers, width, seed):
    source = GGUFReader(SOURCE)
    rng = np.random.default_rng(seed)
    w = GGUFWriter(path, 'llama')
    for field in source.fields.values():
        if not field.name.startswith('tokenizer.'):
            continue
        kind, value = field.types[0], field.contents()
        if kind == GGUFValueType.ARRAY:
            w.add_array(field.name, value)
        elif kind == GGUFValueType.STRING:
            w.add_string(field.name, value)
        elif kind == GGUFValueType.BOOL:
            w.add_bool(field.name, value)
        else:
            w.add_uint32(field.name, value)
    vocabulary = len(source.fields['tokenizer.ggml.tokens'].contents())
    heads = 2
    w.add_context_length(8192)
    w.add_embedding_length(width)
    w.add_block_count(layers)
    w.add_feed_forward_length(2 * width)
    w.add_head_count(heads)
    w.add_head_count_kv(heads)
    w.add_rope_dimension_count(width // heads)
    w.add_layer_norm_rms_eps(1e-5)
    w.add_vocab_size(vocabulary)
    def random(*shape):
        return (rng.standard_normal(shape) * (width ** -0.5)).astype(np.float32)
    ones = np.ones(width, np.float32)
    w.add_tensor('token_embd.weight', random(vocabulary, width))
    for i in range(layers):
        for name in ('attn_q', 'attn_k', 'attn_v', 'attn_output'):
            w.add_tensor(f'blk.{i}.{name}.weight', random(width, width))
        w.add_tensor(f'blk.{i}.ffn_gate.weight', random(2 * width, width))
        w.add_tensor(f'blk.{i}.ffn_up.weight', random(2 * width, width))
        w.add_tensor(f'blk.{i}.ffn_down.weight', random(width, 2 * width))
        w.add_tensor(f'blk.{i}.attn_norm.weight', ones)
        w.add_tensor(f'blk.{i}.ffn_norm.weight', ones)
    w.add_tensor('output_norm.weight', ones)
    w.write_header_to_file()
    w.write_kv_data_to_file()
    w.write_tensors_to_file()
    w.close()
    Path(path).with_suffix('.model.json').write_text(json.dumps({'catalog_id': catalog_id}))
    Path(path).with_suffix('.rust-costs.json').write_text(json.dumps({'prompt_s': width * 1e-7, 'token_s': width * 1e-6}))
