/**
 * Unified agent integration layer with provider adapters.
 *
 * This module keeps the tool-execution loop local, while delegating
 * provider-specific request/response normalization to the adapter layer.
 */

import { CITATION_RULE, passagePrompt } from './rag/citations.js';
import { clipMiddle, shrinkToolResults, toolResultLimit, toolResultText } from './chat/agent.js';
import { estimateTokens, fitHistory, messageTokens, replyReserve } from './chat/context.js';
import { summaryMessage, validSummary } from './chat/summary.js';
import { createToolBox } from './chat/tool-select.js';
import { isWebTool } from './web-tools.js';
import { resolveContextLimit } from './llm-provider-adapters.js';
import { getTimerManager } from './utils/timer-manager.js';
import {
  DEFAULT_PROVIDER_SETTINGS,
  detectProviderTypeFromBaseUrl,
  getProviderLabel,
  listProviderModels,
  normalizeProviderSettings,
  probeToolSupport,
  requestProviderCompletion
} from './llm-provider-adapters.js';
import {
  gatherEvidence,
  searchWikipedia,
  searchWikidata,
  searchCrossref,
  searchEuropePMC,
  searchGDELT,
  searchHN
} from './searchProviders.js';

const RAG_ENDPOINT = 'https://chatucy.cs.ucy.ac.cy/api/rag_retrieve';
// Maps a chat to its random server-side document session.
const SERVER_RAG_SESSIONS_KEY = 'chatucy:server-rag-sessions';
const LLM_MAX_RETRIES = 2;
const TOOL_RESULT_CHAR_LIMIT = 16000;
const KEPT_RESULT_CHARS = 1500;
const AGENT_MAX_STEPS = 50; // real tasks on files take many steps
const MODEL_CAPABILITY_CACHE_TTL_MS = 5 * 60 * 1000;
const MINI_SEARCH_MAX_STEPS = 2;
const MINI_SEARCH_TIMEOUT_MS = 9000;
const MINI_SEARCH_DEFAULT_LIMIT = 6;
const MINI_SEARCH_TOOL_REGEX = /<mini_tool>\s*([\s\S]*?)\s*<\/mini_tool>/i;

let modelCapabilityCache = new Map();
let modelCapabilityCacheLoadedAt = 0;
let modelCapabilityInFlight = null;

const TOOL_SUPPORTED_MODELS = [
  'llama3.1', 'llama3.2', 'llama3.3', 'llama4', 'llama3-groq-tool-use',
  'mistral', 'mistral-nemo', 'mistral-small', 'mistral-small3.1', 'mistral-small3.2', 'mistral-large', 'mixtral',
  'qwen2', 'qwen2.5', 'qwen2.5-coder', 'qwen3', 'qwen3-coder', 'qwen3-vl', 'qwq',
  'deepseek-r1', 'deepseek-v3.1',
  'granite3-dense', 'granite3-moe', 'granite3.1-dense', 'granite3.1-moe', 'granite3.2', 'granite3.2-vision', 'granite3.3', 'granite4',
  'command-r', 'command-r-plus', 'command-r7b', 'command-r7b-arabic', 'command-a',
  'gpt-oss', 'gpt-oss-safeguard',
  'ministral-3', 'devstral',
  'phi4-mini',
  'hermes3', 'nemotron', 'nemotron-mini',
  'athene-v2', 'aya-expanse', 'firefunction-v2',
  'cogito', 'magistral', 'smollm2'
];

const BROWSER_SESSION_START_TOOL_PATTERNS = [
  /^browser_start(?:_|$)/i,
  /(?:^|_)start_session(?:_|$)/i,
  /(?:^|_)create_session(?:_|$)/i,
  /(?:^|_)new_context(?:_|$)/i,
  /(?:^|_)new_page(?:_|$)/i
];

const BROWSER_SESSION_STOP_TOOL_PATTERNS = [
  /^browser_close(?:_|$)/i,
  /(?:^|_)stop_session(?:_|$)/i,
  /(?:^|_)end_session(?:_|$)/i
];

function normalizeModelId(modelName) {
  return String(modelName || '').trim().toLowerCase();
}

function baseModelId(modelName) {
  return normalizeModelId(modelName).split(':')[0];
}

function inferToolsSupportFromModelName(modelName) {
  const normalized = normalizeModelId(modelName);
  if (!normalized) return false;

  const baseId = baseModelId(normalized);
  return TOOL_SUPPORTED_MODELS.some((supported) =>
    baseId.includes(supported.toLowerCase()) || supported.toLowerCase().includes(baseId)
  );
}

export function getProviderSettings() {
  const fromWindow = window.LLM_PROVIDER_SETTINGS;
  if (fromWindow) {
    return normalizeProviderSettings(fromWindow);
  }

  const raw = localStorage.getItem('llm_base_url_v1');
  if (!raw) {
    return normalizeProviderSettings(DEFAULT_PROVIDER_SETTINGS);
  }

  try {
    return normalizeProviderSettings(JSON.parse(raw));
  } catch {
    return normalizeProviderSettings({
      baseUrl: raw,
      providerType: detectProviderTypeFromBaseUrl(raw)
    });
  }
}

function getCapabilityCacheKey(modelName, settings = getProviderSettings()) {
  const base = String(settings.baseUrl || '').trim().toLowerCase();
  return `${settings.providerType}::${base}::${normalizeModelId(modelName)}`;
}

function getBaseCapabilityCacheKey(modelName, settings = getProviderSettings()) {
  const base = String(settings.baseUrl || '').trim().toLowerCase();
  return `${settings.providerType}::${base}::${baseModelId(modelName)}`;
}

function getCachedToolsCapability(modelName, settings = getProviderSettings()) {
  const exactKey = getCapabilityCacheKey(modelName, settings);
  if (modelCapabilityCache.has(exactKey)) {
    return !!modelCapabilityCache.get(exactKey);
  }

  const baseKey = getBaseCapabilityCacheKey(modelName, settings);
  if (modelCapabilityCache.has(baseKey)) {
    return !!modelCapabilityCache.get(baseKey);
  }

  return null;
}

