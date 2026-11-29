/**
 * Model Context Protocol client for the browser.
 *
 * Follows the specification at https://modelcontextprotocol.io/specification:
 *   2026-07-28      Streamable HTTP, stateless: metadata travels with each request
 *   2025-03-26 …    Streamable HTTP with an initialize handshake and sessions
 *   2024-11-05      HTTP+SSE (deprecated), for servers not yet updated
 *   WebSocket       not a standard transport; the same handshake and messages
 *
 * Only tools are used. The client declares no optional capabilities, so servers
 * may not ask it for sampling, elicitation or roots.
 */

const MCP_MODERN_VERSION = '2026-07-28';
const MCP_LEGACY_VERSIONS = ['2025-11-25', '2025-06-18', '2025-03-26'];
const MCP_SSE_VERSION = '2024-11-05';
const MCP_CLIENT_INFO = { name: 'ChatUCY', version: '1.0.0' };
const MCP_MODERN_ERRORS = [-32020, -32021, -32022];
const MCP_CONNECT_TIMEOUT_MS = 15000;
const MCP_CALL_TIMEOUT_MS = 60000;
const MCP_MAX_TIMEOUT_MS = 5 * 60000; // even while progress keeps arriving
const MCP_MAX_TOOL_PAGES = 50;

class McpError extends Error {
  constructor(message, { code, data, status } = {}) {
    super(message);
    this.name = 'McpError';
    this.code = code;
    this.data = data;
    this.status = status;
  }
}

// Header values must be plain ASCII; anything else is Base64 inside a marker.
function mcpHeaderValue(value) {
  const text = String(value);
  const plain = /^[\x20-\x7e\t]*$/.test(text) && text === text.trim() && !(text.startsWith('=?base64?') && text.endsWith('?='));
  if (plain) return text;
  const bytes = new TextEncoder().encode(text);
  return `=?base64?${btoa(String.fromCharCode(...bytes))}?=`;
}

// Parameters a tool wants copied into Mcp-Param-* headers. Returns null if any
// annotation breaks the rules, in which case the tool must not be offered.
function mcpHeaderParams(schema) {
  const found = [];
  const names = new Set();
  let valid = true;

  const walk = (node, path, reachable) => {
    if (!node || typeof node !== 'object') return;
    if (Object.prototype.hasOwnProperty.call(node, 'x-mcp-header')) {
      const name = node['x-mcp-header'];
      const ok = reachable && path.length
        && typeof name === 'string' && /^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/.test(name)
        && ['string', 'integer', 'boolean'].includes(node.type)
        && !names.has(name.toLowerCase());
      if (ok) {
        names.add(name.toLowerCase());
        found.push({ name, path });
      } else {
        valid = false;
      }
    }
    for (const [key, child] of Object.entries(node)) {
      if (key === 'properties' && child && typeof child === 'object') {
        for (const [property, definition] of Object.entries(child)) walk(definition, [...path, property], reachable);
      } else if (child && typeof child === 'object') {
        walk(child, path, false); // inside items, anyOf, $defs and the like
      }
    }
  };

  walk(schema, [], true);
  return valid ? found : null;
}

// Reads a text/event-stream body, calling onEvent for each event. Stops early
// when onEvent returns true.
async function mcpReadEvents(response, onEvent) {
  const reader = response.body.pipeThrough(new TextDecoderStream()).getReader();
  let buffer = '';
  let event = { type: 'message', data: [] };
  const state = { lastEventId: '', retry: null };

  try {
    for (;;) {
      const { value, done } = await reader.read();
      if (done) return state;
      buffer += value;
      const lines = buffer.split(/\r\n|\r|\n/);
      buffer = lines.pop();

      for (const line of lines) {
        if (line === '') {
          if (event.data.length) {
            const stop = await onEvent({ type: event.type, data: event.data.join('\n') });
            if (stop) return state;
          }
          event = { type: 'message', data: [] };
          continue;
        }
        if (line.startsWith(':')) continue; // keep-alive comment
        const colon = line.indexOf(':');
        const field = colon < 0 ? line : line.slice(0, colon);
        const content = colon < 0 ? '' : line.slice(colon + 1).replace(/^ /, '');
        if (field === 'data') event.data.push(content);
        else if (field === 'event') event.type = content;
        else if (field === 'id') state.lastEventId = content;
        else if (field === 'retry' && /^\d+$/.test(content)) state.retry = Number(content);
      }
    }
  } finally {
    reader.cancel().catch(() => {});
  }
}

