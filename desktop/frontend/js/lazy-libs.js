// Libraries that most visits never need are fetched the first time they are used, so the
// chat page starts without them: PDF.js, mammoth (Word), KaTeX (maths) and highlight.js (code).

const started = new Map();

// Runs `load` once. A failed load may be tried again later.
function once(name, load) {
    if (!started.has(name)) {
        started.set(name, load().catch(error => {
            started.delete(name);
            throw error;
        }));
    }
    return started.get(name);
}

const addressOf = path => new URL(path, import.meta.url).href;

export function loadScript(path) {
    return new Promise((resolve, reject) => {
        const script = document.createElement('script');
        script.src = addressOf(path);
        script.onload = resolve;
        script.onerror = () => reject(new Error(`Could not load ${path}`));
        document.head.append(script);
    });
}

function loadStylesheet(path) {
    return new Promise((resolve, reject) => {
        const link = document.createElement('link');
        link.rel = 'stylesheet';
        link.href = addressOf(path);
        link.onload = resolve;
        link.onerror = () => reject(new Error(`Could not load ${path}`));
        document.head.append(link);
    });
}

export const ensurePdfJs = () => once('pdf', async () => {
    if (window.pdfjsLib) return;
    const pdfjs = await import('./browser-rag/pdf.mjs');
    pdfjs.GlobalWorkerOptions.workerSrc = addressOf('./browser-rag/pdf.worker.mjs');
    window.pdfjsLib = pdfjs;
});

export const ensureMammoth = () => once('mammoth', async () => {
    if (!window.mammoth) await loadScript('../vendor/mammoth/mammoth.browser.min.js');
});

export const ensureMath = () => once('math', async () => {
    if (window.renderMathInElement) return;
    await Promise.all([loadStylesheet('../vendor/katex/katex.min.css'), loadScript('../vendor/katex/katex.min.js')]);
    await loadScript('../vendor/katex/contrib/auto-render.min.js');
});

export const ensureHighlight = () => once('highlight', async () => {
    if (!window.hljs) await loadScript('../vendor/highlight/highlight.min.js');
});

// For the classic scripts, such as document-parser.js, that cannot import this file.
window.ensurePdfJs = ensurePdfJs;
window.ensureMammoth = ensureMammoth;
