// Runs model-written HTML, SVG and Mermaid code in isolated frames, on request.
//
// There are two sandboxed frames, one inside the other. Neither has
// "allow-same-origin", so the code cannot read chats or settings. The outer one
// carries a policy that blocks network loads, and because its frame-src falls back
// to 'none' it also stops the inner frame navigating away with data in the URL.

const MERMAID_URL = new URL('../vendor/mermaid/mermaid.min.js', import.meta.url).href;

// The desktop app loads from file:// with web security off, where this isolation
// does not hold, so it offers no previews.
const PREVIEWS_SUPPORTED = location.protocol !== 'file:' && !window.desktop?.isElectron;

export function previewKind(language) {
    if (!PREVIEWS_SUPPORTED) return null;
    if (language === 'mermaid') return 'diagram';
    // highlight.js and Markdown call HTML "xml" as often as "html".
    if (['html', 'svg', 'xml'].includes(language)) return 'page';
    return null;
}

function buildContent(code, kind) {
    if (kind !== 'diagram') return `<!doctype html><meta charset="utf-8">${code}`;

    const theme = document.documentElement.dataset.theme === 'dark' ? 'dark' : 'default';
    return `<!doctype html><meta charset="utf-8"><pre class="mermaid">${window.escapeHtml(code)}</pre>
<script src="${MERMAID_URL}"></script>
<script>mermaid.initialize({ startOnLoad: true, securityLevel: 'strict', theme: '${theme}' });</script>`;
}

function buildDocument(code, kind) {
    const scripts = kind === 'diagram' ? `'unsafe-inline' ${MERMAID_URL}` : "'unsafe-inline'";
    // The inner srcdoc frame inherits this policy.
    const policy = `default-src 'none'; script-src ${scripts}; style-src 'unsafe-inline'; img-src data: blob:`;
    return `<!doctype html><meta charset="utf-8"><meta http-equiv="Content-Security-Policy" content="${policy}">
<style>html, body { margin: 0; height: 100%; } iframe { display: block; width: 100%; height: 100%; border: 0; }</style>
<iframe sandbox="allow-scripts" srcdoc="${window.escapeHtml(buildContent(code, kind))}"></iframe>`;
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