const mcpParse = (text) => {
  try {
    return JSON.parse(text);
  } catch {
    return null;
  }
};

class MCPBrowserClient {
  constructor() {
    this.servers = new Map();
    this.errors = new Map(); // last connection error per server name
    this.onToolsReceived = null;
    this.nextId = 1;
    if (typeof window !== 'undefined') {
      window.addEventListener('pagehide', () => this.disconnectAll());
    }
  }

  // ---------------------------------------------------------------- Connecting

  async connect(serverName, url, connectionParams = null) {
    if (this.servers.has(serverName)) return;
    const server = {
      name: serverName,
      url: String(url).trim(),
      token: connectionParams?.token || '',
      status: 'connecting',
      tools: [],
      capabilities: {},
      pending: new Map(),
      abort: new AbortController()
    };
    this.servers.set(serverName, server);
    this.errors.delete(serverName);

    try {
      if (/^wss?:/i.test(server.url)) await this._openWebSocket(server, connectionParams);
      else await this._negotiate(server);
      server.status = 'connected';
      if (server.capabilities.tools) await this.ingestTools(serverName);
      if (server.capabilities.tools?.listChanged) this._watchTools(server);
    } catch (error) {
      const reason = this._explain(error);
      this.disconnect(serverName);
      this.errors.set(serverName, reason);
      throw new Error(reason);
    }
  }

  _explain(error) {
    if (error?.status === 401 || error?.status === 403) {
      return 'The server refused access. Check the access token (OAuth sign-in is not supported).';
    }
    if (error instanceof TypeError) {
      return 'Could not reach the server. Check the address, and that it allows requests from this site (CORS).';
    }
    return error?.message || 'Connection failed';
  }

  // Newest protocol first; fall back as the specification describes.
  async _negotiate(server) {
    try {
      server.era = 'modern';
      server.version = MCP_MODERN_VERSION;
      const found = await this._request(server, 'server/discover', {}, { timeoutMs: MCP_CONNECT_TIMEOUT_MS });
      if (Array.isArray(found?.supportedVersions) && found.supportedVersions.includes(MCP_MODERN_VERSION)) {
        server.capabilities = found.capabilities || {};
        server.serverInfo = found._meta?.['io.modelcontextprotocol/serverInfo'];
        return;
      }
    } catch (error) {
      if (error.status === 401 || error.status === 403 || server.abort.signal.aborted) throw error;
      // A recognised new-style error means a new server that rejected this request,
      // unless it names an older version that we also speak.
      const olderOffered = error.code === -32022 && error.data?.supported?.some(version => MCP_LEGACY_VERSIONS.includes(version));
      if (MCP_MODERN_ERRORS.includes(error.code) && !olderOffered) throw error;
    }

    try {
      await this._initialize(server, 'legacy', MCP_LEGACY_VERSIONS[0]);
    } catch (error) {
      // Perhaps the old two-endpoint transport.
      if (!(error instanceof TypeError) && ![400, 404, 405].includes(error.status)) throw error;
      try {
        await this._openLegacySse(server);
      } catch {
        throw error;
      }
    }
  }

  async _initialize(server, era, version) {
    server.era = era;
    server.version = version;
    server.sessionId = null;
    const result = await this._request(server, 'initialize', {
      protocolVersion: version,
      capabilities: {},
      clientInfo: MCP_CLIENT_INFO
    }, { timeoutMs: MCP_CONNECT_TIMEOUT_MS, retrySession: false });

    const agreed = result?.protocolVersion;
    if (![...MCP_LEGACY_VERSIONS, MCP_SSE_VERSION].includes(agreed)) {
      throw new McpError(`The server speaks an unsupported protocol version (${agreed}).`);
    }
    server.version = agreed;
    server.capabilities = result.capabilities || {};
    server.serverInfo = result.serverInfo;
    await this._send(server, { jsonrpc: '2.0', method: 'notifications/initialized' });
  }

  // ---------------------------------------------------------------- Transports

  _headers(server, message) {
    const headers = { 'Content-Type': 'application/json', Accept: 'application/json, text/event-stream' };
    if (server.token) headers.Authorization = `Bearer ${server.token}`;
    if (server.era === 'modern') {
      headers['MCP-Protocol-Version'] = server.version;
      if (message?.method) headers['Mcp-Method'] = message.method;
      if (message?.method === 'tools/call') headers['Mcp-Name'] = mcpHeaderValue(message.params.name);
    } else if (server.era === 'legacy' && message?.method !== 'initialize') {
      headers['MCP-Protocol-Version'] = server.version;
      if (server.sessionId) headers['MCP-Session-Id'] = server.sessionId;
    }
    return headers;
  }