export async function refreshModelToolCapabilities({ force = false } = {}) {
  const cacheFresh = Date.now() - modelCapabilityCacheLoadedAt < MODEL_CAPABILITY_CACHE_TTL_MS;
  if (!force && cacheFresh && modelCapabilityCache.size > 0) {
    return modelCapabilityCache;
  }

  if (!force && modelCapabilityInFlight) {
    return modelCapabilityInFlight;
  }

  modelCapabilityInFlight = (async () => {
    try {
      const models = await listProviderModels(getProviderSettings(), { force });
      for (const model of models) {
        if (typeof model?.toolSupport === 'boolean') {
          modelCapabilityCache.set(getCapabilityCacheKey(model.id), model.toolSupport);
          modelCapabilityCache.set(getBaseCapabilityCacheKey(model.id), model.toolSupport);
        }
      }
      modelCapabilityCacheLoadedAt = Date.now();
      return modelCapabilityCache;
    } finally {
      modelCapabilityInFlight = null;
    }
  })();

  return modelCapabilityInFlight;
}

export function supportsTools(modelName) {
  const cached = getCachedToolsCapability(modelName);
  if (cached !== null) {
    return cached;
  }
  return inferToolsSupportFromModelName(modelName);
}

export async function supportsToolsFromProvider(modelName) {
  const settings = getProviderSettings();
  const cached = getCachedToolsCapability(modelName, settings);
  if (cached !== null) {
    return cached;
  }

  await refreshModelToolCapabilities();
  const refreshed = getCachedToolsCapability(modelName, settings);
  if (refreshed !== null) {
    return refreshed;
  }

  const probed = await probeToolSupport(settings, modelName);
  modelCapabilityCache.set(getCapabilityCacheKey(modelName, settings), probed);
  modelCapabilityCache.set(getBaseCapabilityCacheKey(modelName, settings), probed);
  modelCapabilityCacheLoadedAt = Date.now();
  return probed;
}

export async function loadAvailableModels({ force = false } = {}) {
  const models = await listProviderModels(getProviderSettings(), { force });
  for (const model of models) {
    if (typeof model?.toolSupport === 'boolean') {
      modelCapabilityCache.set(getCapabilityCacheKey(model.id), model.toolSupport);
      modelCapabilityCache.set(getBaseCapabilityCacheKey(model.id), model.toolSupport);
    }
  }
  modelCapabilityCacheLoadedAt = Date.now();
  return models;
}

export function getActiveProviderLabel() {
  return getProviderLabel(getProviderSettings().providerType);
}

