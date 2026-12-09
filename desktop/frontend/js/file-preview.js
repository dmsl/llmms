// A small picture of an attached file: the first page of a PDF, or the image itself.

import { ensurePdfJs } from './lazy-libs.js';

const WIDTH = 168; // twice the card's width, so it stays sharp on phones

function drawToDataUrl(width, height, draw) {
    const canvas = document.createElement('canvas');
    canvas.width = width;
    canvas.height = height;
    const context = canvas.getContext('2d');
    context.fillStyle = '#fff';
    context.fillRect(0, 0, width, height);
    return Promise.resolve(draw(context)).then(() => canvas.toDataURL('image/jpeg', 0.8));
}

async function pdfFirstPage(file) {
    const document_ = await window.pdfjsLib.getDocument({ data: new Uint8Array(await file.arrayBuffer()) }).promise;
    try {
        const page = await document_.getPage(1);
        const viewport = page.getViewport({ scale: WIDTH / page.getViewport({ scale: 1 }).width });
        return await drawToDataUrl(WIDTH, Math.round(viewport.height), canvasContext => page.render({ canvasContext, viewport }).promise);
    } finally {
        document_.destroy();
    }
}

async function imageThumbnail(file) {
    const bitmap = await createImageBitmap(file);
    const height = Math.round(bitmap.height * WIDTH / bitmap.width);
    const url = await drawToDataUrl(WIDTH, height, context => context.drawImage(bitmap, 0, 0, WIDTH, height));
    bitmap.close();
    return url;
}

// A picture kept for later turns: large enough to read, small enough to store.
export async function imageForHistory(file) {
    const bitmap = await createImageBitmap(file);
    const scale = Math.min(1, 1280 / Math.max(bitmap.width, bitmap.height));
    const width = Math.max(1, Math.round(bitmap.width * scale));
    const height = Math.max(1, Math.round(bitmap.height * scale));
    const url = await drawToDataUrl(width, height, context => context.drawImage(bitmap, 0, 0, width, height));
    bitmap.close();
    return url;
}

// Resolves with '' when there is nothing to draw; the card then shows the file type.
export async function filePreview(file) {
    try {
        if (/\.pdf$/i.test(file.name)) {
            await ensurePdfJs();
            return await pdfFirstPage(file);
        }
        if (file.type.startsWith('image/')) return await imageThumbnail(file);
    } catch (error) {
        console.warn('[preview] Could not draw a preview:', error.message);
    }
    return '';
}
