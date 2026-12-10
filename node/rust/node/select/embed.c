/* One vector per token from a BERT-type GGUF, through llama.cpp's own C interface.
 * Skippy's embedding call returns one vector per text; the attention head needs all. */
#include <stdlib.h>
#include <string.h>
#include "llama.h"
#include "ggml-backend.h"

#define MAX_TOKENS 512

/* A Windows library shows only what is marked; elsewhere everything is visible anyway. */
#ifdef _WIN32
#define SHARED __declspec(dllexport)
#else
#define SHARED
#endif

struct llmms_embedder {
    struct llama_model *model;
    struct llama_context *context;
};

SHARED struct llmms_embedder *llmms_embed_open(const char *path, int threads) {
    ggml_backend_load_all();
    llama_backend_init();
    struct llama_model_params mp = llama_model_default_params();
    mp.n_gpu_layers = 0;
    struct llama_model *model = llama_model_load_from_file(path, mp);
    if (!model) return NULL;
    struct llama_context_params cp = llama_context_default_params();
    cp.n_ctx = cp.n_batch = cp.n_ubatch = MAX_TOKENS;
    cp.n_threads = cp.n_threads_batch = threads;
    cp.embeddings = true;
    cp.pooling_type = LLAMA_POOLING_TYPE_NONE;
    struct llama_context *context = llama_init_from_model(model, cp);
    if (!context) { llama_model_free(model); return NULL; }
    struct llmms_embedder *e = malloc(sizeof *e);
    e->model = model;
    e->context = context;
    return e;
}

SHARED int llmms_embed_width(const struct llmms_embedder *e) { return llama_model_n_embd(e->model); }

/* Writes tokens x width floats to out; returns the number of tokens, or a negative error.
 * A text that is too long keeps its first tokens and the closing token. */
SHARED int llmms_embed(struct llmms_embedder *e, const char *text, int length, float *out, int capacity) {
    const struct llama_vocab *vocab = llama_model_get_vocab(e->model);
    int wanted = -llama_tokenize(vocab, text, length, NULL, 0, true, true);
    if (wanted <= 0) return -1;
    llama_token *tokens = malloc(sizeof *tokens * wanted);
    int n = llama_tokenize(vocab, text, length, tokens, wanted, true, true);
    if (n <= 0) { free(tokens); return -1; }
    if (n > MAX_TOKENS) { tokens[MAX_TOKENS - 1] = tokens[n - 1]; n = MAX_TOKENS; }
    const int width = llama_model_n_embd(e->model);
    if (n * width > capacity) { free(tokens); return -2; }
    struct llama_batch batch = llama_batch_init(n, 0, 1);
    for (int i = 0; i < n; i++) {
        batch.token[i] = tokens[i];
        batch.pos[i] = i;
        batch.n_seq_id[i] = 1;
        batch.seq_id[i][0] = 0;
        batch.logits[i] = 1;
    }
    batch.n_tokens = n;
    int status = llama_encode(e->context, batch);
    for (int i = 0; status == 0 && i < n; i++) {
        const float *row = llama_get_embeddings_ith(e->context, i);
        if (!row) status = -3;
        else memcpy(out + (size_t) i * width, row, sizeof(float) * width);
    }
    llama_batch_free(batch);
    free(tokens);
    return status == 0 ? n : -3;
}