export async function askAgent(
  userMessage,
  toolSchemas = [],
  model = 'llama3.2',
  conversationHistory = [],
  uploadedFile = null,
  sessionId = null,
  mode = 'agent',
  handlers = {}
) {
  const uploads = [].concat(uploadedFile || []).filter(Boolean);
  const documents = uploads.filter(file => !file.type.startsWith('image/'));
  const images = uploads.filter(file => file.type.startsWith('image/'));
  // Heavy RAG: the server only finds the relevant text; the chosen provider answers.
  const promptText = handlers?.serverRagAllowed === true
    ? await addServerDocumentContext(userMessage, documents, sessionId, handlers)
    : userMessage;

  // Peer2Peer "Auto": with tools switched on in Settings, the peers pick a model that can use them.
  // The built-in web lookups alone do not narrow the choice.
  const modelSupportsTooling = await supportsToolsFromProvider(model)
    || Boolean(model === 'auto' && (getProviderSettings().peers || getProviderSettings().node)
      && toolSchemas?.some(tool => tool.source !== 'web'));
  const aboutDocuments = Boolean(handlers?.hasPassages) || promptText !== userMessage;
  // A question about documents is answered from the passages, not from web lookups.
  if (aboutDocuments) toolSchemas = (toolSchemas || []).filter(tool => tool.source !== 'web');
  const hasAvailableTools = Array.isArray(toolSchemas) && toolSchemas.length > 0;
  const normalizedMode = mode === 'agent' ? 'agent' : 'ask';
  const sendsTools = normalizedMode === 'agent' && modelSupportsTooling && hasAvailableTools;
  const limit = await resolveContextLimit(getProviderSettings(), model, {
    override: handlers?.generation?.contextTokens,
    modelContext: handlers?.modelContext
  });
  // Many tools do not fit a request: send the ones this question needs.
  const used = new Set(conversationHistory.flatMap(message => (message.tool_calls || []).map(call => call.function?.name)));
  const local = handlers?.localTools;
  const box = sendsTools && !window.desktop?.isElectron
    ? await createToolBox(toolSchemas.map(tool => ({ ...normalizeToolSchema(tool), source: tool.source })).filter(tool => tool.name), {
      limit,
      query: handlers?.retrievalQuery || handlers?.typedQuestion || userMessage,
      used,
      pinned: name => Boolean(local?.has(name)),
      rank: handlers?.rankTools
    })
    : null;
  const tools = box ? box.active : toolSchemas;

  let messages = local ? [{ role: 'system', content: local.context }] : buildSteeringPrompts(sendsTools ? 'agent' : 'ask');
  if (box?.finderName) {
    messages.push({ role: 'system', content: `Only some of the available tools are listed. If none of them fits the task, call ${box.finderName} before saying you cannot do it.` });
  }
  // The general "ask follow-up questions" prompts work against answering from passages.
  if (aboutDocuments && normalizedMode === 'ask') messages = [];
  if (handlers?.generation?.systemPrompt) {
    messages.push({ role: 'system', content: handlers.generation.systemPrompt });
  }
  if (handlers?.workspaceInstructions?.trim()) {
    messages.push({ role: 'system', content: `Instructions for this workspace:\n${handlers.workspaceInstructions.trim()}` });
  }
  // The rule is added only when this message really carries passages.
  if (aboutDocuments) {
    messages.push({ role: 'system', content: CITATION_RULE });
  }
  // Earlier tool calls can only be sent along with tools.
  const earlier = sendsTools ? conversationHistory : conversationHistory.filter(msg => msg.role !== 'tool' && !msg.tool_calls);
  const built = await buildMessages(earlier, promptText, images.length ? images : null);
  messages = messages.concat(await trimToContext(messages, built, model, handlers, tools));

  // Questions about documents go straight to the model, with no web search tools.
  if (aboutDocuments && (normalizedMode === 'ask' || !modelSupportsTooling || !hasAvailableTools)) {
    const response = await callLLM(messages, [], model, false, {
      stream: true,
      handlers,
      abortSignal: handlers?.abortSignal || null,
      thinkingEnabled: handlers?.thinkingEnabled === true,
      thinkingSupported: handlers?.thinkingSupported === true
    });
    // Never leave a blank reply: say why there is none.
    if (String(response?.text || '').trim()) return response;
    const notice = extractFinalContent(response);
    return { ...response, text: notice, failed: true };
  }

  if (normalizedMode === 'ask' || !modelSupportsTooling || !hasAvailableTools) {
    return runMiniSearchLoop(messages, model, handlers?.typedQuestion || userMessage, {
      handlers,
      abortSignal: handlers?.abortSignal || null,
      thinkingEnabled: handlers?.thinkingEnabled === true,
      thinkingSupported: handlers?.thinkingSupported === true
    });
  }

  let iterations = 0;
  const maxIterations = local ? AGENT_MAX_STEPS : 20;
  const reserve = replyReserve(limit, {
    maxTokens: handlers?.generation?.maxTokens,
    thinking: handlers?.thinkingSupported === true && handlers?.thinkingEnabled === true
  });
  const resultLimit = toolResultLimit(limit, TOOL_RESULT_CHAR_LIMIT);
  let lastBatch = 0;
  let lastAssistantContent = '';

  while (iterations < maxIterations) {
    iterations += 1;
    // find_tools adds definitions as the task goes on.
    shrinkToolResults(messages, limit - reserve - estimateTokens(JSON.stringify(tools)), lastBatch);

    const response = await callLLM(messages, tools, model, modelSupportsTooling, {
      stream: false,
      handlers,
      abortSignal: handlers?.abortSignal || null,
      thinkingEnabled: handlers?.thinkingEnabled === true,
      thinkingSupported: handlers?.thinkingSupported === true
    });
    const assistantMessage = getAssistantMessageFromResponse(response);
    const responseContent = assistantMessage?.content;
    if (typeof responseContent === 'string' && responseContent.trim()) {
      lastAssistantContent = stripToolTags(responseContent);
    }

    const toolCalls = extractToolCalls(response, tools);
    const executionPlan = buildExecutionPlan(toolCalls);
    const normalizedToolCalls = executionPlan.map((toolCall) => ({
      id: toolCall.id,
      function: {
        name: toolCall.name,
        arguments: JSON.stringify(toolCall.args || {})
      }
    }));

    if (toolCalls.length === 0) {
      return {
        ...response,
        text: extractFinalContent(response)
      };
    }

    // A reply cut off by the length limit may hold half-written arguments.
    const cutOff = [response?.finishReason, response?.incompleteReason].some(reason => /length|max_(output_)?tokens/i.test(String(reason || '')));
    const toolResults = cutOff
      ? executionPlan.map(({ id, name }) => ({ id, name, success: false, error: 'Not run: your reply was cut off by the length limit. Send the call again, in smaller steps.' }))
      : await executeTools(executionPlan, { alreadyPlanned: true, handlers: { ...handlers, toolBox: box } });
    executionPlan.forEach(call => used.add(call.name));
    lastBatch = toolResults.length;
    const assistantContent = stripToolTags(getMessageContentText(assistantMessage?.content));
    messages.push({
      role: 'assistant',
      content: assistantContent,
      tool_calls: normalizedToolCalls
    });

    const answers = toolResults.map(result => ({
      role: 'tool',
      tool_call_id: result.id,
      name: result.name,
      content: toolResultText(result, resultLimit)
    }));
    // Later turns get the same exchange, with long output cut shorter.
    handlers?.onToolMessages?.([
      { role: 'assistant', content: assistantContent, tool_calls: normalizedToolCalls },
      ...answers.map(answer => ({ ...answer, content: clipMiddle(answer.content, KEPT_RESULT_CHARS) }))
    ]);
    messages.push(...answers);
  }

  return {
    text: lastAssistantContent
      ? `${lastAssistantContent}\n\n(Note: Agent stopped after ${maxIterations} steps to avoid an infinite loop.)`
      : `Agent reached the safety limit (${maxIterations} steps) before finishing.`,
    toolCalls: [],
    finishReason: 'max_iterations'
  };
}

function buildMiniSearchInstruction() {
  return `You can optionally call mini search tools even when native function-calling is unavailable.

If you need fresh/external information, output ONLY one command in this exact format and nothing else:
<mini_tool>{"name":"search_web","arguments":{"query":"...","category":"general","providerBudget":4,"totalLimit":12}}</mini_tool>

Available mini search tools:
- search_web: federated web evidence across registered providers
- search_wikipedia: Wikipedia search
- search_wikidata: Wikidata entity search
- search_crossref: Crossref papers
- search_europepmc: Europe PMC papers
- search_gdelt: GDELT news
- search_hn: Hacker News

Rules:
- If no lookup is needed, answer normally.
- Keep arguments as a JSON object.
- When tool results are provided later, ground the final answer in those results and cite URLs when available.`;
}

function extractMiniToolCommand(text) {
  const raw = String(text || '');
  const match = raw.match(MINI_SEARCH_TOOL_REGEX);
  if (!match) return null;

  let payload = String(match[1] || '').trim();
  payload = payload.replace(/^```(?:json)?\s*/i, '').replace(/\s*```$/i, '').trim();
  if (!payload) return null;

  try {
    const parsed = JSON.parse(payload);
    const name = typeof parsed?.name === 'string' ? parsed.name.trim() : '';
    const args = isPlainObject(parsed?.arguments) ? parsed.arguments : {};
    if (!name) return null;
    return { name, args };
  } catch {
    return null;
  }
}