  // Sends a notification or a response: nothing comes back.
  async _send(server, message) {
    if (server.era === 'websocket') {
      server.socket.send(JSON.stringify(message));
      return;
    }
    const url = server.era === 'sse' ? server.postUrl : server.url;
    const response = await fetch(url, {
      method: 'POST',
      headers: this._headers(server, message),
      body: JSON.stringify(message),
      keepalive: true
    });
    if (!response.ok) throw new McpError(`Server answered ${response.status}`, { status: response.status });
  }

  async _request(server, method, params = {}, { signal, timeoutMs = MCP_CALL_TIMEOUT_MS, headers = {}, retrySession = true } = {}) {
    const id = this.nextId++;
    const meta = { progressToken: id };
    if (server.era === 'modern') {
      meta['io.modelcontextprotocol/protocolVersion'] = server.version;
      meta['io.modelcontextprotocol/clientInfo'] = MCP_CLIENT_INFO;
      meta['io.modelcontextprotocol/clientCapabilities'] = {};
    }
    const message = { jsonrpc: '2.0', id, method, params: { ...params } };
    if (method !== 'initialize') message.params._meta = meta;

    // A timeout that progress can extend, up to a fixed maximum.
    const controller = new AbortController();
    const stop = (reason) => controller.abort(new McpError(reason));
    const timedOut = () => stop(`The server did not answer in time (${method}).`);
    let timer = setTimeout(timedOut, timeoutMs);
    const limit = setTimeout(timedOut, Math.max(timeoutMs, MCP_MAX_TIMEOUT_MS));
    const onAbort = () => stop('Cancelled');
    signal?.addEventListener('abort', onAbort);
    server.abort.signal.addEventListener('abort', onAbort);
    const progressed = () => {
      clearTimeout(timer);
      timer = setTimeout(timedOut, timeoutMs);
    };

    try {
      if (signal?.aborted) onAbort();
      controller.signal.throwIfAborted();
      const response = server.era === 'websocket' || server.era === 'sse'
        ? await this._requestOverStream(server, message, controller.signal, progressed)
        : await this._requestOverHttp(server, message, controller.signal, progressed, headers);

      if (response.error) {
        throw new McpError(response.error.message || 'The server returned an error', response.error);
      }
      return response.result;
    } catch (error) {
      if (controller.signal.aborted) {
        // Closing the stream cancels on 2026-07-28; older versions expect a notice.
        if (server.era !== 'modern' && method !== 'initialize') {
          this._send(server, { jsonrpc: '2.0', method: 'notifications/cancelled', params: { requestId: id } }).catch(() => {});
        }
        throw controller.signal.reason;
      }
      // The session ended on the server: start a new one, once.
      if (error.status === 404 && server.sessionId && retrySession) {
        await this._initialize(server, 'legacy', MCP_LEGACY_VERSIONS[0]);
        return this._request(server, method, params, { signal, timeoutMs, headers, retrySession: false });
      }
      throw error;
    } finally {
      clearTimeout(timer);
      clearTimeout(limit);
      signal?.removeEventListener('abort', onAbort);
      server.abort.signal.removeEventListener('abort', onAbort);
    }
  }

  async _requestOverHttp(server, message, signal, progressed, extraHeaders) {
    let response = await fetch(server.url, {
      method: 'POST',
      headers: { ...this._headers(server, message), ...extraHeaders },
      body: JSON.stringify(message),
      signal
    });
    const type = response.headers.get('content-type') || '';

    if (!response.ok) {
      const body = mcpParse(await response.text());
      throw new McpError(body?.error?.message || `Server answered ${response.status}`, { ...body?.error, status: response.status });
    }
    if (message.method === 'initialize') {
      server.sessionId = response.headers.get('mcp-session-id');
    }
    if (!type.includes('text/event-stream')) {
      const body = mcpParse(await response.text());
      if (!body) throw new McpError('The server did not answer with an MCP message.', { status: 400 });
      return body;
    }

    for (let attempt = 0; ; attempt += 1) {
      let answer = null;
      const state = await mcpReadEvents(response, async ({ data }) => {
        const incoming = mcpParse(data);
        if (incoming?.id === message.id && !incoming.method) {
          answer = incoming;
          return true;
        }
        if (incoming) await this._handleIncoming(server, incoming, progressed);
        return false;
      });
      if (answer) return answer;

      // Before 2026-07-28 a server may drop the stream and expect it to be resumed.
      if (server.era !== 'legacy' || !state.lastEventId || attempt >= 5) {
        throw new McpError('The server closed the connection before answering.');
      }
      await new Promise(resolve => setTimeout(resolve, state.retry ?? 1000));
      response = await fetch(server.url, {
        headers: { ...this._headers(server), Accept: 'text/event-stream', 'Last-Event-ID': state.lastEventId },
        signal
      });
      if (!response.ok) throw new McpError(`Could not resume (${response.status})`, { status: response.status });
    }
  }

