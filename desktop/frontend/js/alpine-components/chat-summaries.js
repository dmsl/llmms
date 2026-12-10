// Writes summaries of long chats while the user is not waiting for anything.
// Merged into the chatApp() component, so `this` is the component.

import { completeQuietly } from '../agent-integration.js';
import { historyFor } from '../chat/context.js';
import { summaryWork, updateSummary } from '../chat/summary.js';
import { getSummary, putSummary } from '../chat/state-store.js';

const SETTINGS_KEY = 'chatucy_summary_settings';
const IDLE_DELAY_MS = 2000;
const QUESTION_ROOM_TOKENS = 400;

function readSettings() {
    try {
        return { enabled: true, model: '', ...JSON.parse(localStorage.getItem(SETTINGS_KEY) || '{}') };
    } catch {
        return { enabled: true, model: '' };
    }
}

export function chatSummaries() {
    return {
        summarySettings: readSettings(),
        contextBudgets: {}, // per chat: what the last request had room for
        summaryTimer: null,
        summaryAbort: null,

        saveSummarySettings() {
            localStorage.setItem(SETTINGS_KEY, JSON.stringify(this.summarySettings));
            if (!this.summarySettings.enabled) this.stopSummarizing();
        },

        stopSummarizing() {
            clearTimeout(this.summaryTimer);
            this.summaryAbort?.abort();
            this.summaryAbort = null;
        },

        scheduleSummary(sessionId, chatModel) {
            this.stopSummarizing();
            if (!this.summarySettings.enabled) return;
            this.summaryTimer = setTimeout(() => this.summarize(sessionId, chatModel), IDLE_DELAY_MS);
        },

        async summarize(sessionId, chatModel) {
            const info = this.contextBudgets[sessionId];
            const session = this.getSessionById(sessionId);
            // Wait for every reply in this tab to finish first.
            if (!info || !session || [...this.sessions].some(s => this.getInFlightRequestCount(s.id) > 0)) return;

            const controller = new AbortController();
            this.summaryAbort = controller;
            try {
                // Read only: the chat's messages are never changed here.
                const history = await historyFor(session.messages);
                const budget = info.limit - info.reserve - info.systemTokens - QUESTION_ROOM_TOKENS;
                const work = summaryWork(history, await getSummary(sessionId), budget);
                if (!work) return;

                // Peer2Peer's Auto: the model that answered last, so Select is not asked about a summary.
                const answered = this.peer2peerDemo && chatModel === 'auto'
                    && session.messages.findLast(m => m.role === 'assistant' && m.peer)?.model;
                const chosen = this.availableModels.find(m => m.id === this.summarySettings.model)?.id || answered || chatModel;
                await updateSummary({
                    history,
                    work,
                    contextLimit: info.limit,
                    complete: (messages, maxTokens) => completeQuietly(chosen, messages, {
                        maxTokens,
                        signal: controller.signal,
                        thinkingSupported: this.selectedModelSupportsThinking(chosen)
                    }),
                    save: summary => (controller.signal.aborted || !this.getSessionById(sessionId)
                        ? null
                        : putSummary(sessionId, { ...summary, model: chosen }))
                });
            } catch (error) {
                if (error?.name !== 'AbortError') console.warn('[summary] Could not summarize:', error);
            } finally {
                if (this.summaryAbort === controller) this.summaryAbort = null;
            }
        }
    };
}