function clampInteger(value, fallback, min, max) {
  const num = Number(value);
  if (!Number.isFinite(num)) return fallback;
  return Math.max(min, Math.min(max, Math.round(num)));
}

function normalizeMiniSearchArgs(args, defaultQuery) {
  const sourceArgs = isPlainObject(args) ? args : {};
  const query = String(sourceArgs.query || defaultQuery || '').trim();
  return {
    query,
    category: typeof sourceArgs.category === 'string' ? sourceArgs.category.trim().toLowerCase() : undefined,
    providerBudget: clampInteger(sourceArgs.providerBudget, 4, 1, 6),
    totalLimit: clampInteger(sourceArgs.totalLimit, 12, 1, 20),
    limit: clampInteger(sourceArgs.limit, MINI_SEARCH_DEFAULT_LIMIT, 1, 12),
    timeoutMs: clampInteger(sourceArgs.timeoutMs, MINI_SEARCH_TIMEOUT_MS, 1000, 15000)
  };
}

function isWeatherLikeMiniQuery(query) {
  const text = String(query || '');
  if (/\b(weather|temperature|forecast|rain|raining|snow|wind|humidity|uv index|sunrise|sunset|climate)\b/i.test(text)) return true;
  // Greek: accents removed, word beginnings (καιρός, καιρού, καιρό ...).
  const plain = text.normalize('NFD').replace(/\p{M}/gu, '').toLowerCase();
  return /(^|[^\p{L}])(καιρ|θερμοκρασ|προγνωσ|βροχ|χιον|ανεμ|υγρασ|ηλιοβασιλ|ηλιοδυσ|κλιμα)/u.test(plain);
}

async function executeMiniSearchCommand(command, defaultQuery) {
  const name = String(command?.name || '').trim().toLowerCase();
  const parsedArgs = normalizeMiniSearchArgs(command?.args, defaultQuery);
  if (!parsedArgs.query) {
    throw new Error('Mini search command requires a non-empty query');
  }

  if (name === 'search_web') {
    const effectiveCategory = isWeatherLikeMiniQuery(parsedArgs.query)
      ? 'weather'
      : parsedArgs.category;
    const bundle = await gatherEvidence(parsedArgs.query, {
      category: effectiveCategory,
      providerBudget: parsedArgs.providerBudget,
      totalLimit: parsedArgs.totalLimit,
      timeoutMs: parsedArgs.timeoutMs
    });
    return {
      tool: name,
      query: parsedArgs.query,
      itemCount: Array.isArray(bundle?.items) ? bundle.items.length : 0,
      sources: Array.isArray(bundle?.sources)
        ? bundle.sources.map(src => ({
            id: src.id,
            label: src.label,
            ok: src.ok !== false,
            error: src.error || null
          }))
        : [],
      items: Array.isArray(bundle?.items) ? bundle.items.slice(0, parsedArgs.totalLimit) : [],
      generatedAt: bundle?.generatedAt || new Date().toISOString()
    };
  }

  const providerMap = {
    search_wikipedia: searchWikipedia,
    search_wikidata: searchWikidata,
    search_crossref: searchCrossref,
    search_europepmc: searchEuropePMC,
    search_gdelt: searchGDELT,
    search_hn: searchHN
  };

  const providerSearch = providerMap[name];
  if (!providerSearch) {
    throw new Error(`Unknown mini search tool: ${command?.name}`);
  }

  const items = await providerSearch(parsedArgs.query, {
    timeoutMs: parsedArgs.timeoutMs,
    limit: parsedArgs.limit
  });

  return {
    tool: name,
    query: parsedArgs.query,
    itemCount: Array.isArray(items) ? items.length : 0,
    items: Array.isArray(items) ? items.slice(0, parsedArgs.limit) : [],
    generatedAt: new Date().toISOString()
  };
}

// Pass a reply on as it arrives, but never show a search command, which can
// reach us in pieces.
function hideMiniCommand(onEvent) {
  const tag = '<mini_tool>';
  let held = '';
  let isCommand = false;
  return event => {
    if (event.type !== 'delta') return onEvent?.(event);
    if (isCommand) return;
    held += event.delta || '';
    let end = held.toLowerCase().indexOf(tag);
    isCommand = end !== -1;
    if (!isCommand) {
      // Keep back an ending that may turn out to be the start of the tag.
      const open = held.lastIndexOf('<');
      end = open !== -1 && tag.startsWith(held.slice(open).toLowerCase()) ? open : held.length;
    }
    if (end > 0) onEvent?.({ type: 'delta', delta: held.slice(0, end) });
    held = held.slice(end);
  };
}

