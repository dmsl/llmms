// multilingual-e5-small, run in the browser by Transformers.js. All files come
// from this site; nothing is fetched from another host.

const MODEL = 'Xenova/multilingual-e5-small';
const VENDOR = new URL('../../vendor/', import.meta.url);

let loading = null;

async function load(onProgress) {
    const { env, pipeline } = await import(new URL('transformers/transformers.min.js', VENDOR).href);
    env.allowRemoteModels = false;
    env.allowLocalModels = true;
    env.localModelPath = new URL('models/', VENDOR).pathname;
    env.backends.onnx.wasm.wasmPaths = {
        mjs: new URL('transformers/ort-wasm-simd-threaded.asyncify.mjs', VENDOR).href,
        wasm: new URL('transformers/ort-wasm-simd-threaded.asyncify.wasm', VENDOR).href
    };
    return pipeline('feature-extraction', MODEL, {
        device: 'wasm',
        dtype: 'q8',
        progress_callback: progress => {
            if (progress.status === 'progress' && progress.file.endsWith('.onnx')) {
                onProgress?.(Math.round(progress.progress));
            }
        }
    });
}

export function loadModel(onProgress) {
    loading ??= load(onProgress).catch(error => {
        loading = null; // allow a later retry
        throw new Error(`Could not load the search model: ${error.message}`);
    });
    return loading;
}

// The model handles one batch at a time.
let queue = Promise.resolve();

// E5 models expect "query: " before questions and "passage: " before documents.
export function embed(texts, kind) {
    const run = queue.then(async () => {
        const extractor = await loadModel();
        const output = await extractor(texts.map(text => `${kind}: ${text}`), { pooling: 'mean', normalize: true });
        const size = output.dims[1];
        return texts.map((_, i) => new Float32Array(output.data.slice(i * size, (i + 1) * size)));
    });
    queue = run.catch(() => {});
    return run;
}
