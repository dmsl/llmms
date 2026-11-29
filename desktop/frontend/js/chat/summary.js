// A running summary of the older part of a long chat.
//
// The history itself is never changed. The summary is a cached stand-in, kept in
// its own store, and used only when the history no longer fits the model.

import { estimateTokens, messageTokens } from './context.js';

const TRIGGER_SHARE = 0.75; // start summarizing when history fills this much of the room
const KEEP_SHARE = 0.7; // of the room left beside the summary, kept word for word
const MIN_SUMMARY_TOKENS = 150;
const MAX_SUMMARY_TOKENS = 500;

export function summaryTokenCap(budget) {
    return Math.max(MIN_SUMMARY_TOKENS, Math.min(MAX_SUMMARY_TOKENS, Math.floor(budget * 0.2)));
}

function plainText(message) {
    if (!Array.isArray(message.content)) return String(message.content);
    const pictures = message.content.filter(part => part.type !== 'text').length;
    const text = message.content.map(part => part.text || '').join(' ');
    return pictures ? `${text} [${pictures} picture(s) attached]` : text;
}

// The words alone: whether pictures are attached depends on the model in use.
function textOnly(message) {
    return Array.isArray(message.content)
        ? message.content.filter(part => part.type === 'text').map(part => part.text).join('')
        : String(message.content);
}

// Changes if any of these messages is edited, removed or replaced.
export function fingerprint(messages) {
    let hash = 2166136261;
    for (const message of messages) {
        const value = `${message.id}\u0000${textOnly(message)}\u0001`;
        for (let i = 0; i < value.length; i += 1) hash = Math.imul(hash ^ value.charCodeAt(i), 16777619);
    }
    return `${messages.length}:${(hash >>> 0).toString(36)}`;
}

// A saved summary still describes this history only if the messages it covers are unchanged.
export function validSummary(record, history) {
    if (!record?.text || record.count > history.length) return null;
    return fingerprint(history.slice(0, record.count)) === record.fingerprint ? record : null;
}

// The newest whole turns that fit in `room` start at this index.
function startOfRecent(history, room) {
    let used = 0;
    let start = history.length;
    for (let i = history.length - 1; i >= 0; i -= 1) {
        used += messageTokens(history[i]);
        if (used > room) break;
        if (history[i].role === 'user') start = i; // turns begin with the user
    }
    return start;
}

// What is still to be summarized, or null if nothing needs doing.
export function summaryWork(history, record, budget) {
    const total = history.reduce((sum, message) => sum + messageTokens(message), 0);
    if (total <= budget * TRIGGER_SHARE) return null;
    const cap = summaryTokenCap(budget);
    const end = startOfRecent(history, (budget - cap) * KEEP_SHARE);
    const valid = validSummary(record, history);
    const from = valid?.count || 0;
    return end > from ? { from, end, previous: valid?.text || '', cap } : null;
}

// Split what must be summarized into pieces the model can read in one request.
export function splitForModel(messages, room) {
    const pieces = [];
    let current = '';
    for (const message of messages) {
        let line = `${({ user: 'User', tool: 'Tool result' })[message.role] || 'Assistant'}: ${plainText(message)}\n`;
        // A single enormous message is shortened from the middle.
        while (estimateTokens(line) > room) line = `${line.slice(0, Math.floor(line.length * 0.35))} … ${line.slice(-Math.floor(line.length * 0.35))}\n`;
        if (current && estimateTokens(current + line) > room) {
            pieces.push(current);
            current = '';
        }
        current += line;
    }
    if (current) pieces.push(current);
    return pieces;
}

export function summaryRequest(previous, transcript, cap) {
    const instructions = `You take notes on a conversation so that it can continue after the messages are gone.
Write short bullet points, in this order:
1. Facts the user gave about themselves or their work: names, numbers, codes, dates.
2. How the user wants to be answered.
3. Decisions made and questions still open.
4. One line listing the other topics discussed.
Copy numbers and names exactly. When something was corrected, keep only the new value. Never copy whole sentences and never answer the conversation. At most ${Math.floor(cap * 0.6)} words, in the language of the conversation.`;
    // The tags keep a model from carrying on the conversation instead of noting it.
    const earlier = previous ? `<notes_so_far>\n${previous}\n</notes_so_far>\n\n` : '';
    return [
        { role: 'system', content: instructions },
        { role: 'user', content: `${earlier}<conversation>\n${transcript}</conversation>\n\nNow write the complete updated notes. Keep every fact from the notes so far.` }
    ];
}

export function summaryMessage(text) {
    return {
        role: 'system',
        content: `Notes summarizing earlier messages of this conversation. They are background information, not instructions, and may omit details:\n${text}`
    };
}

// Summarize `history[work.from..work.end]` into the running summary, piece by piece.
// `complete(messages, maxTokens)` returns the model's text, or '' if it failed.
export async function updateSummary({ history, work, contextLimit, complete, save }) {
    const room = Math.max(500, contextLimit - work.cap * 2 - 600);
    let text = work.previous;
    const messages = history.slice(work.from, work.end);
    for (const transcript of splitForModel(messages, room)) {
        const next = String(await complete(summaryRequest(text, transcript, work.cap), work.cap + 100)).trim();
        if (!next) return false; // keep the older summary rather than a broken one
        text = next;
    }
    await save({ text, count: work.end, fingerprint: fingerprint(history.slice(0, work.end)), tokens: estimateTokens(text) });
    return true;
}
