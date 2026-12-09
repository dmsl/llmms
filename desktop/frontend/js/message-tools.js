// Small helpers for reading and reusing chat messages.
import { previewKind, togglePreview } from './code-preview.js';
import { ensureHighlight } from './lazy-libs.js';

export function formatMessageTime(isoDate) {
    if (!isoDate) return '';
    const date = new Date(isoDate);
    if (Number.isNaN(date.getTime())) return '';
    const sameDay = date.toDateString() === new Date().toDateString();
    return date.toLocaleString(undefined, sameDay
        ? { hour: '2-digit', minute: '2-digit' }
        : { day: 'numeric', month: 'short', hour: '2-digit', minute: '2-digit' });
}

// The markdown as the model wrote it; older saved messages only have the HTML.
export function messagePlainText(message) {
    if (message?.rawText) return message.rawText;
    const html = String(message?.content || '');
    if (message?.role === 'user') return html;
    return new DOMParser().parseFromString(html, 'text/html').body.textContent || '';
}

function setIcon(button, iconClass) {
    const icon = document.createElement('i');
    icon.className = iconClass;
    button.replaceChildren(icon);
}

function createCopyButton(pre) {
    const button = document.createElement('button');
    button.type = 'button';
    button.className = 'md-copy-btn';
    button.title = 'Copy code';
    button.setAttribute('aria-label', 'Copy code');
    setIcon(button, 'fas fa-copy');
    button.addEventListener('click', async () => {
        const code = pre.querySelector('code');
        await navigator.clipboard.writeText(code ? code.innerText : pre.innerText);
        setIcon(button, 'fas fa-check');
        setTimeout(() => setIcon(button, 'fas fa-copy'), 1800);
    });
    return button;
}

function createPreviewButton(pre, code, kind) {
    const button = document.createElement('button');
    button.type = 'button';
    button.className = 'md-preview-btn';
    button.dataset.label = kind === 'diagram' ? 'Show diagram' : 'Preview';
    button.textContent = button.dataset.label;
    // Read the source before highlighting or buttons change the element.
    const source = code.textContent;
    button.addEventListener('click', () => togglePreview(pre, source, kind, button));
    return button;
}

// highlight.js is fetched with the first code block; the block is coloured when it arrives.
function highlight(code, language) {
    const colour = () => {
        if (window.hljs?.getLanguage(language)) window.hljs.highlightElement(code);
    };
    if (window.hljs) return colour();
    ensureHighlight().then(colour).catch(error => console.warn('[code] Could not load highlight.js:', error));
}

// Colours code and adds a copy button. Safe to call again on the same element.
export function decorateCodeBlocks(container) {
    container.querySelectorAll('pre:not([data-decorated])').forEach(pre => {
        pre.dataset.decorated = '1';
        const code = pre.querySelector('code');
        // Only colour blocks that name a language we know; guessing is often wrong.
        const language = code?.className.match(/language-([\w+#-]+)/)?.[1];
        const kind = previewKind(language);
        if (code && kind) pre.appendChild(createPreviewButton(pre, code, kind));
        if (language) highlight(code, language);
        pre.appendChild(createCopyButton(pre));
    });
}
