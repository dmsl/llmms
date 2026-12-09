// The browser's own lookups (public sources that allow requests from a web page), offered to the
// model as ordinary tools next to the MCP tools. They join the same tool list, so a question that
// does not need them does not pay for them: see chat/tool-select.js.

const query = { type: 'string', description: 'What to look for, in a few words' };
const limit = { type: 'integer', description: 'How many results, 1 to 12' };
const tool = (name, description, extra = {}) => ({
    name,
    source: 'web',
    description,
    parameters: { type: 'object', properties: { query, limit, ...extra }, required: ['query'] }
});

export const WEB_TOOLS = [
    tool('search_web', 'Search public sources at once for facts, news, papers, tech and weather. For the weather put the place in the query, for example "weather in Nicosia".', {
        category: { type: 'string', enum: ['general', 'academic', 'news', 'weather', 'tech'], description: 'Optional: the kind of source to prefer' }
    }),
    tool('search_wikipedia', 'Search Wikipedia articles for facts about people, places, events and concepts.'),
    tool('search_wikidata', 'Look up people, places, organisations and things in Wikidata.'),
    tool('search_crossref', 'Search scholarly papers, journals and DOIs in Crossref.'),
    tool('search_europepmc', 'Search medical and life science papers in Europe PMC.'),
    tool('search_gdelt', 'Search recent news articles from around the world in GDELT.'),
    tool('search_hn', 'Search Hacker News stories and discussions about software and technology.')
];

export const isWebTool = name => WEB_TOOLS.some(item => item.name === name);
