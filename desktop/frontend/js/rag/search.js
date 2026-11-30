// Hybrid retrieval: meaning (cosine similarity) and exact words (BM25), combined
// by reciprocal rank fusion, which needs no tuning between the two score scales.

const K1 = 1.2;
const B = 0.75;
const RRF_K = 60;
// Keyword matches far weaker than the best one are noise (common words), and
// ranking them would drown the passage that holds the rare, exact term.
const KEYWORD_FLOOR = 0.25;

const wordSegmenter = new Intl.Segmenter(undefined, { granularity: 'word' });

// Any alphabet: accents are removed and Greek final sigma is treated as sigma.
export function tokenize(text) {
    const plain = String(text || '').normalize('NFD').replace(/\p{M}/gu, '').toLowerCase().replace(/ς/g, 'σ');
    return Array.from(wordSegmenter.segment(plain)).filter(part => part.isWordLike).map(part => part.segment);
}

export function bm25Scores(query, documents) {
    const counted = documents.map(document => {
        const words = document.words || (document.words = tokenize(document.text));
        const frequency = new Map();
        for (const word of words) frequency.set(word, (frequency.get(word) || 0) + 1);
        return { frequency, length: words.length };
    });
    const average = counted.reduce((sum, item) => sum + item.length, 0) / (counted.length || 1);
    const terms = [...new Set(tokenize(query))].map(term => {
        const holding = counted.filter(item => item.frequency.has(term)).length;
        return { term, idf: Math.log(1 + (counted.length - holding + 0.5) / (holding + 0.5)) };
    });

    return counted.map(({ frequency, length }) => terms.reduce((score, { term, idf }) => {
        const count = frequency.get(term) || 0;
        return score + idf * (count * (K1 + 1)) / (count + K1 * (1 - B + B * length / (average || 1)));
    }, 0));
}

// Vectors are already normalised, so the dot product is the cosine similarity.
export function dot(a, b) {
    let sum = 0;
    for (let i = 0; i < a.length; i += 1) sum += a[i] * b[i];
    return sum;
}

function addRanks(fused, scores) {
    scores
        .map((score, index) => ({ score, index }))
        .filter(item => item.score > 0)
        .sort((a, b) => b.score - a.score)
        .forEach((item, rank) => { fused[item.index] += 1 / (RRF_K + rank + 1); });
}

export function hybridSearch(query, queryVector, documents, { topK = 6, maxPerFile = 4 } = {}) {
    const similarity = documents.map(document => dot(queryVector, document.vector));
    const keywords = bm25Scores(query, documents);
    const fused = new Array(documents.length).fill(0);
    addRanks(fused, similarity);
    const floor = KEYWORD_FLOOR * keywords.reduce((best, score) => Math.max(best, score), 0);
    addRanks(fused, keywords.map(score => (score >= floor ? score : 0)));

    const ranked = documents
        .map((document, index) => ({ document, score: fused[index], similarity: similarity[index], keywords: keywords[index] }))
        .sort((a, b) => b.score - a.score || b.similarity - a.similarity);

    // Let other files in: one long file should not fill every place.
    const severalFiles = new Set(documents.map(document => document.fileId)).size > 1;
    const perFile = new Map();
    const selected = [];
    for (const item of ranked) {
        const used = perFile.get(item.document.fileId) || 0;
        if (severalFiles && used >= maxPerFile) continue;
        perFile.set(item.document.fileId, used + 1);
        selected.push(item);
        if (selected.length === topK) break;
    }
    return selected;
}
