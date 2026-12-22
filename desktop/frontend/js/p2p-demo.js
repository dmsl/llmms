// Peer2Peer on the website as the LLMMS+ demo network: the Python peers of llmms-p2p, reached
// through /llmms/peerN/ the way the demo pages reach them. It does not touch the Rust node or
// the desktop app. llm-provider-adapters.js comes here for the models and the answers, so the
// rest of the chat works the same with Peer2Peer on or off.
(function () {
    const PEER = 1;                                    // the peer this chat asks; it finds the others
    const base = `${location.origin}/llmms/peer${PEER}`;

    // "Auto" first, then the models the network lists, the most widely held first, each with
    // what it can do and the context size it is loaded with.
    async function models() {
        const response = await fetch(`${base}/api/network`);
        if (!response.ok) throw new Error(`The demo network does not answer (${response.status}).`);
        const { models } = await response.json();
        const named = Object.entries(models).sort((a, b) => b[1].holders - a[1].holders).map(([id, info]) => ({
            id, name: id, displayName: id,
            toolSupport: Boolean(info.capabilities?.includes('tools')),
            vision: Boolean(info.capabilities?.includes('vision')),
            contextWindow: info.context || null
        }));
        // Auto chooses after the question is sent: pictures and tools go only to a model that
        // can take them (the peer's rule).
        const smallest = Math.min(...named.map(m => m.contextWindow).filter(Boolean));
        return [
            { id: 'auto', name: 'auto', displayName: 'Auto (LLMMS Select)', toolSupport: false,
                vision: named.some(m => m.vision), contextWindow: Number.isFinite(smallest) ? smallest : null },
            ...named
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

    // What a peer takes, in Ollama's form: text, pictures as base64, tool calls and results.
    const plain = messages => messages.map(({ role, content, name, tool_calls }) => {
        const parts = Array.isArray(content) ? content : [{ text: String(content || '') }];
        const images = parts.filter(part => part.image_url).map(part => part.image_url.url.split(',')[1]);
        return {
            role: role === 'developer' ? 'system' : role,
            content: parts.filter(part => !part.image_url).map(part => part.text || '').join('\n'),
            ...(images.length && { images }),
            ...(tool_calls && { tool_calls: tool_calls.map(({ function: call }) => ({
                function: { name: call.name, arguments: typeof call.arguments === 'string' ? JSON.parse(call.arguments || '{}') : call.arguments }
            })) }),
            ...(role === 'tool' && { tool_name: name })
        };
    });

    // Which model and peer answer, and what the picture of the search needs, kept with the reply.
    // Sent when the answer starts, not after it. The fallback has no search: the asked peer ran
    // it itself, which the picture shows.
    function announce(emit, model, peer, lookup) {
        const search = lookup?.discover || { rounds: [], records_from: [], holders: [{ peer }] };
        emit({ type: 'served_model', model, peer });
        emit({ type: 'lookup', lookup: {
            model, asked: PEER, endpoint: { peer },
            discover: {
                rounds: search.rounds.map(round => round.map(({ peer, new: named, answered, returned }) => ({ peer, new: named, answered, returned }))),
                records_from: search.records_from, holders: search.holders.map(holder => holder.peer)
            }
        } });
    }

    // Auto: Select reads only the typed question and picks the model, which gets all the
    // messages and the tools. The peer sends one line per finished step.
    async function auto(question, messages, tools, emit, signal) {
        const last = messages[messages.length - 1];
        const prompt = question || last.content;
        const history = messages.slice(0, -1);
        // The question with its document text is not what Select should read.
        if (last.content !== prompt) history.push({ role: 'system', content: last.content });
        const { images } = last;
        const response = await fetch(`${base}/api/query`, {
            method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ prompt, history, images, tools }), signal
        });
        if (!response.ok) throw await failed(response);
        let answer = null, problem = '', announced = false;
        const lookups = new Map();
        await lines(response, step => {
            if (step.step === 'select') emit({ type: 'select', capabilities: step.capabilities, ranked: step.shortlist, offered: step.offered });
            if (step.step === 'lookup') lookups.set(step.model, step);
            if (step.step === 'delta') {
                // Who answers is known when the text starts, so it is shown before the text.
                if (!announced && step.model) {
                    announce(emit, step.model, step.peer, lookups.get(step.model));
                    announced = true;
                }
                emit({ type: 'delta', delta: step.text });
            }
            if (step.step === 'answer') answer = step;
            else if (step.step === 'error') problem = step.text;
        });
        if (!answer) throw new Error(problem || 'No peer could answer.');
        if (!announced) announce(emit, answer.model, answer.served_by, lookups.get(answer.model));
        return { ...answer, lookup: lookups.get(answer.model) };
    }

    // A known model: Lookup for it, then the endpoint it returned.
    async function chosen(model, messages, tools, emit, signal) {
        const found = await fetch(`${base}/api/lookup?model=${encodeURIComponent(model)}`, { signal });
        if (!found.ok) throw await failed(found);
        const lookup = await found.json();
        if (!lookup.endpoint) throw new Error(`No peer can run ${model}.`);
        announce(emit, model, lookup.endpoint.peer, lookup);
        const response = await fetch(`${location.origin}/llmms/${lookup.endpoint.path}`, {
            method: 'POST', headers: { 'Content-Type': 'application/json' }, signal,
            body: JSON.stringify({ model, messages, tools, stream: true })
        });
        if (!response.ok) throw await failed(response);
        // The text comes as the model writes it, then one line with the rest.
        let text = '', done = null;
        await lines(response, part => {
            if (part.error) throw new Error(part.error);
            if (part.delta) { text += part.delta; emit({ type: 'delta', delta: part.delta }); }
            if (part.done) done = part.done;
        });
        if (!done) throw new Error(`peer${lookup.endpoint.peer} stopped before the answer was complete.`);
        return {
            choices: [{ message: { role: 'assistant', content: text, tool_calls: done.tool_calls }, finish_reason: done.finish_reason }],
            usage: done.usage, model, served_by: lookup.endpoint.peer, lookup
        };
    }

    // The model Select picked, kept for the later steps of the same reply (a lookup result
    // going back to the model). One reply has one abort signal.
    const picked = new WeakMap();

    // Same request and result as the other providers. No limit is set on the answer.
    async function complete({ model, messages, toolSchemas, allowTools, signal }, handlers) {
        const tools = allowTools && toolSchemas?.length
            ? toolSchemas.map(({ name, description, parameters }) => ({ type: 'function', function: { name, description, parameters } }))
            : undefined;
        const emit = event => handlers?.onEvent?.(event);
        const route = model === 'auto' && !picked.has(signal);
        const answer = route
            ? await auto(handlers?.typedQuestion, plain(messages), tools, emit, signal)
            : await chosen(model === 'auto' ? picked.get(signal) : model, plain(messages), tools, emit, signal);
        if (route && signal) picked.set(signal, answer.model);
        const choice = answer.choices[0];
        return { text: choice.message.content || '', message: choice.message, finishReason: choice.finish_reason || 'stop', usage: answer.usage };
    }

    window.llmmsDemo = { models, complete };
})();
