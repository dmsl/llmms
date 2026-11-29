// Every value bound with x-html or assigned to innerHTML goes through here.
// Without DOMPurify the text is escaped, never rendered unsanitized.
window.safeHtml = function safeHtml(html) {
    const value = String(html ?? '');
    if (window.DOMPurify) return window.DOMPurify.sanitize(value);
    return value.replace(/[&<>"']/g, ch => `&#${ch.charCodeAt(0)};`);
};
