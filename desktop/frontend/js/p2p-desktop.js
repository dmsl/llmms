// Desktop app only: the settings of the LLM-MS+ node inside the app. On the website there is no
// node inside, so this file does nothing there.
(function () {
    const invoke = window.__TAURI__?.core?.invoke;
    if (!invoke) return;

    const el = (tag, props = {}, ...children) => {
        const node = Object.assign(document.createElement(tag), props);
        node.append(...children);
        return node;
    };
    const field = 'width:100%;padding:6px 8px;border:1px solid var(--border);border-radius:var(--radius);background:transparent;color:var(--text);';
    const row = (label, control) => el('label', { style: 'display:block;margin:10px 0;font-size:0.8rem;' }, label, control);

    window.llmmsNetworkSettings = async function () {
        const { config, models_folder } = await invoke('p2p_get');
        const mode = el('select', { style: field },
            el('option', { value: '', textContent: 'Ask me when I first use Peer2Peer' }),
            el('option', { value: 'network', textContent: 'Join the network' }),
            el('option', { value: 'local', textContent: 'Use only this device' }));
        mode.value = config.mode;
        const memory = el('input', { type: 'number', min: 0, step: 100, value: config.memory_mb, style: field });
        const models = el('input', { value: config.models, placeholder: models_folder, style: field });
        const engine = el('input', { value: config.engine, placeholder: 'http://127.0.0.1:11434', style: field });
        const names = el('textarea', { value: config.engine_names, rows: 3, style: field,
            placeholder: '{"llama3.2:1b": "meta-llama/Llama-3.2-1B-Instruct"}' });
        const trust = el('input', { type: 'checkbox', checked: config.trust_names });
        const bootstrap = el('textarea', { value: config.bootstrap, rows: 3, style: field, placeholder: '/ip4/…/tcp/4001/p2p/…' });
        const problem = el('div', { style: 'color:#c0392b;font-size:0.8rem;' });

        const dialog = el('dialog', {
            style: 'width:min(480px,92vw);padding:20px;border:1px solid var(--border);border-radius:var(--radius);background:var(--bg);color:var(--text);'
        },
            el('h3', { textContent: 'Peer2Peer settings', style: 'font-weight:600;margin-bottom:6px;' }),
            row('Network', mode),
            row('Memory offered to hold models (MB)', memory),
            row('Folder with model files (.gguf)', models),
            row('Ollama or vLLM on this computer (optional)', engine),
            row('Their model names in ModelDB (JSON, optional)', names),
            row('', el('span', {}, trust, ' Believe other devices’ model names (anyone can claim a strong model)')),
            row('Public nodes, one address per line', bootstrap),
            el('p', { textContent: 'Saving restarts the app.', style: 'font-size:0.75rem;color:var(--muted);' }),
            problem);
        const save = el('button', { type: 'button', className: 'ds-btn', textContent: 'Save and restart' });
        const cancel = el('button', { type: 'button', className: 'ds-btn plain-btn', textContent: 'Cancel' });
        cancel.onclick = () => dialog.close();
        save.onclick = async () => {
            try {
                await invoke('p2p_set', { config: {
                    mode: mode.value, memory_mb: Math.max(0, Math.floor(Number(memory.value) || 0)), models: models.value.trim(),
                    engine: engine.value.trim(), engine_names: names.value.trim(), trust_names: trust.checked,
                    bootstrap: bootstrap.value.trim()
                } });
            } catch (error) { problem.textContent = String(error); }
        };
        dialog.append(el('div', { style: 'display:flex;gap:8px;justify-content:flex-end;margin-top:12px;' }, cancel, save));
        dialog.addEventListener('close', () => dialog.remove());
        document.body.append(dialog);
        dialog.showModal();
    };
})();
