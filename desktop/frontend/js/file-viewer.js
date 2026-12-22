// The full view of an attached file, drawn in the browser: PDF pages, an image, Markdown,
// Word or PowerPoint. Nothing is uploaded. Each file is drawn once and kept while it is attached.

import { ensureMammoth, ensurePdfJs, loadScript } from './lazy-libs.js';

const WIDTH = 540;       // css pixels, the width of the view
const MAX_PAGES = 20;    // PDF pages drawn; a longer file says so

const views = new WeakMap();   // File -> the element that shows it

const make = (tag, className, text) => {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined) node.textContent = text;
    return node;
};

const extensionOf = file => file.name.split('.').pop().toLowerCase();

async function pdfPages(file, box) {
    await ensurePdfJs();
    const pdf = await window.pdfjsLib.getDocument({ data: new Uint8Array(await file.arrayBuffer()) }).promise;
    try {
        const ratio = Math.min(2, window.devicePixelRatio || 1);
        for (let number = 1; number <= Math.min(pdf.numPages, MAX_PAGES); number++) {
            const page = await pdf.getPage(number);
            const viewport = page.getViewport({ scale: WIDTH * ratio / page.getViewport({ scale: 1 }).width });
            const canvas = make('canvas', 'file-view-page');
            canvas.width = viewport.width;
            canvas.height = viewport.height;
            box.append(canvas);
            await page.render({ canvasContext: canvas.getContext('2d'), viewport }).promise;
        }
        if (pdf.numPages > MAX_PAGES) box.append(make('p', 'file-view-note', `Showing the first ${MAX_PAGES} of ${pdf.numPages} pages.`));
    } finally {
        pdf.destroy();
    }
}

function image(file, box) {
    const picture = make('img', 'file-view-image');
    picture.alt = file.name;
    picture.src = URL.createObjectURL(file);
    picture.onload = () => URL.revokeObjectURL(picture.src);
    box.append(picture);
}

async function markdown(file, box) {
    const text = await file.text();
    const page = make('div', 'file-view-text');
    if (!/\.(md|markdown)$/i.test(file.name)) {
        // Source code, logs and other text are shown as they are; a long one is cut.
        page.textContent = text.length > 200000 ? `${text.slice(0, 200000)}\n…` : text;
        page.style.whiteSpace = 'pre-wrap';
    } else {
        page.innerHTML = window.safeHtml(window.marked.parse(text));
    }
    box.append(page);
}

async function word(file, box) {
    await ensureMammoth();
    const { value } = await window.mammoth.convertToHtml({ arrayBuffer: await file.arrayBuffer() });
    const page = make('div', 'file-view-text');
    page.innerHTML = window.safeHtml(value);
    box.append(page);
}

async function slides(file, box) {
    if (!window.pptxPreview) await loadScript('../vendor/pptx-preview/pptx-preview.umd.js');
    const width = Math.min(WIDTH, window.innerWidth - 40);
    const previewer = window.pptxPreview.init(box, { width, height: Math.round(width * 9 / 16), mode: 'list' });
    await previewer.preview(await file.arrayBuffer());
}

const DRAW = { pdf: pdfPages, md: markdown, markdown, txt: markdown, docx: word, pptx: slides };

// The element showing this file. It fills in while the pages are drawn.
export function fileView(file) {
    if (views.has(file)) return views.get(file);
    const box = make('div', 'file-view-pages');
    views.set(file, box);
    const draw = file.type.startsWith('image/') ? image : DRAW[extensionOf(file)] || (file.type === 'text/plain' ? markdown : null);
    if (!draw) {
        box.append(make('p', 'file-view-note', 'There is no preview for this kind of file.'));
        return box;
    }
    box.append(make('p', 'file-view-note', 'Opening…'));
    const opening = box.firstChild;
    Promise.resolve(draw(file, box)).then(() => opening.remove(), error => {
        console.warn('[preview] Could not show the file:', error);
        opening.textContent = 'This file could not be shown.';
    });
    return box;
}
