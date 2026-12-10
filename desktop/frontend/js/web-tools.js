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

// Greek words for ranking only (never sent to the model), so a Greek question finds the tool
// when the match is by words. Keyed by tool name, MCP tools included.
export const GREEK_WORDS = {
    search_web: 'αναζήτηση στο διαδίκτυο ειδήσεις καιρός θερμοκρασία πρόγνωση βροχή άνεμος γεγονότα',
    search_wikipedia: 'βικιπαίδεια εγκυκλοπαίδεια άρθρο πρόσωπο τόπος γεγονός έννοια',
    search_wikidata: 'βικιδεδομένα πρόσωπα τόποι οργανισμοί πράγματα',
    search_crossref: 'επιστημονικές εργασίες δημοσιεύσεις περιοδικά άρθρα έρευνα',
    search_europepmc: 'ιατρική βιοεπιστήμες εργασίες υγεία νόσος έρευνα',
    search_gdelt: 'τελευταία νέα ειδήσεις άρθρα από όλο τον κόσμο',
    search_hn: 'hacker news λογισμικό τεχνολογία συζητήσεις',
    list_skills: 'δεξιότητες ικανότητες λίστα κατηγορίες',
    best_models: 'καλύτερα μοντέλα κατάταξη τοπ επιλογή',
    find_models: 'εύρεση μοντέλων αναζήτηση φίλτρα',
    model_scores: 'βαθμολογίες μοντέλου αποτελέσματα επιδόσεις',
    compare_models: 'σύγκριση μοντέλων διαφορές'
};
