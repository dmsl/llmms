// Chats, workspaces and attached pictures, kept in this browser's IndexedDB.
//
// Each chat is its own record, and a tab writes only the records it changed
// itself, so two open tabs no longer overwrite each other's work.

const DB_NAME = 'chatucy-chat';
const COLLECTIONS = ['sessions', 'workspaces', 'workspaceFiles'];
const LEGACY_KEYS = ['chat_app_state_v2', 'chat_app_state_v2_backup'];

let opening = null;
// The last version of each record this tab read or wrote, as JSON.
const known = Object.fromEntries(COLLECTIONS.map(name => [name, new Map()]));
const channel = new BroadcastChannel(DB_NAME);
let queue = Promise.resolve();

function openDatabase() {
    opening ??= new Promise((resolve, reject) => {
        const request = indexedDB.open(DB_NAME, 2);
        request.onupgradeneeded = () => {
            const database = request.result;
            for (const name of [...COLLECTIONS, 'attachments', 'summaries']) {
                if (!database.objectStoreNames.contains(name)) database.createObjectStore(name, { keyPath: 'id' });
            }
            if (!database.objectStoreNames.contains('meta')) database.createObjectStore('meta');
        };
        request.onsuccess = () => {
            // Let a newer version of the page upgrade the database.
            request.result.onversionchange = () => { request.result.close(); opening = null; };
            resolve(request.result);
        };
        request.onerror = () => reject(request.error);
    });
    return opening;
}

async function transaction(stores, mode, work) {
    const database = await openDatabase();
    return new Promise((resolve, reject) => {
        const tx = database.transaction(stores, mode);
        const result = work(tx);
        tx.oncomplete = () => resolve(result?.value);
        tx.onabort = tx.onerror = () => reject(tx.error);
    });
}

function read(store, method, key) {
    return transaction(store, 'readonly', tx => {
        const result = {};
        const request = tx.objectStore(store)[method](key);
        request.onsuccess = () => { result.value = request.result; };
        return result;
    });
}

const newestFirst = (a, b) => String(b.createdAt || '').localeCompare(String(a.createdAt || ''));

function readLegacyState() {
    for (const key of LEGACY_KEYS) {
        try {
            const raw = localStorage.getItem(key);
            if (raw) return JSON.parse(raw);
        } catch {
            // try the other copy
        }
    }
    return null;
}

// Returns the saved state, or null if there is none yet.
export async function loadState() {
    const migrated = await read('meta', 'get', 'migrated');
    const state = {};
    for (const name of COLLECTIONS) {
        const records = (await read(name, 'getAll')).sort(newestFirst);
        records.forEach(record => known[name].set(record.id, JSON.stringify(record)));
        state[name] = records;
    }
    if (migrated || COLLECTIONS.some(name => state[name].length)) return state;

    // First run: copy what localStorage held. Nothing is marked as saved yet, so
    // the first save writes it all.
    return readLegacyState();
}

function write(snapshot) {
    const changes = {};
    for (const name of COLLECTIONS) {
        const records = snapshot[name];
        const ids = new Set(records.map(([id]) => id));
        changes[name] = {
            put: records.filter(([id, json]) => known[name].get(id) !== json),
            // Only records this tab knew can be deleted by it.
            remove: [...known[name].keys()].filter(id => !ids.has(id))
        };
    }
    const dirty = COLLECTIONS.filter(name => changes[name].put.length || changes[name].remove.length);
    if (!dirty.length) return Promise.resolve();
    const removedSomething = dirty.some(name => changes[name].remove.length);

    return transaction([...dirty, 'meta'], 'readwrite', tx => {
        for (const name of dirty) {
            const store = tx.objectStore(name);
            changes[name].put.forEach(([, json]) => store.put(JSON.parse(json)));
            changes[name].remove.forEach(id => store.delete(id));
        }
        tx.objectStore('meta').put(true, 'migrated');
    }).then(async () => {
        for (const name of dirty) {
            changes[name].put.forEach(([id, json]) => known[name].set(id, json));
            changes[name].remove.forEach(id => known[name].delete(id));
        }
        // The old second copy only used up space. The first is kept so an older
        // version still finds the chats, until the user deletes something.
        localStorage.removeItem(LEGACY_KEYS[1]);
        if (removedSomething) {
            localStorage.removeItem(LEGACY_KEYS[0]);
            await removeUnusedAttachments();
            for (const id of changes.sessions?.remove || []) await deleteSummary(id);
        }
        channel.postMessage(Object.fromEntries(dirty.map(name => [name, {
            put: changes[name].put.map(([id]) => id),
            remove: changes[name].remove
        }])));
    });
}

// Takes the snapshot immediately, so later edits cannot slip into this save.
export function saveState(state) {
    const snapshot = Object.fromEntries(COLLECTIONS.map(name => [name, state[name].map(record => [record.id, JSON.stringify(record)])]));
    const result = queue.then(() => write(snapshot));
    queue = result.catch(() => {});
    return result;
}

// Calls `onChange({ sessions: { records, removed }, ... })` after another tab saves.
export function watchState(onChange) {
    channel.onmessage = async ({ data }) => {
        const update = {};
        for (const [name, { put, remove }] of Object.entries(data)) {
            const records = (await Promise.all(put.map(id => read(name, 'get', id)))).filter(Boolean);
            records.forEach(record => known[name].set(record.id, JSON.stringify(record)));
            remove.forEach(id => known[name].delete(id));
            update[name] = { records, removed: remove };
        }
        onChange(update);
    };
}

// One summary per chat, kept apart so the chat history is never rewritten.
export function getSummary(sessionId) {
    return read('summaries', 'get', sessionId);
}

export function putSummary(sessionId, summary) {
    return transaction('summaries', 'readwrite', tx => {
        tx.objectStore('summaries').put({ ...summary, id: sessionId, updatedAt: new Date().toISOString() });
    });
}

export function deleteSummary(sessionId) {
    return transaction('summaries', 'readwrite', tx => { tx.objectStore('summaries').delete(sessionId); });
}

export function putAttachment(id, dataUrl) {
    return transaction('attachments', 'readwrite', tx => { tx.objectStore('attachments').put({ id, dataUrl, savedAt: Date.now() }); });
}

export async function getAttachment(id) {
    return (await read('attachments', 'get', id))?.dataUrl || null;
}

// A picture can be shared by a chat and its fork, so it goes only when no chat
// refers to it. Very new ones may belong to a message not saved yet.
async function removeUnusedAttachments() {
    const used = new Set((await read('sessions', 'getAll')).flatMap(session => (session.messages || []).flatMap(message => message.attachments || [])));
    const stored = await read('attachments', 'getAll');
    const unused = stored.filter(item => !used.has(item.id) && Date.now() - item.savedAt > 60000);
    if (unused.length) {
        await transaction('attachments', 'readwrite', tx => unused.forEach(item => tx.objectStore('attachments').delete(item.id)));
    }
}
