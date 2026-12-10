// Browser search runs here, so indexing never freezes the page.
//
// Messages in: { type, jobId, payload }. Out: 'progress', then 'result' or 'error'.

import { chunkText } from './chunker.js';
import { batchSize, currentBackend, downloadModel, embed, loadModel } from './embedder.js';
import { dot, hybridSearch } from './search.js';
import { clearChunks, countChunks, deleteChunks, findChunks, putChunks } from './store.js';

const cancelled = new Set();

function throwIfCancelled(jobId) {
    if (cancelled.has(jobId)) throw new Error('cancelled');
}

async function prepareModel(report) {
    const extractor = await loadModel(percent => report({ stage: 'model', percent }));
    return text => extractor.tokenizer.encode(text, { add_special_tokens: false }).length;
}

async function indexText({ text, descriptor, limits }, jobId, report) {
    const countTokens = await prepareModel(report);
    const chunks = chunkText(text, countTokens);
    const { fileId, sourceType, workspaceId = null, chatId = null, sourceName, extractedTextBytes = 0 } = descriptor;
    const scope = { fileId, sourceType, workspaceId, chatId };

    if (!chunks.length) return { success: false, error: 'No readable text found in this file' };
    if (chunks.length > limits.MAX_CHUNKS_PER_FILE) {
        return { success: false, error: `File is too large to search in the browser (${chunks.length} passages, limit ${limits.MAX_CHUNKS_PER_FILE})` };
    }
    const others = (await countChunks()) - (await findChunks(scope)).length;
    if (others + chunks.length > limits.MAX_CHUNKS_GLOBAL) {
        return { success: false, error: 'Browser document storage is full. Remove some documents first.' };
    }

    if (workspaceId) {
        const inWorkspace = (await findChunks({ workspaceId })).filter(record => record.fileId !== fileId).length;
        if (inWorkspace + chunks.length > limits.MAX_CHUNKS_PER_WORKSPACE) {
            return { success: false, error: 'This workspace has no room for more documents. Remove some first.' };
        }
    }

    const records = [];
    const startedAt = performance.now();
    const size = batchSize();
    for (let i = 0; i < chunks.length; i += size) {
        throwIfCancelled(jobId);
        const batch = chunks.slice(i, i + size);
        const vectors = await embed(batch, 'passage');
        batch.forEach((chunk, j) => records.push({
            ...scope,
            id: `${sourceType}:${workspaceId || 'none'}:${chatId || 'none'}:${fileId}:${i + j}`,
            source: sourceName,
            chunkIndex: i + j,
            totalChunks: chunks.length,
            text: chunk,
            vector: vectors[j]
        }));
        report({ stage: 'index', processedChunks: records.length, totalChunks: chunks.length, backend: currentBackend() });
    }

    // Replace the old passages only once all new ones are ready.
    await deleteChunks(scope);
    await putChunks(records);
    const estimatedBytes = records.reduce((sum, record) => sum + record.text.length * 2 + record.vector.byteLength, 0);
    return {
        success: true,
        chunkCount: records.length,
        fileId,
        estimatedBytes,
        extractedTextBytes,
        backend: currentBackend(),
        seconds: Math.round((performance.now() - startedAt) / 100) / 10
    };
}

async function retrieve({ query, maxResults, filters, options }, jobId, report) {
    const documents = await findChunks(filters);
    if (!documents.length) return { docs: [] };
    await prepareModel(report);
    const [queryVector] = await embed([query], 'query');
    throwIfCancelled(jobId);

    const found = hybridSearch(query, queryVector, documents, { topK: maxResults, maxPerFile: options?.maxPerFile });
    return {
        docs: found.map(({ document, score, similarity }) => ({
            text: document.text,
            score,
            similarity,
            metadata: {
                fileId: document.fileId,
                source: document.source,
                chunkIndex: document.chunkIndex,
                totalChunks: document.totalChunks
            }
        }))
    };
}

// Tool descriptions rarely change, so their vectors are kept while the page is open.
const toolVectors = new Map();

// How close each tool description is in meaning to any of the questions.
async function rank({ queries, texts }, jobId, report) {
    await prepareModel(report);
    const missing = texts.filter(text => !toolVectors.has(text));
    for (let i = 0; i < missing.length; i += batchSize()) {
        const batch = missing.slice(i, i + batchSize());
        (await embed(batch, 'passage')).forEach((vector, j) => toolVectors.set(batch[j], vector));
    }
    const asked = await embed(queries, 'query');
    return texts.map(text => Math.max(...asked.map(query => dot(query, toolVectors.get(text)))));
}

const tasks = {
    init: () => ({ ok: true }),
    download: () => downloadModel(),
    load: async () => Boolean(await loadModel()),
    indexText,
    retrieve,
    rank,
    delete: ({ filters }) => deleteChunks(filters),
    count: () => countChunks(),
    clear: () => clearChunks()
};

self.onmessage = async ({ data: { type, jobId, payload = {} } }) => {
    if (type === 'cancel') {
        cancelled.add(jobId);
        return;
    }
    try {
        if (!tasks[type]) throw new Error(`Unknown search task: ${type}`);
        const report = progress => self.postMessage({ type: 'progress', jobId, progress });
        self.postMessage({ type: 'result', jobId, result: await tasks[type](payload, jobId, report) });
    } catch (error) {
        self.postMessage({ type: 'error', jobId, error: error?.message || String(error) });
    } finally {
        cancelled.delete(jobId);
    }
};