  // WebSocket and HTTP+SSE answer on a separate, shared stream.
  _requestOverStream(server, message, signal, progressed) {
    return new Promise((resolve, reject) => {
      const done = (settle, value) => {
        server.pending.delete(message.id);
        signal.removeEventListener('abort', onAbort);
        settle(value);
      };
      const onAbort = () => done(reject, signal.reason);
      signal.addEventListener('abort', onAbort);
      server.pending.set(message.id, { resolve: value => done(resolve, value), reject: error => done(reject, error), progressed });
      this._send(server, message).catch(error => done(reject, error));
    });
  }

  async _handleIncoming(server, incoming, progressed) {
    if (incoming.method && incoming.id !== undefined) {
      // A request from the server: only ping is supported.
      const reply = incoming.method === 'ping'
        ? { jsonrpc: '2.0', id: incoming.id, result: {} }
        : { jsonrpc: '2.0', id: incoming.id, error: { code: -32601, message: 'Method not found' } };
      await this._send(server, reply).catch(() => {});
    } else if (incoming.method === 'notifications/progress') {
      progressed?.();
      server.pending.get(incoming.params?.progressToken)?.progressed?.();
    } else if (incoming.method === 'notifications/tools/list_changed') {
      this.ingestTools(server.name).catch(error => console.warn('[MCP] Could not refresh tools:', error));
    } else if (!incoming.method) {
      server.pending.get(incoming.id)?.resolve(incoming);
    }
  }

  _failPending(server, reason) {
    for (const handler of [...server.pending.values()]) handler.reject(new McpError(reason));
  }

  // A shared stream ended on its own: forget the server.
  _dropped(server) {
    this._failPending(server, 'The server closed the connection.');
    if (this.servers.get(server.name) === server && server.status === 'connected') {
      this.servers.delete(server.name);
      server.status = 'disconnected';
      this.errors.set(server.name, 'The server closed the connection.');
      this._changed(server.name, []);
    }
  }

  async _openLegacySse(server) {
    server.era = 'sse';
    server.sessionId = null;
    const base = server.url.replace(/\/$/, '');
    let failure = null;

    for (const sseUrl of /\/sse$/.test(base) ? [base] : [base, `${base}/sse`]) {
      try {
        const response = await fetch(sseUrl, {
          headers: { Accept: 'text/event-stream', ...(server.token ? { Authorization: `Bearer ${server.token}` } : {}) },
          signal: server.abort.signal
        });
        if (!response.ok || !(response.headers.get('content-type') || '').includes('text/event-stream')) {
          throw new McpError(`No MCP endpoint found at ${server.url}`, { status: response.status });
        }
        await new Promise((resolve, reject) => {
          const timer = setTimeout(() => reject(new McpError('The server sent no endpoint.')), MCP_CONNECT_TIMEOUT_MS);
          mcpReadEvents(response, async ({ type, data }) => {
            if (type !== 'endpoint') {
              const incoming = mcpParse(data);
              if (incoming) await this._handleIncoming(server, incoming);
              return false;
            }
            // Behind a proxy prefix, a root-relative path stays under that prefix.
            const prefix = new URL(sseUrl).pathname.replace(/\/sse$/, '').replace(/\/$/, '');
            const path = data.trim();
            const endpoint = new URL(path.startsWith('/') && !path.startsWith(`${prefix}/`) ? prefix + path : path, sseUrl);
            if (endpoint.origin !== new URL(sseUrl).origin) throw new McpError('The endpoint is on another host.');
            server.postUrl = endpoint.href;
            clearTimeout(timer);
            resolve();
            return false;
          }).then(() => this._dropped(server), error => {
            reject(error);
            this._dropped(server);
          });
        });
        await this._initialize(server, 'sse', MCP_SSE_VERSION);
        return;
      } catch (error) {
        failure = error;
      }
    }
    throw failure;
  }

