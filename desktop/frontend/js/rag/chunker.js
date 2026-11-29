// Splits document text into passages for embedding.
//
// Passages are built from whole sentences, measured in the embedding model's own
// tokens, and each starts with the last sentences of the one before it, so a
// fact that straddles a boundary is still found.

const MAX_TOKENS = 220;
const OVERLAP_TOKENS = 40;

function sentences(text) {
    const segmenter = new Intl.Segmenter(undefined, { granularity: 'sentence' });
    // Line breaks matter in lists, tables and headings, so split on them first.
    return String(text || '')
        .split(/\n+/)
        .flatMap(line => Array.from(segmenter.segment(line), part => part.segment.trim()))
        .filter(Boolean);
}

// Cut a sentence that is too long on its own (tables, minified or unpunctuated text).
function splitLong(sentence, countTokens, maxTokens) {
    if (countTokens(sentence) <= maxTokens) return [sentence];
    const cut = sentence.lastIndexOf(' ', Math.ceil(sentence.length / 2));
    const middle = cut > 0 ? cut : Math.ceil(sentence.length / 2);
    return [sentence.slice(0, middle), sentence.slice(middle)]
        .map(part => part.trim())
        .filter(Boolean)
        .flatMap(part => splitLong(part, countTokens, maxTokens));
}

export function chunkText(text, countTokens, { maxTokens = MAX_TOKENS, overlapTokens = OVERLAP_TOKENS } = {}) {
    const units = sentences(text)
        .flatMap(sentence => splitLong(sentence, countTokens, maxTokens))
        .map(sentence => ({ sentence, tokens: countTokens(sentence) }));

    const chunks = [];
    let current = [];
    let size = 0;
    let fresh = 0; // sentences in `current` that no earlier chunk holds

    for (const unit of units) {
        if (fresh && size + unit.tokens > maxTokens) {
            chunks.push(current.map(item => item.sentence).join(' '));
            const overlap = [];
            let overlapSize = 0;
            for (let i = current.length - 1; i >= 0 && overlapSize + current[i].tokens <= overlapTokens; i -= 1) {
                overlap.unshift(current[i]);
                overlapSize += current[i].tokens;
            }
            // The overlap must leave room for the next sentence.
            current = overlapSize + unit.tokens <= maxTokens ? overlap : [];
            size = current.length ? overlapSize : 0;
            fresh = 0;
        }
        current.push(unit);
        size += unit.tokens;
        fresh += 1;
    }
    if (fresh) chunks.push(current.map(item => item.sentence).join(' '));
    return chunks;
}