async function runMiniSearchLoop(messages, model, userMessage, options = {}) {
  const runSimpleAskFallback = () =>
    callLLM(messages, [], model, false, {
      stream: true,
      handlers: options.handlers,
      abortSignal: options.abortSignal || null,
      thinkingEnabled: options.thinkingEnabled === true,
      thinkingSupported: options.thinkingSupported === true
    });

  try {
    // The tool note goes before the question: a model answers what it read last.
    const loopMessages = [
      ...messages.slice(0, -1),
      {
        role: 'developer',
        content: buildMiniSearchInstruction()
      },
      messages[messages.length - 1]
    ];

    let lastResponse = null;
    let lastText = '';

    for (let step = 0; step < MINI_SEARCH_MAX_STEPS; step++) {
      const response = await callLLM(loopMessages, [], model, false, {
        stream: true,
        handlers: { ...options.handlers, onEvent: hideMiniCommand(options.handlers?.onEvent) },
        abortSignal: options.abortSignal || null,
        thinkingEnabled: options.thinkingEnabled === true,
        thinkingSupported: options.thinkingSupported === true
      });
      lastResponse = response;
      const assistantText = extractFinalContent(response);
      lastText = assistantText;
      const command = extractMiniToolCommand(assistantText);

      if (!command) {
        return {
          ...response,
          text: assistantText
        };
      }

      console.info('[MiniSearch] Mini API requested by model:', command.name, command.args || {});

      let toolPayload;
      try {
        toolPayload = await executeMiniSearchCommand(command, userMessage);
        console.info('[MiniSearch] Mini API call succeeded:', command.name, {
          items: Array.isArray(toolPayload?.items) ? toolPayload.items.length : 0
        });
      } catch (error) {
        console.warn('[MiniSearch] Mini API call failed; falling back to simple ask mode:', command.name, error);
        return runSimpleAskFallback();
      }

      loopMessages.push({
        role: 'assistant',
        content: assistantText
      });
      loopMessages.push({
        role: 'user',
        content: [
          'Mini tool result JSON:',
          JSON.stringify(toolPayload),
          'Now provide the best final answer for the original user request using this result.'
        ].join('\n')
      });
    }

    return {
      ...(lastResponse || {}),
      text: lastText || `Mini search loop stopped after ${MINI_SEARCH_MAX_STEPS} steps.`,
      finishReason: 'max_mini_search_steps'
    };
  } catch (error) {
    if (error?.name === 'AbortError' || /aborted|aborterror|request aborted/i.test(String(error?.message || ''))) {
      throw error;
    }
    console.warn('[MiniSearch] Mini loop failed; falling back to simple ask mode:', error);
    return runSimpleAskFallback();
  }
}

function buildSteeringPrompts(mode) {
  const prompts = [
    {
      role: 'system',
      content: 'You are a helpful AI assistant.'
    },
    {
      role: 'developer',
      content: 'Give clear, direct answers and ask brief follow-up questions only when necessary.'
    }
  ];

  if (mode !== 'agent') {
    return prompts;
  }

  const instructions = `You are a tool-using assistant. Use the available tools only when they are necessary to complete the user's request.

RULES:
- Do not mention tools that are unavailable.
- Prefer a direct answer when tools are not needed.
- If you use a tool, base your answer on the result and keep the final response concise.
- When a result has web addresses, cite them.`;

  prompts.push({
    role: 'developer',
    content: instructions
  });

  return prompts;
}

// Everything but the oldest turns that do not fit the model's context window.
async function trimToContext(systemMessages, built, model, handlers, toolSchemas) {
  const current = built[built.length - 1];
  const history = built.slice(0, -1);
  const limit = await resolveContextLimit(getProviderSettings(), model, {
    override: handlers?.generation?.contextTokens,
    modelContext: handlers?.modelContext
  });
  const reserve = replyReserve(limit, {
    maxTokens: handlers?.generation?.maxTokens,
    thinking: handlers?.thinkingSupported === true && handlers?.thinkingEnabled === true
  });
  // The search and tool notes added later need room too.
  const extra = 300 + estimateTokens(JSON.stringify(toolSchemas || []));
  const fixedTokens = [...systemMessages, current].reduce((sum, message) => sum + messageTokens(message), extra);
  let fitted = fitHistory(history, { limit, reserve, fixedTokens });
  let notes = [];
  let summarized = 0;
  // Only when something would be left out does the saved summary take its place.
  const summary = fitted.dropped ? validSummary(handlers?.summary, history) : null;
  if (summary) {
    const note = summaryMessage(summary.text);
    fitted = fitHistory(history, { limit, reserve, fixedTokens: fixedTokens + messageTokens(note) });
    notes = [note];
    summarized = Math.min(summary.count, fitted.dropped);
  }
  const systemTokens = systemMessages.reduce((sum, message) => sum + messageTokens(message), extra);
  const toolTokens = toolSchemas?.length ? estimateTokens(JSON.stringify(toolSchemas)) : 0;
  // Tool definitions travel with every request; say so when they cannot fit.
  const toolsOverflow = toolTokens > 0 && fixedTokens + reserve > limit;
  handlers?.onContext?.({ limit, reserve, systemTokens, dropped: fitted.dropped - summarized, summarized, kept: fitted.messages.length, toolTokens, toolsOverflow });
  // Ids are for our bookkeeping; providers do not accept unknown fields.
  return [...notes, ...fitted.messages.map(({ id, ...message }) => message), current];
}

// One request for a background summary: no tools, no thinking, easy to cancel.
export async function completeQuietly(model, messages, { maxTokens, signal, thinkingSupported }) {
  const response = await requestProviderCompletion(getProviderSettings(), {
    model,
    messages,
    toolSchemas: [],
    allowTools: false,
    stream: false,
    temperature: 0.2,
    maxTokens,
    signal,
    thinkingSupported,
    thinkingEnabled: false
  }, {});
  const message = getAssistantMessageFromResponse(response);
  return stripToolTags(getMessageContentText(message?.content || response?.text || ''));
}

async function buildMessages(conversationHistory, userMessage, uploadedFile = null) {
  const messages = conversationHistory.map(msg => ({ ...msg }));

  let userContent = userMessage;
  const imageFiles = Array.isArray(uploadedFile)
    ? uploadedFile.filter(file => file && file.type.startsWith('image/'))
    : (uploadedFile && uploadedFile.type.startsWith('image/') ? [uploadedFile] : []);
  if (imageFiles.length > 0) {
    userContent = [{ type: 'text', text: userMessage }];
    for (const file of imageFiles) {
      const base64 = await fileToBase64(file);
      userContent.push({
        type: 'image_url',
        image_url: {
          url: `data:${file.type};base64,${base64}`
        }
      });
    }
  }

  messages.push({
    role: 'user',
    content: userContent
  });

  return messages;
}

