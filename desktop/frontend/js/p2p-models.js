// Desktop app only: the Models window. What is on this computer, what can be downloaded from
// Hugging Face, and what other devices hold. Names come from strangers and from the internet:
// they are only ever put in as text.
(function () {
    const invoke = window.__TAURI__?.core?.invoke;
    if (!invoke) return;

    const el = (tag, cls, text) => {
        const node = document.createElement(tag);
        if (cls) node.className = cls;
        if (text !== undefined) node.textContent = text;
        return node;
    };
    const size = mb => mb >= 1024 ? `${(mb / 1024).toFixed(1)} GB` : `${Math.max(1, Math.round(mb))} MB`;
    const bytes = n => size(n / (1 << 20));
    const plural = (n, word) => `${n} ${word}${n === 1 ? '' : 's'}`;
    const button = (label, run) => {
        const b = el('button', 'ds-btn plain-btn', label);
        b.type = 'button';
        b.onclick = run;
        return b;
    };

    const plain = error => {
        const text = String(error);
        if (/Hugging Face|download failed|the connection broke/.test(text) && /io:|dns|refused|timed? ?out|broke|resolve/i.test(text))
            return 'Could not reach huggingface.co. Check your internet connection and try again.';
        return text;
    };

    const style = `
        #p2p-models{width:min(640px,94vw);max-height:86vh;padding:18px;border:1px solid var(--border);border-radius:var(--radius);background:var(--bg);color:var(--text);font-size:0.85rem}
        #p2p-models ul{list-style:none;margin:8px 0;padding:0}
        #p2p-models li{border:1px solid var(--border);border-radius:var(--radius);padding:8px 10px;margin:6px 0;overflow-wrap:anywhere}
        #p2p-models .line{display:flex;gap:8px;align-items:center;justify-content:space-between}
        #p2p-models small{display:block;color:var(--muted)}
        #p2p-models .warn{color:#c0392b}
        #p2p-models input[type=text]{flex:1;min-width:0;padding:6px 8px;border:1px solid var(--border);border-radius:var(--radius);background:transparent;color:var(--text)}
        #p2p-models .meter{height:6px;background:var(--border);border-radius:3px;margin-top:6px}
        #p2p-models .meter i{display:block;height:100%;background:var(--accent);border-radius:3px}
        #p2p-models .tabs button[aria-selected=true]{border-color:var(--accent);color:var(--accent)}`;

    window.llmmsModels = async function () {
        // The node does the downloading: start it first (it asks once whether to join).
        try { await invoke('p2p_start'); } catch (error) { return window.alert(`Peer2Peer: ${error}`); }

        const dialog = el('dialog');
        dialog.id = 'p2p-models';
        const note = el('p', 'warn');
        const engine = el('ul');
        const downloads = el('ul'), mine = el('ul'), results = el('ul'), remote = el('ul');
        const disk = el('small');
        const words = el('input');
        words.type = 'text';
        words.placeholder = 'For example: smollm2, qwen, llama';
        const share = el('input');
        share.type = 'checkbox';
        share.checked = true;
        const peers = el('input');
        peers.type = 'checkbox';
        peers.checked = true;
        const unverified = new Set();
        const drawn = new Map();
        let tab = 'mine';

        const card = (title, detail, ...controls) => {
            const item = el('li'), line = el('div', 'line'), what = el('div', '', title);
            what.append(el('small', '', detail));
            line.append(what, ...controls);
            item.append(line);
            return item;
        };
        // Redraw a list only when it changed, so that buttons stay put under the pointer.
        const fill = (list, data, make) => {
            const state = JSON.stringify(data);
            if (drawn.get(list) === state) return;
            drawn.set(list, state);
            list.replaceChildren(...make());
        };
        const complain = error => { note.textContent = error ? plain(error) : ''; };
        const act = async (command, args) => {
            complain();
            try { await invoke(command, args); } catch (error) { complain(error); }
            drawn.clear();
            await refresh();
        };
        // A second click is needed before something is thrown away.
        const twice = (label, run) => {
            const b = button(label, () => {
                if (b.dataset.sure) return run();
                b.dataset.sure = '1';
                b.textContent = 'Click again';
                setTimeout(() => { delete b.dataset.sure; b.textContent = label; }, 3000);
            });
            return b;
        };

        async function refresh() {
            let m;
            try { m = await invoke('my_models'); } catch (error) { return complain(error); }
            fill(mine, [m.models, m.memory_mb], () => m.models.length ? m.models.map(model => {
                const label = el('label'), box = el('input');
                box.type = 'checkbox';
                box.checked = model.shared;
                box.onchange = () => act('share_model', { name: model.name, shared: box.checked });
                label.append(box, ' Share');
                const detail = [size(model.megabytes), model.catalog_id ? 'Auto can choose it' : 'pick it by name',
                    model.megabytes > m.memory_mb ? 'larger than your memory for models' : ''].filter(Boolean).join(' · ');
                return card(model.file.replace(/\.gguf$/, ''), detail, label, twice('Delete', () => act('remove_model', { name: model.name })));
            }) : [card('No models here yet', 'Find one under "Find and download".')]);
            fill(engine, m.engine, () => m.engine.map(model => {
                const label = el('label'), box = el('input');
                box.type = 'checkbox';
                box.checked = model.shared;
                box.onchange = () => act('share_model', { name: model.name, shared: box.checked });
                label.append(box, ' Share');
                return card(model.name, ['from Ollama or vLLM', model.known ? 'Auto can choose it' : 'pick it by name'].join(' · '), label);
            }));
            fill(downloads, m.downloads, () => m.downloads.map(d => {
                const running = d.state === 'downloading' || d.state === 'preparing';
                const from = d.devices ? ` from ${d.sha256 ? '' : 'Hugging Face and '}${plural(d.devices, 'device')}` : '';
                const detail = d.state === 'downloading' ? `Downloading${from}: ${bytes(d.have)} of ${bytes(d.size)}`
                    : d.state === 'preparing' ? 'Checked. Trying it out…'
                    : d.state === 'stopped' ? `Paused: ${bytes(d.have)} of ${bytes(d.size || 0)}` : `Failed: ${plain(d.state)}`;
                const controls = d.state === 'downloading' ? [button('Pause', () => act('stop_download', { file: d.file }))]
                    : running ? []
                    : [button('Continue', () => d.sha256
                        ? act('copy_model', { name: d.file.replace(/\.gguf$/, ''), sha256: d.sha256, megabytes: Math.round(d.size / 1048576), source: d.repo || null, trust: true, shared: share.checked })
                        : act('download_model', { repo: d.repo, file: d.file, size: d.size, shared: share.checked, peers: peers.checked })),
                       twice('Discard', () => act('discard_download', { file: d.file }))];
                const item = card(d.file.replace(/\.gguf$/, ''), detail, ...controls);
                const meter = el('div', 'meter'), bar = el('i');
                bar.style.width = `${d.size ? Math.min(100, 100 * d.have / d.size) : 0}%`;
                meter.append(bar);
                item.append(meter);
                return item;
            }));
            disk.textContent = `${size(m.free_mb)} free · up to ${size(m.memory_mb)} of memory for models · kept in ${m.folder}`;
            if (tab === 'net') network();
        }

        async function network() {
            try {
                const found = await invoke('network_models');
                fill(remote, [found, [...unverified]], () => found.length ? found.map(m => {
                    const warned = unverified.has(m.sha256);
                    const take = button(m.here ? 'Downloaded' : warned ? 'Download anyway' : 'Download', async () => {
                        take.disabled = true;
                        complain();
                        try {
                            await invoke('copy_model', { name: m.name, sha256: m.sha256, megabytes: m.megabytes, source: m.source, trust: warned, shared: share.checked });
                            unverified.delete(m.sha256);
                        } catch (error) {
                            if (String(error) === 'unverified') unverified.add(m.sha256); else complain(error);
                        }
                        drawn.clear();
                        refresh();
                    });
                    take.disabled = m.here;
                    const item = card(m.name, [size(m.megabytes), plural(m.devices, 'device'), m.known ? 'Auto can choose it' : 'pick it by name'].join(' · '), take);
                    if (warned && !m.here) item.append(el('small', 'warn', 'Could not be checked against Hugging Face. A bad model file can harm your computer: download it only if you trust the people in this network.'));
                    return item;
                }) : [card('Nothing yet', 'No other device shares a model file right now.')]);
            } catch (error) { complain(error); }
        }

        async function files(repo, item) {
            const open = item.querySelector('ul');
            if (open) return open.remove();
            const list = el('ul');
            list.append(el('li', '', 'Looking…'));
            item.append(list);
            try {
                const found = await invoke('model_files', { repo });
                const usual = found.files.find(f => /q4[_-]k[_-]m\.gguf$/i.test(f.name)) || found.files.find(f => /(q4[_-]0|q4)\.gguf$/i.test(f.name));
                const ordered = usual ? [usual, ...found.files.filter(f => f !== usual)] : found.files;
                list.replaceChildren(el('li', '', [`licence: ${found.license}`, found.known ? 'Auto can choose it' : 'Auto cannot choose it', found.gated ? 'needs a Hugging Face account: not supported' : ''].filter(Boolean).join(' · ')),
                    ...ordered.map(f => {
                        const detail = [bytes(f.size), f === usual ? 'the usual choice' : '', !f.fits_disk ? 'not enough disk space' : !f.fits_memory ? 'larger than your memory for models' : ''].filter(Boolean).join(' · ');
                        const take = button(f.here ? 'Downloaded' : 'Download', async () => {
                            take.disabled = true;
                            await act('download_model', { repo, file: f.name, size: f.size, shared: share.checked, peers: peers.checked });
                            dialog.scrollTop = 0;
                        });
                        take.disabled = f.here || found.gated || !f.fits_disk;
                        return card(f.name.replace(/\.gguf$/, ''), detail, take);
                    }));
                if (!found.files.length) list.append(el('li', '', 'No single-file model here.'));
            } catch (error) { list.replaceChildren(el('li', '', plain(error))); }
        }

        const search = el('form', 'line');
        const go = el('button', 'ds-btn', 'Search');
        go.type = 'submit';
        search.append(words, go);
        search.onsubmit = async event => {
            event.preventDefault();
            if (!words.value.trim()) return;
            complain();
            results.replaceChildren(el('li', '', 'Searching…'));
            try {
                const found = await invoke('search_models', { words: words.value.trim() });
                results.replaceChildren(...found.map(repo => {
                    const item = el('li'), pick = button(repo.id, () => files(repo.id, item));
                    item.append(pick, el('small', '', `${repo.downloads.toLocaleString('en')} downloads last month`));
                    return item;
                }));
                if (!found.length) results.append(el('li', '', 'Nothing found.'));
            } catch (error) { results.replaceChildren(); complain(error); }
        };

        const shareLabel = el('label');
        shareLabel.append(share, ' Share what I download with the network');
        const peersLabel = el('label');
        peersLabel.append(peers, ' Also fetch from devices of the network that have the same file');
        for (const label of [peersLabel, shareLabel]) label.style.display = 'block';
        const panes = {
            mine: el('div'), find: el('div'), net: el('div')
        };
        panes.mine.append(el('small', '', 'Share: others may ask this model and copy its file.'), mine, engine, disk);
        panes.find.append(search, peersLabel, shareLabel, el('small', '', 'Searching and downloading contacts huggingface.co, which sees your network address and what you fetch. Your chats are not sent there.'), results);
        panes.net.append(el('small', '', 'Model files other devices share. Models they run with Ollama or vLLM cannot be copied: pick those in the chat list.'), remote);
        const tabs = el('div', 'tabs line');
        const names = { mine: 'On this computer', find: 'Find and download', net: 'On the network' };
        const show = which => {
            tab = which;
            complain();
            for (const [name, pane] of Object.entries(panes)) pane.hidden = name !== which;
            tabs.querySelectorAll('button').forEach(b => b.setAttribute('aria-selected', b.dataset.tab === which));
            if (which === 'net') network();
            if (which === 'find') words.focus();
        };
        for (const [name, label] of Object.entries(names)) {
            const b = button(label, () => show(name));
            b.dataset.tab = name;
            tabs.append(b);
        }
        const head = el('div', 'line');
        head.append(el('h3', '', 'Models'), button('Close', () => dialog.close()));
        dialog.append(el('style', '', style), head, tabs, note, downloads, panes.mine, panes.find, panes.net);
        document.body.append(dialog);
        dialog.showModal();
        show('mine');
        await refresh();
        const watching = setInterval(refresh, 1000);
        dialog.addEventListener('close', () => {
            clearInterval(watching);
            dialog.remove();
            window.dispatchEvent(new Event('llmms-models-changed'));
        });
    };
})();
