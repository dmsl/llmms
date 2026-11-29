// Runs model-written HTML, SVG and Mermaid code in an isolated frame, on request.
//
// The frame is sandboxed without "allow-same-origin", so it cannot read chats or
// settings, and its policy blocks every network load except our diagram library.

const MERMAID_URL = new URL('../vendor/mermaid/mermaid.min.js', import.meta.url).href;

export function previewKind(language) {
    if (language === 'mermaid') return 'diagram';
    // highlight.js and Markdown call HTML "xml" as often as "html".
    if (['html', 'svg', 'xml'].includes(language)) return 'page';
    return null;
}

function buildDocument(code, kind) {
    const scripts = kind === 'diagram' ? `'unsafe-inline' ${MERMAID_URL}` : "'unsafe-inline'";
    const policy = `default-src 'none'; script-src ${scripts}; style-src 'unsafe-inline'; img-src data: blob:`;
    const head = `<!doctype html><meta charset="utf-8"><meta http-equiv="Content-Security-Policy" content="${policy}">`;
    if (kind !== 'diagram') return head + code;

    const theme = document.documentElement.dataset.theme === 'dark' ? 'dark' : 'default';
    return `${head}<pre class="mermaid">${window.escapeHtml(code)}</pre>
<script src="${MERMAID_URL}"></script>
<script>mermaid.initialize({ startOnLoad: true, securityLevel: 'strict', theme: '${theme}' });</script>`;
}

export function togglePreview(pre, code, kind, button) {
    const open = pre.nextElementSibling?.classList.contains('code-preview');
    if (open) {
        pre.nextElementSibling.remove();
    } else {
        const frame = document.createElement('iframe');
        frame.className = `code-preview code-preview--${kind}`;
        frame.setAttribute('sandbox', 'allow-scripts');
        frame.title = kind === 'diagram' ? 'Diagram preview' : 'Page preview';
        frame.srcdoc = buildDocument(code, kind);
        pre.after(frame);
    }
    button.textContent = open ? button.dataset.label : 'Hide preview';
}