async function callLLM(messages, toolSchemas, model, allowTools = false, options = {}) {
  const timerMgr = getTimerManager('askAgent');
  const normalizedTools = toolSchemas.map(normalizeToolSchema).filter(Boolean);

  for (let attempt = 0; attempt <= LLM_MAX_RETRIES; attempt++) {
    try {
      const response = await requestProviderCompletion(getProviderSettings(), {
        model,
        messages,
        toolSchemas: allowTools ? normalizedTools : [],
        allowTools,
        stream: !!options.stream,
        temperature: options.handlers?.generation?.temperature,
        maxTokens: options.handlers?.generation?.maxTokens,
        signal: options.abortSignal || null,
        thinkingEnabled: options.thinkingEnabled === true,
        thinkingSupported: options.thinkingSupported === true
      }, options.handlers);

      if (response && typeof response.text === 'string') {
        response.text = stripToolTags(response.text);
      }

      return response;
    } catch (error) {
      const isAbort = error?.name === 'AbortError' || /aborted|aborterror/i.test(String(error?.message || ''));
      if (isAbort) {
        throw new Error('Request aborted');
      }
      const isLastAttempt = attempt === LLM_MAX_RETRIES;
      const retryable = /network|fetch|timeout|503|502|gateway|temporar/i.test(String(error?.message || ''));
      if (isLastAttempt || !retryable) {
        if (typeof options?.handlers?.onEvent === 'function') {
          options.handlers.onEvent({
            type: 'error',
            error: String(error?.message || error)
          });
        }
        throw error;
      }

      const backoffMs = 400 * Math.pow(2, attempt);
      await new Promise(resolve => timerMgr.schedule(resolve, backoffMs));
    }
  }

  throw new Error('LLM call failed after all retries');
}

function extractFinalContent(response) {
  const message = getAssistantMessageFromResponse(response);
  const content = stripToolTags(getMessageContentText(message?.content || response?.text || ''));
  if (content) return content;

  // Say what happened: usually thinking filled the model's context window.
  // A notice, not something the model said: keep it out of later turns.
  if (response) response.failed = true;
  const cutOff = [response?.finishReason, response?.incompleteReason].some(reason => /length|max/i.test(String(reason || '')));
  return cutOff
    ? 'The model ran out of room before it could answer. Turn Thinking off, start a new chat, or pick a model with a larger context.'
    : 'The model returned an empty answer. Try again.';
}

function stripToolTags(text) {
  if (!text) return text;
  return text
    .replace(/<function=[^>]*>[\s\S]*?(?=<function=|$)/g, '')
    .replace(/<\/?tool_call>/g, '')
    .replace(/<parameter=[^>]*>/g, '')
    .trim();
}

function getAssistantMessageFromResponse(response) {
  if (response?.message && typeof response.message === 'object') {
    return {
      ...response.message,
      content: response.text ?? response.message.content ?? ''
    };
  }

  const fromChoices = response?.choices?.[0]?.message;
  if (fromChoices && typeof fromChoices === 'object') {
    return fromChoices;
  }

  if (Array.isArray(response?.output)) {
    const fnCalls = response.output.filter(item => item?.type === 'function_call');
    const contentBlocks = response.output
      .filter(item => item?.type === 'message' && Array.isArray(item.content))
      .flatMap(item => item.content || []);

    const messageContent = contentBlocks
      .map(part => (part?.type === 'output_text' ? part?.text || '' : ''))
      .join('')
      .trim();

    return {
      content: messageContent || response.output_text || '',
      tool_calls: fnCalls.map((item, idx) => ({
        id: item.call_id || item.id || `out_${idx}`,
        function: {
          name: item.name,
          arguments: item.arguments
        }
      }))
    };
  }

  return {
    content: response?.text || response?.output_text || '',
    tool_calls: response?.toolCalls || []
  };
}

function getMessageContentText(content) {
  if (typeof content === 'string') {
    return content;
  }

  if (Array.isArray(content)) {
    return content
      .map(part => {
        if (typeof part === 'string') return part;
        if (part?.type === 'text') return part?.text || '';
        if (part?.type === 'output_text') return part?.text || '';
        if (typeof part?.text === 'string') return part.text;
        return '';
      })
      .join('')
      .trim();
  }

  if (content == null) {
    return '';
  }

  try {
    return JSON.stringify(content);
  } catch {
    return String(content);
  }
}

function buildExecutionPlan(toolCalls) {
  const base = (Array.isArray(toolCalls) ? toolCalls : []).map((toolCall, index) => ({
    id: toolCall?.id || `tool_${index}`,
    name: toolCall?.name,
    args: isPlainObject(toolCall?.args) ? toolCall.args : {},
    invalid: toolCall?.invalid === true
  }));

  const hasBrowserToolCall = base.some(tc => typeof tc?.name === 'string' && tc.name.startsWith('browser_'));
  const plan = [];

  if (hasBrowserToolCall) {
    const hasNavigate = base.some(tc => tc.name === 'browser_navigate');
    const hasSnapshot = base.some(tc => tc.name === 'browser_snapshot');
    if (!hasNavigate && !hasSnapshot) {
      plan.push({ id: `prefetch_${Date.now()}`, name: 'browser_snapshot', args: {} });
    }
  }

  for (const tc of base) {
    plan.push(tc);
    if (tc.name === 'browser_navigate') {
      plan.push({ id: `${tc.id}_snap`, name: 'browser_snapshot', args: {} });
    }
  }

  return plan;
}

function normalizeToolSchema(tool) {
  if (!tool || typeof tool !== 'object') {
    return null;
  }

  const rawName = tool.name || tool.function?.name;
  const name = typeof rawName === 'string' ? rawName.trim() : '';
  if (!name) {
    return null;
  }

  const rawSchema =
    tool.parameters ||
    tool.inputSchema ||
    tool.input_schema ||
    tool.function?.parameters ||
    tool.function?.input_schema ||
    {};

  const parameters = isPlainObject(rawSchema)
    ? { ...rawSchema }
    : { type: 'object', properties: {}, required: [] };

  if (!parameters.type && isPlainObject(parameters.properties)) {
    parameters.type = 'object';
  }

  if (parameters.type === 'object') {
    if (!isPlainObject(parameters.properties)) {
      parameters.properties = {};
    }

    if (!Array.isArray(parameters.required)) {
      parameters.required = [];
    }
  }

  return {
    name,
    description: typeof (tool.description || tool.function?.description) === 'string' && (tool.description || tool.function?.description).trim()
      ? (tool.description || tool.function?.description).trim()
      : 'No description available',
    parameters
  };
}