  async _openWebSocket(server, connectionParams) {
    const url = new URL(server.url);
    // Database settings used by custom servers. Access tokens never go in a URL.
    for (const key of ['database', 'user', 'password']) {
      if (connectionParams?.[key]) url.searchParams.set(key, connectionParams[key]);
    }
    server.era = 'websocket';
    await new Promise((resolve, reject) => {
      const socket = new WebSocket(url);
      server.socket = socket;
      const timer = setTimeout(() => reject(new McpError('Connection timed out')), MCP_CONNECT_TIMEOUT_MS);
      socket.onopen = () => { clearTimeout(timer); resolve(); };
      socket.onerror = () => { clearTimeout(timer); reject(new McpError(`Could not open ${server.url}`)); };
      socket.onmessage = ({ data }) => {
        const incoming = mcpParse(data);
        if (incoming) this._handleIncoming(server, incoming);
      };
      socket.onclose = () => this._dropped(server);
    });
    await this._initialize(server, 'websocket', MCP_LEGACY_VERSIONS[0]);
  }

  // Listen for "the tool list changed" notices.
  async _watchTools(server) {
    if (server.era === 'sse' || server.era === 'websocket') return; // already listening
    for (let attempt = 0; attempt < 3 && !server.abort.signal.aborted; attempt += 1) {
      try {
        let response;
        if (server.era === 'modern') {
          const message = {
            jsonrpc: '2.0',
            id: this.nextId++,
            method: 'subscriptions/listen',
            params: {
              _meta: {
                'io.modelcontextprotocol/protocolVersion': server.version,
                'io.modelcontextprotocol/clientInfo': MCP_CLIENT_INFO,
                'io.modelcontextprotocol/clientCapabilities': {}
              },
              notifications: { toolsListChanged: true }
            }
          };
          response = await fetch(server.url, { method: 'POST', headers: this._headers(server, message), body: JSON.stringify(message), signal: server.abort.signal });
        } else {
          response = await fetch(server.url, { headers: { ...this._headers(server), Accept: 'text/event-stream' }, signal: server.abort.signal });
        }
        if (!response.ok || !(response.headers.get('content-type') || '').includes('text/event-stream')) return;
        await mcpReadEvents(response, async ({ data }) => {
          const incoming = mcpParse(data);
          if (incoming) await this._handleIncoming(server, incoming);
          return false;
        });
      } catch {
        if (server.abort.signal.aborted) return;
      }
      await new Promise(resolve => setTimeout(resolve, 5000));
    }
  }

  // ---------------------------------------------------------------- Tools

  _requireServer(serverName) {
    const server = this.servers.get(serverName);
    if (!server || server.status !== 'connected') throw new Error(`MCP server '${serverName}' is not connected`);
    return server;
  }

  // Every page of tools/list.
  async listTools(serverName) {
    const server = this._requireServer(serverName);
    const tools = [];
    let cursor;
    for (let page = 0; page < MCP_MAX_TOOL_PAGES; page += 1) {
      const result = await this._request(server, 'tools/list', cursor ? { cursor } : {}, { timeoutMs: MCP_CONNECT_TIMEOUT_MS });
      tools.push(...(result?.tools || []));
      cursor = result?.nextCursor;
      if (cursor === undefined || cursor === null) break;
    }
    return { tools };
  }

  async ingestTools(serverName) {
    const server = this._requireServer(serverName);
    const { tools } = await this.listTools(serverName);
    const previous = new Map(server.tools.map(tool => [tool.name, tool.enabled]));

    server.tools = tools.flatMap(tool => {
      const headerParams = server.era === 'modern' ? mcpHeaderParams(tool.inputSchema) : [];
      if (!tool.name || !headerParams) {
        console.warn(`[MCP] Tool '${tool.name}' from ${serverName} has an invalid definition and is not offered.`);
        return [];
      }
      return [{
        name: tool.name,
        title: tool.title || tool.annotations?.title || tool.name,
        description: tool.description || '',
        schema: tool.inputSchema || { type: 'object' },
        headerParams,
        serverName,
        serverType: 'remote-web',
        enabled: previous.get(tool.name) ?? true
      }];
    });

    this._changed(serverName, server.tools);
    return server.tools;
  }

