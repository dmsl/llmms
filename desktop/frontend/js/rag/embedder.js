// multilingual-e5-small, run in the browser by Transformers.js. All files come
// from this site; nothing is fetched from another host.

const MODEL = 'Xenova/multilingual-e5-small';
const VENDOR = new URL('../../vendor/', import.meta.url);

// The graphics card needs 16-bit weights; the processor runs the smaller 8-bit file.
const BACKENDS = {
    gpu: { device: 'webgpu', dtype: 'fp16', batchSize: 16 },
    cpu: { device: 'wasm', dtype: 'q8', batchSize: 8 }
};

let loading = null;
let backend = null; // 'gpu' or 'cpu' once a model is loaded
let gpuFailed = false;

async function canUseGpu() {
    if (gpuFailed) return false;
    try {
        const adapter = await navigator.gpu?.requestAdapter();
        // A software stand-in for a graphics card is slower than the processor path.
        return Boolean(adapter?.features.has('shader-f16')) && !adapter.info?.isFallbackAdapter;
    } catch {
        return false;
    }
}

async function createPipeline(name, onProgress) {
    const { env, pipeline } = await import(new URL('transformers/transformers.min.js', VENDOR).href);
    env.allowRemoteModels = false;
    env.allowLocalModels = true;
    env.localModelPath = new URL('models/', VENDOR).pathname;
    env.backends.onnx.wasm.wasmPaths = {
        mjs: new URL('transformers/ort-wasm-simd-threaded.asyncify.mjs', VENDOR).href,
        wasm: new URL('transformers/ort-wasm-simd-threaded.asyncify.wasm', VENDOR).href
    };
    const { device, dtype } = BACKENDS[name];
    const extractor = await pipeline('feature-extraction', MODEL, {
        device,
        dtype,
        progress_callback: progress => {
            if (progress.status === 'progress' && progress.file.endsWith('.onnx')) {
                onProgress?.(Math.round(progress.progress));
            }
        }
    });
    // Some graphics drivers load a model and then fail on first use.
    await extractor('query: test', { pooling: 'mean', normalize: true });
    return extractor;
}

async function load(onProgress) {
    if (await canUseGpu()) {
        try {
            const extractor = await createPipeline('gpu', onProgress);
            backend = 'gpu';
            return extractor;
        } catch (error) {
            gpuFailed = true;
            console.warn('[search] Graphics card unavailable, using the processor:', error.message);
        }
    }
    const extractor = await createPipeline('cpu', onProgress);
    backend = 'cpu';
    return extractor;
}

export function loadModel(onProgress) {
    loading ??= load(onProgress).catch(error => {
        loading = null; // allow a later retry
        throw new Error(`Could not load the search model: ${error.message}`);
    });
    return loading;
}

export function currentBackend() {
    return backend;
}

export function batchSize() {
    return BACKENDS[backend || 'cpu'].batchSize;
}

// The model handles one batch at a time.
let queue = Promise.resolve();

async function run(texts, kind) {
    const extractor = await loadModel();
    const output = await extractor(texts.map(text => `${kind}: ${text}`), { pooling: 'mean', normalize: true });
    const size = output.dims[1];
    // 16-bit results are converted, so stored vectors always have the same type.
    return texts.map((_, i) => Float32Array.from(output.data.slice(i * size, (i + 1) * size)));
}

// E5 models expect "query: " before questions and "passage: " before documents.
export function embed(texts, kind) {
    const result = queue.then(async () => {
        try {
            return await run(texts, kind);
        } catch (error) {
            if (backend !== 'gpu') throw error;
            // The card was lost or ran out of memory: carry on with the processor.
            console.warn('[search] Graphics card failed, using the processor:', error.message);
            gpuFailed = true;
            loading = null;
            return run(texts, kind);
        }
    });
    queue = result.catch(() => {});
    return result;
}