function isPlainObject(value) {
  return !!value && typeof value === 'object' && !Array.isArray(value);
}

function parseToolArguments(argsRaw, toolName) {
  if (isPlainObject(argsRaw)) {
    return argsRaw;
  }

  if (argsRaw == null || argsRaw === '') {
    return {};
  }

  if (typeof argsRaw !== 'string') {
    console.warn(`[Agent] Invalid arguments format for ${toolName}; not running it`);
    return null;
  }

  try {
    const parsed = JSON.parse(argsRaw);
    return isPlainObject(parsed) ? parsed : null;
  } catch (error) {
    console.warn(`[Agent] Failed to parse JSON arguments for ${toolName}:`, error);
    return null;
  }
}

function pruneArgsBySchema(args, schema) {
  if (!isPlainObject(args)) {
    return {};
  }

  const properties = isPlainObject(schema?.properties) ? schema.properties : {};
  if (Object.keys(properties).length === 0 || schema?.additionalProperties !== false) {
    return args;
  }

  const pruned = {};
  for (const key of Object.keys(args)) {
    if (Object.prototype.hasOwnProperty.call(properties, key)) {
      pruned[key] = args[key];
    }
  }
  return pruned;
}

function extractToolCalls(response, toolSchemas = []) {
  const toolCalls = [];
  const message = response?.message || response?.choices?.[0]?.message;
  const known = new Map(toolSchemas.map(normalizeToolSchema).filter(Boolean).map(tool => [tool.name, tool]));

  // Unknown names and unreadable arguments are kept: running them reports the
  // mistake to the model, which can then correct itself.
  const add = (id, rawName, rawArgs) => {
    const name = typeof rawName === 'string' ? rawName.trim() : '';
    if (!name) return;
    const parsed = parseToolArguments(rawArgs, name);
    const schema = known.get(name)?.parameters;
    toolCalls.push({ id, name, args: parsed ? (schema ? pruneArgsBySchema(parsed, schema) : parsed) : {}, invalid: !parsed });
  };

  (Array.isArray(message?.tool_calls) ? message.tool_calls : []).forEach((call, index) => {
    const payload = call?.function || call;
    add(call.id || `tool_${index}`, payload?.name, payload?.arguments);
  });
  if (!toolCalls.length && message?.function_call) add('func_0', message.function_call.name, message.function_call.arguments);
  if (!toolCalls.length && Array.isArray(response?.toolCalls)) {
    response.toolCalls.forEach((item, index) => {
      const payload = item?.function || item;
      add(item.id || `tool_${index}`, payload?.name, payload?.arguments);
    });
  }
  if (!toolCalls.length && Array.isArray(response?.output)) {
    response.output.filter(item => item?.type === 'function_call')
      .forEach((item, index) => add(item.call_id || item.id || `out_${index}`, item.name, item.arguments));
  }

  return toolCalls;
}

// MCP results are a list of content blocks; models are given text.
function mcpResultText(result) {
  const parts = (result?.content || []).map(block => {
    if (block.type === 'text') return block.text;
    if (block.type === 'resource') return block.resource?.text || `[resource ${block.resource?.uri || ''}]`;
    if (block.type === 'resource_link') return `[link: ${block.name || ''} ${block.uri}]`;
    return `[${block.type} result, ${block.mimeType || 'unknown type'}, not shown]`;
  });
  const hasText = (result?.content || []).some(block => block.type === 'text');
  if (!hasText && result?.structuredContent !== undefined) parts.push(JSON.stringify(result.structuredContent));
  return parts.join('\n');
}