  _changed(serverName, tools) {
    this.onToolsReceived?.(serverName, tools);
  }

  async callTool(serverName, toolName, args, { signal } = {}) {
    const server = this._requireServer(serverName);
    const tool = server.tools.find(item => item.name === toolName);
    const headers = {};
    for (const { name, path } of tool?.headerParams || []) {
      const value = path.reduce((node, key) => node?.[key], args || {});
      if (value !== undefined && value !== null) headers[`Mcp-Param-${name}`] = mcpHeaderValue(value);
    }

    const result = await this._request(server, 'tools/call', { name: toolName, arguments: args || {} }, { signal, headers });
    const kind = result?.resultType ?? 'complete';
    if (kind === 'input_required') {
      throw new Error('The server needs more input to run this tool, which this app does not support.');
    }
    if (kind !== 'complete') throw new Error(`Unknown MCP result type: ${kind}`);
    return result;
  }

  // Model providers allow only letters, digits, _ and - in tool names, and the
  // names must differ across servers. `modelName` is what the model sees.
  getAllTools(enabledOnly = false) {
    const used = new Set();
    const all = [];
    const clean = value => String(value).replace(/[^a-zA-Z0-9_-]/g, '_');
    for (const [serverName, server] of this.servers) {
      for (const tool of server.tools) {
        let modelName = clean(tool.name).slice(0, 64);
        if (used.has(modelName)) modelName = `${clean(serverName)}_${clean(tool.name)}`.slice(0, 64);
        for (let n = 2; used.has(modelName); n += 1) modelName = `${modelName.slice(0, 61)}_${n}`;
        used.add(modelName);
        tool.modelName = modelName;
        if (!enabledOnly || tool.enabled !== false) all.push(tool);
      }
    }
    return all;
  }

  setToolsCallback(callback) {
    this.onToolsReceived = callback;
  }

  setToolEnabled(serverName, toolName, enabled) {
    const tool = this.servers.get(serverName)?.tools.find(item => item.name === toolName);
    if (!tool) return false;
    tool.enabled = !!enabled;
    return true;
  }

  setAllToolsEnabled(serverName, enabled) {
    const tools = this.servers.get(serverName)?.tools || [];
    tools.forEach(tool => { tool.enabled = !!enabled; });
    return tools.length;
  }

  applyToolStates(serverName, toolStates = {}) {
    let updated = 0;
    for (const tool of this.servers.get(serverName)?.tools || []) {
      if (typeof toolStates[tool.name] === 'boolean') {
        tool.enabled = toolStates[tool.name];
        updated += 1;
      }
    }
    return updated;
  }

  // ---------------------------------------------------------------- State

  isConnected(serverName) {
    return this.servers.get(serverName)?.status === 'connected';
  }

  // A line for the settings screen.
  describe(serverName) {
    const server = this.servers.get(serverName);
    if (server?.status === 'connected') {
      const transport = { modern: 'Streamable HTTP', legacy: 'Streamable HTTP', sse: 'HTTP+SSE (deprecated)', websocket: 'WebSocket (non-standard)' }[server.era];
      return `Connected · MCP ${server.version} · ${transport}`;
    }
    if (server?.status === 'connecting') return 'Connecting…';
    return this.errors.get(serverName) || 'Not connected';
  }

  getServerStatus() {
    return Object.fromEntries([...this.servers].map(([name, server]) => [name, {
      status: server.status,
      url: server.url,
      version: server.version,
      toolCount: server.tools.length
    }]));
  }

  disconnect(serverName) {
    const server = this.servers.get(serverName);
    if (!server) return;
    this.servers.delete(serverName);
    server.status = 'disconnected';
    // Tell a session-based server we are done with it.
    if (server.era === 'legacy' && server.sessionId) {
      fetch(server.url, { method: 'DELETE', headers: this._headers(server), keepalive: true }).catch(() => {});
    }
    this._failPending(server, 'Disconnected');
    server.abort.abort();
    server.socket?.close();
  }

  disconnectAll() {
    for (const serverName of [...this.servers.keys()]) this.disconnect(serverName);
  }
}

if (typeof module !== 'undefined' && module.exports) {
  module.exports = MCPBrowserClient;
}
if (typeof window !== 'undefined') {
  window.MCPBrowserClient = MCPBrowserClient;
}
