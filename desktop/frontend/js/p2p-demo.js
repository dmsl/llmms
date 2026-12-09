// Peer2Peer on the website as the LLMMS+ demo network: the Python peers of llmms-p2p, reached
// through /llmms/peerN/ the way the demo pages reach them. It does not touch the Rust node or
// the desktop app. chat-app.js chooses between the two with PEER2PEER_ON_WEBSITE.
(function () {
    const PEER = 1;                                    // the peer this chat asks; it finds the others
    const base = `${location.origin}/llmms/peer${PEER}`;

    // "Auto" first, then the models the network lists, the most widely held first.
    async function models() {
        const response = await fetch(`${base}/api/network`);
        if (!response.ok) throw new Error(`The demo network does not answer (${response.status}).`);
        const { models } = await response.json();
        const named = Object.entries(models).sort((a, b) => b[1].holders - a[1].holders).map(([id]) => id);
        return [
            { id: 'auto', name: 'auto', displayName: 'Auto (LLMMS Select)', toolSupport: false },
            ...named.map(id => ({ id, name: id, displayName: id, toolSupport: false }))
        ];
    }

    // Reads the lines the peer sends, one JSON object per line.
    async function lines(response, handle) {
        const reader = response.body.getReader(), decoder = new TextDecoder();
        let rest = '';
        for (;;) {
            const { value, done } = await reader.read();
            if (done) break;
            rest += decoder.decode(value, { stream: true });
            const parts = rest.split('\n');
            rest = parts.pop();
            parts.filter(Boolean).forEach(line => handle(JSON.parse(line)));
        }
    }

    const failed = async response => {
        let why = response.statusText;
        try { why = (await response.json()).detail; } catch {}
        // A rejected request lists what was wrong with it.
        if (Array.isArray(why)) why = why.map(item => `${item.loc?.slice(1).join('.')} ${item.msg}`).join('; ');
        return new Error(typeof why === 'string' && why ? why : `The demo network answered ${response.status}.`);
    };

    // The last few turns, as the model should see them: only what was said, not errors or tool calls.
    function earlier(history) {
        return (history || [])
            .filter(m => (m.role === 'user' || m.role === 'assistant') && typeof m.content === 'string'
                && m.content.trim() && !m.content.startsWith('Error:') && !m.tool_calls)
            .slice(-6)
            .map(m => ({ role: m.role, content: m.content.slice(0, 8000) }));
    }

    // Auto: the peer runs Select, Lookup and the call, and sends one line per finished step.
    async function auto(prompt, history, emit, signal) {
        const response = await fetch(`${base}/api/query`, {
            method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ prompt, history }), signal
        });
        if (!response.ok) throw await failed(response);
        let answer = null, problem = '';
        await lines(response, step => {
            if (step.step === 'select') emit({ type: 'select', capabilities: step.capabilities });
            if (step.step === 'answer') answer = step;
            else if (step.step === 'error') problem = step.text;
        });
        if (!answer) throw new Error(problem || 'No peer could answer.');
        return answer;
    }

    // A model picked from the list: Lookup for that model, then the endpoint it returned.
    async function chosen(model, prompt, history, signal) {
        const found = await fetch(`${base}/api/lookup?model=${encodeURIComponent(model)}`, { signal });
        if (!found.ok) throw await failed(found);
        const lookup = await found.json();
        if (!lookup.endpoint) throw new Error(`No peer can run ${model}.`);
        const response = await fetch(`${location.origin}/llmms/${lookup.endpoint.path}`, {
            method: 'POST', headers: { 'Content-Type': 'application/json' }, signal,
            body: JSON.stringify({ model, messages: [...history, { role: 'user', content: prompt }] })
        });
        if (!response.ok) throw await failed(response);
        return { ...await response.json(), model, served_by: lookup.endpoint.peer };
    }

    // The typed question goes to the network (a peer takes up to 4000 characters) with the last
    // few turns: Select reads only the question. No tools, files or document passages.
    // Same arguments and result as askAgent, so chat-app.js can call either.
    async function ask(prompt, tools, model, history, file, sessionId, mode, handlers) {
        const emit = event => handlers?.onEvent?.(event);
        prompt = (handlers?.typedQuestion || prompt).slice(0, 4000);
        const answer = model === 'auto'
            ? await auto(prompt, earlier(history), emit, handlers?.abortSignal)
            : await chosen(model, prompt, earlier(history), handlers?.abortSignal);
        emit({ type: 'served_model', model: answer.model, peer: answer.served_by });
        const choice = answer.choices[0];
        return { text: choice.message.content || '', finishReason: choice.finish_reason || 'stop', usage: answer.usage };
    }

    window.llmmsDemo = { models, ask };
})();
