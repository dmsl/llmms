// Keeping a tool-using conversation correct and within the model's context.

import { estimateTokens, messageTokens } from './context.js';

const REMOVED = '[Output removed to save room. Run the tool again if you need it.]';

// Long output keeps its start and its end: commands report errors at the end.
export function clipMiddle(text, limit) {
    if (text.length <= limit) return text;
    const half = Math.floor(limit / 2);
    return `${text.slice(0, half)}\n[... ${text.length - half * 2} characters left out ...]\n${text.slice(-half)}`;
}

export function toolResultText({ success, result, error }, limit) {
    const value = success ? result : `Error: ${error || 'Unknown tool error'}`;
    const text = typeof value === 'string' ? value : JSON.stringify(value) ?? '';
    return clipMiddle(text || '(no output)', limit);
}

// About a third of the context for one result, at most `most` characters.
export function toolResultLimit(contextTokens, most) {
    return Math.min(most, Math.max(1500, Math.floor(contextTokens * 4 / 3)));
}

// Drops the oldest tool output until the request fits. The newest `keep`
// results are what the model is about to read, so they stay.
export function shrinkToolResults(messages, room, keep) {
    const size = message => messageTokens(message) + estimateTokens(message.tool_calls ? JSON.stringify(message.tool_calls) : '');
    let total = messages.reduce((sum, message) => sum + size(message), 0);
    const results = messages.filter(message => message.role === 'tool');
    for (const message of results.slice(0, Math.max(0, results.length - keep))) {
        if (total <= room) break;
        if (message.content === REMOVED) continue;
        total -= size(message);
        message.content = REMOVED;
        total += size(message);
    }
}
