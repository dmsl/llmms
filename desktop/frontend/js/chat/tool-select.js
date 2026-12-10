// Which tool definitions travel with a request. If they fit, all are sent. If
// not, long descriptions are shortened, and if that is not enough the model gets
// the tools closest to the question plus one that finds the others, so no tool
// is ever out of reach.

import { bm25Scores } from '../rag/search.js';
import { GREEK_WORDS } from '../web-tools.js';
import { clipMiddle } from './agent.js';
import { estimateTokens } from './context.js';

const BUDGET_SHARE = 0.25; // of the model's context window
const BUDGET_MAX = 10000;
const SEND_ALL_MAX = 20; // models choose badly among very many tools
const FIRST_PICK = 8;
const FOUND_PICK = 5;
const MIN_PICK = 2;
const RANK_WAIT_MS = 8000;

const size = tool => estimateTokens(JSON.stringify({ name: tool.name, description: tool.description, parameters: tool.parameters }));
const total = tools => tools.reduce((sum, tool) => sum + size(tool), 0);
const clip = (text, max) => (text.length > max ? `${text.slice(0, max)}…` : text);
const firstSentence = tool => clip(String(tool.description || '').trim().split(/(?<=\.)\s|\n/)[0], 300);

// What a tool is searched by.
const indexText = tool => `${tool.name.replace(/[_-]+/g, ' ')}. ${firstSentence(tool)} ${GREEK_WORDS[tool.name] || ''}`.trim();

// Types, names, enums and required fields stay; only prose is cut.
function shorten(schema) {
    if (Array.isArray(schema)) return schema.map(shorten);
    if (!schema || typeof schema !== 'object') return schema;
    const out = {};
    for (const [key, value] of Object.entries(schema)) {
        if (key === 'examples' || key === '$schema') continue;
        if (key === 'description' && typeof value === 'string') out[key] = clip(value, 160);
        // The keys here are parameter names, whatever they are called.
        else if (['properties', '$defs', 'definitions'].includes(key)) out[key] = Object.fromEntries(Object.entries(value || {}).map(([name, item]) => [name, shorten(item)]));
        else if (['enum', 'const', 'default', 'required'].includes(key)) out[key] = value;
        else out[key] = shorten(value);
    }
    return out;
}

// A required value often comes from another tool, named in its description
// ("use search_locations to get coordinates"). Those tools are needed too.
function helpers(tool, catalog) {
    const text = (tool.parameters?.required || []).map(name => tool.parameters.properties?.[name]?.description || '').join(' ');
    const words = new Set(text.split(/[^a-zA-Z0-9_-]+/));
    return catalog.filter(other => other !== tool && words.has(other.name));
}

// By meaning when the search model answers in time, otherwise by shared words.
async function score(query, texts, rank) {
    let timer;
    try {
        if (rank) {
            const late = new Promise((resolve, reject) => { timer = setTimeout(() => reject(new Error('not ready yet')), RANK_WAIT_MS); });
            return await Promise.race([rank([query], texts), late]);
        }
    } catch (error) {
        console.warn('[tools] Matching by words instead:', error.message);
    } finally {
        clearTimeout(timer);
    }
    return bm25Scores(query, texts.map(text => ({ text })));
}

// `active` is the list to send; find() adds to it. Tools in `pinned` are always
// sent, and `used` holds the names this chat has already called.
export async function createToolBox(tools, { limit, query, used, pinned = () => false, rank }) {
    const fixed = tools.filter(tool => pinned(tool.name));
    let catalog = tools.filter(tool => !pinned(tool.name));
    const budget = Math.min(Math.round(limit * BUDGET_SHARE), BUDGET_MAX) - total(fixed);
    const fits = () => total(catalog) <= budget && catalog.length <= SEND_ALL_MAX;
    const everything = () => ({ active: [...fixed, ...catalog], finderName: null });

    if (fits()) return everything();
    // Read before shortening, which can cut a tool's name out of a description.
    const needs = new Map(catalog.map(tool => [tool.name, helpers(tool, catalog).map(other => other.name)]));
    const withHelpers = tool => [tool, ...needs.get(tool.name).map(name => catalog.find(other => other.name === name))];

    if (total(catalog) > budget) catalog = catalog.map(tool => ({ ...tool, description: clipMiddle(tool.description || '', 600), parameters: shorten(tool.parameters) }));
    if (fits() || catalog.length <= MIN_PICK) return everything();

    const texts = catalog.map(indexText);
    const closest = async text => {
        const scores = await score(text, texts, rank);
        return catalog.map((tool, i) => i).sort((a, b) => scores[b] - scores[a]).map(i => catalog[i]);
    };

    const chosen = new Set(catalog.filter(tool => used.has(tool.name)));
    let spent = total([...chosen]);
    for (const tool of await closest(query)) {
        if (chosen.size >= FIRST_PICK) break;
        const group = withHelpers(tool).filter(item => !chosen.has(item));
        if (!group.length || (chosen.size >= MIN_PICK && spent + total(group) > budget)) continue;
        group.forEach(item => chosen.add(item));
        spent += total(group);
    }

    const finderName = tools.some(tool => tool.name === 'find_tools') ? 'find_more_tools' : 'find_tools';
    const sources = [...new Set(catalog.map(tool => tool.source).filter(Boolean))];
    const finder = {
        name: finderName,
        description: `Only some tools are listed. ${catalog.length - chosen.size} more are available${sources.length ? ` from: ${sources.join(', ')}` : ''}. Call this when no listed tool can do what is needed.`,
        parameters: {
            type: 'object',
            properties: { query: { type: 'string', description: 'What you need to do, in a few English words' } },
            required: ['query']
        }
    };
    // Catalog order, not rank order, so the list changes as little as possible.
    const active = [...fixed, finder, ...catalog.filter(tool => chosen.has(tool))];

    async function find(wanted) {
        const loaded = new Set(active.map(tool => tool.name));
        const found = [];
        let cost = 0;
        for (const tool of await closest(String(wanted || query))) {
            const group = withHelpers(tool).filter(item => !loaded.has(item.name) && !found.includes(item));
            if (!group.length) continue;
            if (found.length >= FOUND_PICK || (found.length && cost + total(group) > budget)) break;
            found.push(...group);
            cost += total(group);
        }
        if (!found.length) return 'There are no other tools.';
        active.push(...found);
        // Make room by dropping tools that were never called.
        for (let i = 0; i < active.length && total(active) - total(fixed) > budget * 1.5; i += 1) {
            const tool = active[i];
            if (tool === finder || found.includes(tool) || fixed.includes(tool) || used.has(tool.name)) continue;
            active.splice(i, 1);
            i -= 1;
        }
        return `These tools can be called now:\n${found.map(tool => `- ${tool.name}: ${firstSentence(tool)}`).join('\n')}`;
    }

    return { active, finderName, find };
}
