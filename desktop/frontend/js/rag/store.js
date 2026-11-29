// Passages and their vectors, kept in this browser's IndexedDB.

const DB_NAME = 'chatucy-rag';
const STORE = 'chunks';

let opening = null;

// Every passage, kept in memory after the first search: reading the database and
// splitting the text into words again for each question is the slow part.
let cached = null;

// Other tabs have their own worker, so they are told to reload after a change.
const changes = new BroadcastChannel(DB_NAME);
changes.onmessage = () => { cached = null; };

function allChunks() {
    cached ??= transaction('readonly', store => {
        const result = { value: [] };
        const request = store.getAll();
        request.onsuccess = () => { result.value = request.result; };
        return result;
    }).catch(error => {
        cached = null;
        throw error;
    });
    return cached;
}

function changed(result) {
    cached = null;
    changes.postMessage('changed');
    return result;
}

function openDatabase() {
    opening ??= new Promise((resolve, reject) => {
        const request = indexedDB.open(DB_NAME, 1);
        request.onupgradeneeded = () => {
            const store = request.result.createObjectStore(STORE, { keyPath: 'id' });
            store.createIndex('fileId', 'fileId');
        };
        request.onsuccess = () => resolve(request.result);
        request.onerror = () => reject(request.error);
    });
    return opening;
}

function matches(record, filters) {
    const { fileIds, ...fields } = filters;
    if (fileIds && !fileIds.includes(record.fileId)) return false;
    return Object.entries(fields).every(([key, value]) => value === undefined || record[key] === value);
}

// Run `work` in one transaction and resolve with its result once committed.
async function transaction(mode, work) {
    const database = await openDatabase();
    return new Promise((resolve, reject) => {
        const tx = database.transaction(STORE, mode);
        const result = work(tx.objectStore(STORE));
        tx.oncomplete = () => resolve(result.value);
        tx.onabort = tx.onerror = () => reject(tx.error);
    });
}

export async function findChunks(filters = {}) {
    return (await allChunks()).filter(record => matches(record, filters));
}

export function deleteChunks(filters = {}) {
    return transaction('readwrite', store => {
        const result = { value: 0 };
        const request = store.openCursor();
        request.onsuccess = () => {
            const cursor = request.result;
            if (!cursor) return;
            if (matches(cursor.value, filters)) {
                cursor.delete();
                result.value += 1;
            }
            cursor.continue();
        };
        return result;
    }).then(changed);
}

export function putChunks(records) {
    return transaction('readwrite', store => {
        // Copies, so nothing cached on a record in memory is ever written.
        for (const record of records) store.put({ ...record });
        return { value: records.length };
    }).then(changed);
}

export async function countChunks() {
    return (await allChunks()).length;
}

export function clearChunks() {
    return transaction('readwrite', store => {
        store.clear();
        return { value: true };
    }).then(changed);
}