async function executeTools(toolCalls, options = {}) {
  const { alreadyPlanned = false, handlers = {} } = options;
  const results = [];
  const plannedCalls = alreadyPlanned ? (Array.isArray(toolCalls) ? toolCalls : []) : buildExecutionPlan(toolCalls);

  if (window.desktop?.isElectron) {
    if (!window.desktop?.mcpCall) {
      throw new Error('MCP tools not available');
    }

    for (const toolCall of plannedCalls) {
      try {
        const result = await window.desktop.mcpCall(toolCall.name, toolCall.args);

        if (isBrowserSessionStartTool(toolCall.name)) {
          dispatchBrowserSessionEvent('agent-browser-session-started', {
            toolName: toolCall.name,
            args: toolCall.args,
            mode: 'desktop'
          });
        }

        if (isBrowserSessionStopTool(toolCall.name)) {
          dispatchBrowserSessionEvent('agent-browser-session-stopped', {
            toolName: toolCall.name,
            args: toolCall.args,
            mode: 'desktop'
          });
        }

        results.push({
          id: toolCall.id,
          name: toolCall.name,
          result,
          success: true
        });
      } catch (error) {
        results.push({
          id: toolCall.id,
          name: toolCall.name,
          error: String(error?.message || error),
          success: false
        });
      }
    }

    return results;
  }

  if (window.mcpBrowserClient) {
    for (const toolCall of plannedCalls) {
      try {
        if (toolCall.invalid) throw new Error('The arguments were not a valid JSON object. Send the call again.');

        if (handlers.toolBox?.finderName === toolCall.name) {
          results.push({ id: toolCall.id, name: toolCall.name, result: await handlers.toolBox.find(toolCall.args?.query), success: true });
          continue;
        }

        // The desktop app's own tools run on this computer, not on an MCP server.
        const local = handlers.localTools;
        if (local?.has(toolCall.name)) {
          if (handlers.abortSignal?.aborted) throw new Error('Cancelled');
          let result;
          let failed = true;
          try {
            result = await local.run(toolCall.name, toolCall.args || {});
            failed = false;
          } finally {
            handlers.onToolRun?.({ server: 'this computer', tool: toolCall.name, failed });
          }
          results.push({ id: toolCall.id, name: toolCall.name, result, success: true });
          continue;
        }

        const allTools = window.mcpBrowserClient.getAllTools();
        const toolInfo = allTools.find(t => t.modelName === toolCall.name && t.enabled !== false);
        // The browser's own lookups: read-only, so no question is asked first.
        if (!toolInfo && isWebTool(toolCall.name)) {
          let failed = true;
          try {
            if (handlers.abortSignal?.aborted) throw new Error('Cancelled');
            const result = await executeMiniSearchCommand({ name: toolCall.name, args: toolCall.args }, handlers.typedQuestion || '');
            failed = false;
            results.push({ id: toolCall.id, name: toolCall.name, result, success: true });
          } finally {
            handlers.onToolRun?.({ server: 'web', tool: toolCall.name, failed });
          }
          continue;
        }
        if (!toolInfo) {
          throw new Error(`There is no tool called '${toolCall.name}'.`);
        }

        // A person decides before anything runs. Server hints are not trusted.
        const allowed = await handlers.confirmTool?.({
          server: toolInfo.serverName,
          tool: toolInfo.name,
          title: toolInfo.title,
          args: toolCall.args || {}
        });
        if (!allowed) throw new Error('The user did not allow this tool call.');

        const response = await window.mcpBrowserClient.callTool(
          toolInfo.serverName,
          toolInfo.name,
          toolCall.args,
          { signal: handlers.abortSignal }
        );
        handlers.onToolRun?.({ server: toolInfo.serverName, tool: toolInfo.name, failed: response.isError === true });
        const result = mcpResultText(response);
        // The tool ran but reports a failure: let the model see why.
        if (response.isError) throw new Error(result || 'The tool reported an error.');

        if (isBrowserSessionStartTool(toolCall.name)) {
          dispatchBrowserSessionEvent('agent-browser-session-started', {
            toolName: toolCall.name,
            args: toolCall.args,
            serverName: toolInfo.serverName,
            mode: 'web'
          });
        }

        if (isBrowserSessionStopTool(toolCall.name)) {
          dispatchBrowserSessionEvent('agent-browser-session-stopped', {
            toolName: toolCall.name,
            args: toolCall.args,
            serverName: toolInfo.serverName,
            mode: 'web'
          });
        }

        results.push({
          id: toolCall.id,
          name: toolCall.name,
          result,
          success: true
        });
      } catch (error) {
        results.push({
          id: toolCall.id,
          name: toolCall.name,
          error: String(error?.message || error),
          success: false
        });
      }
    }

    return results;
  }

  throw new Error('Tool execution not available - MCP not initialized');
}

function isBrowserSessionStartTool(toolName) {
  return typeof toolName === 'string' && BROWSER_SESSION_START_TOOL_PATTERNS.some((pattern) => pattern.test(toolName));
}

function isBrowserSessionStopTool(toolName) {
  return typeof toolName === 'string' && BROWSER_SESSION_STOP_TOOL_PATTERNS.some((pattern) => pattern.test(toolName));
}

function dispatchBrowserSessionEvent(eventName, detail) {
  if (typeof window === 'undefined' || typeof window.dispatchEvent !== 'function') {
    return;
  }

  window.dispatchEvent(new CustomEvent(eventName, { detail }));
}

function readServerRagSessions() {
  try {
    return JSON.parse(localStorage.getItem(SERVER_RAG_SESSIONS_KEY) || '{}') || {};
  } catch {
    return {};
  }
}

function writeServerRagSession(chatId, serverId) {
  const sessions = readServerRagSessions();
  if (serverId) sessions[chatId] = serverId;
  else delete sessions[chatId];
  try {
    localStorage.setItem(SERVER_RAG_SESSIONS_KEY, JSON.stringify(sessions));
  } catch {
    // Follow-up questions then need the file attached again.
  }
}

async function addServerDocumentContext(prompt, documents, chatId, handlers) {
  const { abortSignal: signal, retrievalQuery, citationOffset = 0, onPassages } = handlers;
  const query = retrievalQuery || prompt;
  const known = chatId ? readServerRagSessions()[chatId] : null;
  if (!documents.length && !known) return prompt;

  const serverId = known || crypto.randomUUID();
  const files = await Promise.all(documents.map(async file => ({
    fileData: await fileToBase64(file),
    fileName: file.name,
    fileType: file.type || 'application/octet-stream'
  })));
  const response = await fetch(RAG_ENDPOINT, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    signal: signal || undefined,
    body: JSON.stringify({ sessionId: serverId, query: query.slice(0, 4000), files, resume: Boolean(known) })
  }).catch(error => {
    if (error.name === 'AbortError') throw error;
    throw new Error(`Document search failed: ${error.message}. Try again.`);
  });

  const payload = await response.json().catch(() => ({}));
  if (!response.ok) {
    // Only a session the server says is gone is forgotten; other failures can be retried.
    if (response.status === 410) {
      if (chatId) writeServerRagSession(chatId, null);
      throw new Error('The server no longer has your documents. Attach them again, or send again to continue without them.');
    }
    throw new Error(`Document search failed: ${payload.error || response.status}. Try again.`);
  }

  if (chatId) writeServerRagSession(chatId, serverId);
  const warnings = (payload.errors || []).length ? `\nFiles that could not be read: ${payload.errors.join('; ')}` : '';
  const passages = (payload.chunks || []).map((text, index) => ({
    n: citationOffset + index + 1,
    source: payload.sources?.[index] || 'document',
    location: '',
    text
  }));
  if (!passages.length) return prompt;
  onPassages?.(passages);
  return passagePrompt(`${prompt}${warnings}`, passages, handlers.typedQuestion || prompt);
}

function fileToBase64(file) {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => {
      const base64String = reader.result.split(',')[1];
      resolve(base64String);
    };
    reader.onerror = reject;
    reader.readAsDataURL(file);
  });
}
