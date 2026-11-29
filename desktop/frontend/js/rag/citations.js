// Everything about citing document passages: what the model is told, how a
// follow-up is searched, and how [1] in a reply becomes a link to its passage.

import { tokenize } from './search.js';

export const CITATION_RULE = `You answer questions about the user's documents, using the numbered passages in their message.
- The user may use everyday words for something the passages call by a technical term. Work out which term they mean, and begin with that match and the answer.
- Give only what answers the question.
- Put the passage number after each fact, such as [1]. Use only numbers that appear.
- If nothing in the passages relates to the question, say so. Never invent values.`;

const SHORT_QUESTION_WORDS = 8;

// A short follow-up ("and the deadline?") says too little to search on its own,
// so the previous question is searched with it. Works in any language.
export function searchQueryFor(question, previousQuestion = '') {
    const short = tokenize(question).length <= SHORT_QUESTION_WORDS;
    return (previousQuestion && short ? `${previousQuestion}\n${question}` : question).slice(0, 2000);
}

// passages: [{ n, source, location, text }]. The reminder comes last because
// models, small ones especially, follow what they read most recently.
export function passagePrompt(question, passages, typedQuestion = question) {
    const listed = passages
        .map(({ n, source, location, text }) => `[${n}] (${[source, location].filter(Boolean).join(', ')})\n${text}`)
        .join('\n\n');
    return `Passages from the user's documents:\n\n${listed}\n\nQuestion: ${question}\n\nCite passage numbers, for example [1]. Reply in the language this question is written in: "${typedQuestion.slice(0, 300)}"`;
}

// Matches [2] and [1, 3].
const CITATION = /\[(\d{1,3}(?:\s*,\s*\d{1,3})*)\]/g;

function citationLink(number) {
    const link = document.createElement('a');
    link.href = `#source-${number}`;
    link.className = 'citation';
    link.dataset.source = String(number);
    link.title = `Show passage ${number}`;
    link.textContent = `[${number}]`;
    return link;
}

// Turns citations in already sanitised HTML into links. Numbers that match no
// passage, and anything inside code or an existing link, stay as they were.
export function linkCitations(container, passages) {
    const known = new Set((passages || []).map(passage => passage.n));
    if (!known.size) return;

    const walker = document.createTreeWalker(container, NodeFilter.SHOW_TEXT);
    const nodes = [];
    while (walker.nextNode()) {
        const node = walker.currentNode;
        if (!node.parentElement.closest('pre, code, a, .katex')) nodes.push(node);
    }

    for (const node of nodes) {
        const parts = [];
        let end = 0;
        for (const match of node.data.matchAll(CITATION)) {
            const numbers = match[1].split(',').map(Number);
            if (!numbers.every(number => known.has(number))) continue;
            parts.push(node.data.slice(end, match.index), ...numbers.map(citationLink));
            end = match.index + match[0].length;
        }
        if (parts.length) node.replaceWith(...parts, node.data.slice(end));
    }
}
