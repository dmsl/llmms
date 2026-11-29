// What the model is given on each turn: which earlier messages, and how many of
// them fit in its context window.

import { getAttachment } from './state-store.js';

const MESSAGE_OVERHEAD = 4;
const IMAGE_TOKENS = 800;

// No tokenizer for every provider, so estimate on the safe side. Latin text is
// about four characters a token. Greek was measured at barely more than one with
// a Qwen model, so other scripts are counted at 1.2.
export function estimateTokens(text) {
    const value = String(text || '');
    const other = value.replace(/[\x00-\x7f]/g, '').length;
    return Math.ceil((value.length - other) / 4 + other / 1.2);
}

export function messageTokens({ content, tool_calls: calls }) {
    if (calls) return messageTokens({ content }) + estimateTokens(JSON.stringify(calls));
    if (!Array.isArray(content)) return MESSAGE_OVERHEAD + estimateTokens(content);
    return content.reduce((sum, part) => sum + (part.type === 'text' ? estimateTokens(part.text) : IMAGE_TOKENS), MESSAGE_OVERHEAD);
}

// Earlier turns as the model should see them. Thinking, error notices and empty
// placeholders are left out; pictures go along if the model can read them.
export async function historyFor(messages, { includeImages = false } = {}) {
    const history = [];
    for (const message of messages) {
        if (!['user', 'assistant'].includes(message.role) || message.isError || message.isTyping) continue;
        let text = String(message.rawText ?? message.content ?? '');
        if (message.ocrText) text += `\n\n${message.ocrText}`;

        const images = [];
        if (includeImages && message.role === 'user') {
            for (const id of message.attachments || []) {
                const url = await getAttachment(id);
                if (url) images.push({ type: 'image_url', image_url: { url } });
            }
        }
        // The calls made for this reply, as real tool messages. Describing them
        // in text instead makes small models write fake calls.
        (message.toolMessages || []).forEach((step, index) => history.push({ ...step, id: `${message.id}:${index}` }));
        if (!text.trim() && !images.length) continue;
        history.push({ id: message.id, role: message.role, content: images.length ? [{ type: 'text', text }, ...images] : text });
    }
    return history;
}

// Room kept free for the reply; thinking needs much more.
export function replyReserve(limit, { maxTokens, thinking } = {}) {
    if (maxTokens) return Math.min(maxTokens, Math.floor(limit / 2));
    return Math.min(thinking ? 2048 : 1024, Math.floor(limit / (thinking ? 2 : 4)));
}

// Keep the newest whole turns that fit. System messages and the current question
// are always sent; `fixedTokens` is what they need.
export function fitHistory(history, { limit, reserve, fixedTokens }) {
    // A turn starts at a user message and includes the replies to it.
    const turns = [];
    for (const message of history) {
        if (message.role === 'user' || !turns.length) turns.push([]);
        turns[turns.length - 1].push(message);
    }

    let room = limit - reserve - fixedTokens;
    let first = turns.length;
    while (first > 0) {
        const size = turns[first - 1].reduce((sum, message) => sum + messageTokens(message), 0);
        if (size > room) break;
        room -= size;
        first -= 1;
    }
    // Some providers require the history to start with the user.
    const kept = turns.slice(first).flat();
    while (kept.length && kept[0].role !== 'user') kept.shift();
    return { messages: kept, dropped: history.length - kept.length };
}
