// Editing, forking, reply settings, saved prompts and voice for the chat page.
// These are merged into the chatApp() component, so `this` is the component.
import { messagePlainText } from '../message-tools.js';

const SAVED_PROMPTS_KEY = 'chatucy_saved_prompts';
const VOICE_CONSENT_KEY = 'chatucy_voice_consent';
const GENERATION_SETTINGS_KEY = 'chatucy_generation_settings';

function readSavedPrompts() {
    try {
        const prompts = JSON.parse(localStorage.getItem(SAVED_PROMPTS_KEY) || '[]');
        return Array.isArray(prompts) ? prompts : [];
    } catch {
        return [];
    }
}

function readGenerationSettings() {
    try {
        return JSON.parse(localStorage.getItem(GENERATION_SETTINGS_KEY) || '{}') || {};
    } catch {
        return {};
    }
}

// An empty field means "use the provider's default", so it is not stored.
function toOptionalNumber(value, min, max) {
    if (value === '' || value === null || value === undefined) return undefined;
    const number = Number(value);
    return Number.isFinite(number) ? Math.min(max, Math.max(min, number)) : undefined;
}

export function chatExtras(makeId) {
    return {
        // ---- Edit and fork ----
        editingMessageId: null,
        editingText: '',

        canEdit(message) {
            return message.role === 'user' && !message.hasImage && !this.preparingSend
                && !this.hasActiveResponse() && this.uploadedFiles.length === 0;
        },

        startEdit(message) {
            this.editingMessageId = message.id;
            this.editingText = message.content;
        },

        cancelEdit() {
            this.editingMessageId = null;
            this.editingText = '';
        },

        async submitEdit(message) {
            const text = this.editingText.trim();
            const index = this.messages.findIndex(m => m.id === message.id);
            if (!text || index < 0 || !this.canEdit(message)) return;
            this.cancelEdit();
            await this.resendFrom(index, text);
        },

        // Copy the chat up to this message into a new chat.
        forkChat(message) {
            const source = this.getCurrentSessionRecord();
            const index = this.messages.findIndex(m => m.id === message.id);
            if (!source || index < 0) return;
            const copy = JSON.parse(JSON.stringify({ ...source, messages: this.messages.slice(0, index + 1) }));
            const now = new Date().toISOString();
            // Documents are stored per chat. Sharing the links would let deleting the
            // fork erase the original's files, so a fork starts without them.
            const fork = { ...copy, id: makeId('chat'), name: `Fork: ${source.name}`, localDocumentRefs: [], createdAt: now, updatedAt: now };
            this.sessions.unshift(fork);
            this.selectSession(fork.id);
            this.saveSessions();
            // The copy looks like the original, so say that it is a new chat.
            this.branched = true;
            setTimeout(() => { this.branched = false; }, 500);
            this.showNotice(`Branched from “${source.name}”`);
        },

        // ---- Short notices that go away ----
        notice: '',
        noticeTimer: null,
        branched: false,

        showNotice(text) {
            this.notice = text;
            clearTimeout(this.noticeTimer);
            this.noticeTimer = setTimeout(() => { this.notice = ''; }, 3000);
        },

        // ---- Share: a link that asks the same question ----
        async shareMessage(message) {
            const index = this.messages.findIndex(m => m.id === message.id);
            const prompt = this.messages.slice(0, index).reverse().find(m => m.role === 'user')?.content;
            if (!prompt) return;
            const url = `${location.origin}${location.pathname}?query=${encodeURIComponent(prompt)}`;
            if (url.length > 8000) {
                this.showNotice('This question is too long to share as a link.');
                return;
            }
            try {
                await navigator.clipboard.writeText(url);
                this.showNotice('Link copied');
            } catch {
                window.prompt('Copy this link:', url);
            }
        },

        // ---- Search in chats and workspaces ----
        findText: '',

        openSearch() {
            this.findText = '';
            this.$refs.searchDialog.showModal();
        },

        searchResults() {
            const query = this.findText.trim().toLowerCase();
            if (!query) return [];
            const around = text => {
                const at = text.toLowerCase().indexOf(query);
                return at < 0 ? '' : `${at > 30 ? '…' : ''}${text.slice(Math.max(0, at - 30), at + 90)}`;
            };
            const found = [];
            for (const workspace of this.workspaces) {
                if (`${workspace.name} ${workspace.description || ''}`.toLowerCase().includes(query)) {
                    found.push({ key: workspace.id, workspace: workspace.id, icon: 'fa-folder', title: workspace.name, text: workspace.description || 'Workspace' });
                }
            }
            for (const session of this.sessions) {
                const title = session.name || 'Chat';
                if (title.toLowerCase().includes(query)) {
                    found.push({ key: session.id, session: session.id, icon: 'fa-message', title, text: 'Chat' });
                }
                for (const message of session.messages || []) {
                    if (message.role !== 'user' && message.role !== 'assistant') continue;
                    const text = around(messagePlainText(message));
                    if (text) found.push({ key: message.id, session: session.id, message: message.id, icon: 'fa-quote-left', title, text });
                }
                if (found.length >= 50) break;
            }
            return found.slice(0, 50);
        },

        openResult(result) {
            this.$refs.searchDialog.close();
            this.sidebarOpen = false;
            if (result.workspace) {
                this.selectWorkspace(result.workspace);
                return;
            }
            this.selectSession(result.session);
            if (result.message) {
                setTimeout(() => document.querySelector(`[data-message="${result.message}"]`)?.scrollIntoView({ block: 'center' }), 150);
            }
        },

        // ---- How Peer2Peer found and answered a reply ----
        p2pShown: null,

        openP2p(message) {
            this.p2pShown = message;
            this.$refs.p2pDialog.showModal();
            // The picture of the network, drawn again each time so it appears step by step: the
            // demo's search, or the peers a node says ran the answer.
            this.$nextTick(() => {
                const { lookup, route } = message.p2p;
                const graph = lookup?.discover ? window.lookupGraph(lookup, { me: lookup.asked, root: '/llmms/' })
                    : route ? window.routeGraph(route) : null;
                this.$refs.p2pGraph.replaceChildren(...graph ? [graph] : []);
            });
        },

        // ---- Reply settings, shared by all chats ----
        generation: readGenerationSettings(),
        generationDraft: { systemPrompt: '', temperature: '', maxTokens: '', contextTokens: '' },
        generationSaved: false,

        loadGenerationDraft() {
            this.generationDraft = {
                systemPrompt: this.generation.systemPrompt || '',
                temperature: this.generation.temperature ?? '',
                maxTokens: this.generation.maxTokens ?? '',
                contextTokens: this.generation.contextTokens ?? ''
            };
            this.generationSaved = false;
        },

        saveGenerationSettings() {
            const draft = this.generationDraft;
            this.generation = {
                systemPrompt: draft.systemPrompt.trim(),
                temperature: toOptionalNumber(draft.temperature, 0, 2),
                maxTokens: toOptionalNumber(Math.round(draft.maxTokens) || '', 1, 200000),
                contextTokens: toOptionalNumber(Math.round(draft.contextTokens) || '', 1024, 2000000)
            };
            localStorage.setItem(GENERATION_SETTINGS_KEY, JSON.stringify(this.generation));
            this.loadGenerationDraft();
            this.generationSaved = true;
        },

        // ---- Saved prompts, inserted by typing "/" ----
        savedPrompts: readSavedPrompts(),
        newPrompt: { name: '', text: '' },
        promptMenuIndex: 0,
        promptMenuDismissed: false,

        matchingPrompts() {
            const input = this.userInput;
            if (this.promptMenuDismissed || !input.startsWith('/') || input.includes('\n')) return [];
            const query = input.slice(1).toLowerCase();
            return this.savedPrompts.filter(prompt => prompt.name.toLowerCase().includes(query));
        },

        usePrompt(prompt) {
            if (!prompt) return;
            this.userInput = prompt.text;
            this.promptMenuIndex = 0;
            this.sendMessage();
        },

        handlePromptKeys(event) {
            const matches = this.matchingPrompts();
            if (!matches.length) return;
            if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
                event.preventDefault();
                const step = event.key === 'ArrowDown' ? 1 : -1;
                this.promptMenuIndex = (this.promptMenuIndex + step + matches.length) % matches.length;
            } else if (event.key === 'Escape') {
                event.preventDefault();
                event.stopPropagation();
                this.promptMenuDismissed = true;
            }
        },

        persistSavedPrompts() {
            localStorage.setItem(SAVED_PROMPTS_KEY, JSON.stringify(this.savedPrompts));
        },

        addSavedPrompt() {
            const name = this.newPrompt.name.trim();
            const text = this.newPrompt.text.trim();
            if (!name || !text) return;
            this.savedPrompts.push({ id: makeId('prompt'), name, text });
            this.newPrompt = { name: '', text: '' };
            this.persistSavedPrompts();
        },

        deleteSavedPrompt(id) {
            this.savedPrompts = this.savedPrompts.filter(prompt => prompt.id !== id);
            this.persistSavedPrompts();
        },

        // ---- Voice ----
        speakingMessageId: null,
        listening: false,
        voiceActive: false,
        recognition: null,
        canSpeak: 'speechSynthesis' in window,
        canListen: ('SpeechRecognition' in window || 'webkitSpeechRecognition' in window),
        voiceError: '',

        stopReadAloud() {
            if (this.canSpeak) window.speechSynthesis.cancel();
            this.speakingMessageId = null;
        },

        // Detach the handlers first, so late results cannot refill the message box.
        stopVoiceInput() {
            clearTimeout(this.silenceTimer);
            if (this.recognition) {
                this.recognition.onresult = null;
                this.recognition.onerror = null;
                this.recognition.onend = null;
                // stop(), not abort(): iPhone Safari may leave the microphone unusable after abort().
                this.recognition.stop();
                this.recognition = null;
            }
            this.listening = false;
            this.voiceActive = false;
        },

        toggleReadAloud(message) {
            const synth = window.speechSynthesis;
            const stopping = this.speakingMessageId === message.id;
            // iPhone Safari stays silent when speak() comes right after cancel(), so cancel only what is playing.
            if (synth.speaking || synth.pending) synth.cancel();
            this.speakingMessageId = null;
            if (stopping) return;
            // Code is not worth hearing; drop fenced blocks and markdown marks.
            const text = messagePlainText(message).replace(/```[\s\S]*?```/g, ' ').replace(/[*_#`>|]/g, '');
            // Short pieces: iPhone and Chrome stop long utterances part way.
            const pieces = text.match(/[^.!?\n]+[.!?]*\s*/g)?.map(piece => piece.trim()).filter(Boolean) || [];
            if (!pieces.length) return;
            const lang = document.documentElement.lang || navigator.language || 'en-US';
            const voice = synth.getVoices().find(v => v.lang.replace('_', '-').toLowerCase().startsWith(lang.slice(0, 2).toLowerCase()));
            const id = message.id;
            this.speakingMessageId = id;
            pieces.forEach((piece, index) => {
                const utterance = new SpeechSynthesisUtterance(piece);
                utterance.lang = voice?.lang || lang;
                if (voice) utterance.voice = voice;
                const done = () => {
                    if (this.speakingMessageId === id && (index === pieces.length - 1 || utterance.failed)) this.speakingMessageId = null;
                };
                utterance.onend = done;
                utterance.onerror = () => { utterance.failed = true; done(); };
                synth.speak(utterance);
            });
            if (synth.paused) synth.resume();
        },

        toggleVoiceInput() {
            this.voiceError = '';
            // Stopping sends what was said: see onend below.
            if (this.listening) {
                this.recognition?.stop();
                return;
            }
            // Some browsers send the audio to their vendor, so ask once.
            if (!localStorage.getItem(VOICE_CONSENT_KEY)) {
                const accepted = window.confirm('Voice typing uses your browser\'s speech service. Some browsers send the audio to their maker (for example Google) to turn it into text. Continue?');
                if (!accepted) return;
                localStorage.setItem(VOICE_CONSENT_KEY, '1');
            }
            const Recognition = window.SpeechRecognition || window.webkitSpeechRecognition;
            const recognition = new Recognition();
            const before = this.userInput ? `${this.userInput.trimEnd()} ` : '';
            recognition.interimResults = true;
            recognition.continuous = true;
            let heard = false;
            recognition.onresult = event => {
                this.userInput = before + Array.from(event.results, result => result[0].transcript).join('');
                heard = true;
                // Two seconds of silence ends it.
                clearTimeout(this.silenceTimer);
                this.silenceTimer = setTimeout(() => recognition.stop(), 2000);
            };
            recognition.onerror = event => {
                heard = false;
                this.voiceError = `Voice typing stopped: ${event.error}`;
            };
            recognition.onspeechstart = () => { this.voiceActive = true; };
            recognition.onspeechend = () => { this.voiceActive = false; };
            recognition.onend = () => {
                clearTimeout(this.silenceTimer);
                this.listening = false;
                this.voiceActive = false;
                if (heard) this.sendMessage();
            };
            this.recognition = recognition;
            this.listening = true;
            recognition.start();
        }
    };
}
