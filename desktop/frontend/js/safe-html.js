// Every value bound with x-html or assigned to innerHTML goes through here.
// Without DOMPurify the text is escaped, never rendered unsanitized.
(() => {
    const OPTIONS = {
        FORBID_TAGS: ['style', 'form', 'button', 'textarea', 'select'],
        FORBID_ATTR: ['style', 'srcset', 'poster', 'background']
    };
    // Loading a remote file sends its URL to that host, so a manipulated reply could
    // leak chat text that way. Only files already in the page or on this site load.
    const isLocal = url => /^(data:|blob:)/i.test(url)
        || new URL(url, location.href).origin === location.origin;

    if (window.DOMPurify) {
        window.DOMPurify.addHook('afterSanitizeAttributes', node => {
            for (const name of ['src', 'href', 'xlink:href']) {
                const url = node.getAttribute?.(name);
                // A link is only followed when clicked, so it may point anywhere.
                if (!url || node.nodeName === 'A' || url.startsWith('#') || isLocal(url)) continue;
                if (node.nodeName === 'IMG') {
                    const link = document.createElement('a');
                    link.setAttribute('href', url);
                    link.setAttribute('rel', 'noopener noreferrer');
                    link.textContent = `[image: ${node.getAttribute('alt') || url}]`;
                    node.replaceWith(link);
                    return;
                }
                node.removeAttribute(name);
            }
        });
    }

    window.escapeHtml = value => String(value ?? '').replace(/[&<>"']/g, ch => `&#${ch.charCodeAt(0)};`);

    window.safeHtml = function safeHtml(html) {
        const value = String(html ?? '');
        if (window.DOMPurify) return window.DOMPurify.sanitize(value, OPTIONS);
        return window.escapeHtml(value);
    };
})();
