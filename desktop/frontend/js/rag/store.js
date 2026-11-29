// Passages and their vectors, kept in this browser's IndexedDB.

const DB_NAME = 'chatucy-rag';
const STORE = 'chunks';

let opening = null;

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

// Visit the records matching `filters`, using the file index when files are named.
function visit(store, filters, onRecord) {
    const fileIds = filters.fileId ? [filters.fileId] : filters.fileIds;
    const requests = fileIds
        ? fileIds.map(fileId => store.index('fileId').openCursor(IDBKeyRange.only(fileId)))
        : [store.openCursor()];
    for (const request of requests) {
        request.onsuccess = () => {
            const cursor = request.result;
            if (!cursor) return;
            if (matches(cursor.value, filters)) onRecord(cursor);
            cursor.continue();
        };
    }
}

export function findChunks(filters = {}) {
    return transaction('readonly', store => {
        const result = { value: [] };
        visit(store, filters, cursor => result.value.push(cursor.value));
        return result;
    });
}

export function deleteChunks(filters = {}) {
    return transaction('readwrite', store => {
        const result = { value: 0 };
        visit(store, filters, cursor => {
            cursor.delete();
            result.value += 1;
        });
        return result;
    });
}

export function putChunks(records) {
    return transaction('readwrite', store => {
        for (const record of records) store.put(record);
        return { value: records.length };
    });
}

export function countChunks() {
    return transaction('readonly', store => {
        const result = { value: 0 };
        const request = store.count();
        request.onsuccess = () => { result.value = request.result; };
        return result;
    });
}

export function clearChunks() {
    return transaction('readwrite', store => {
        store.clear();
        return { value: true };
    });
}
