// The agent of the desktop app: file and command tools on the user's computer.
// Merged into the chatApp() component, so `this` is the component. On the
// website there is no Tauri and none of this is shown or used.

const invoke = window.__TAURI__?.core?.invoke;

export function chatDesktop() {
    return {
        isDesktopApp: Boolean(invoke),
        agentInfo: null, // { folder, system, tools }
        agentError: '',

        async initDesktopAgent() {
            if (invoke) this.agentInfo = await invoke('agent_info');
        },

        agentFolderName() {
            return this.agentInfo?.folder?.split(/[\\/]/).filter(Boolean).pop() || '';
        },

        // The folder picker is native; the page never chooses a path itself.
        async toggleAgentFolder() {
            this.agentError = '';
            try {
                if (this.agentInfo?.folder) await invoke('agent_close_folder');
                else await invoke('agent_open_folder');
                this.agentInfo = await invoke('agent_info');
            } catch (error) {
                this.agentError = String(error);
            }
        },

        // What one request may do on this computer, or null without a folder.
        desktopTools() {
            if (!this.agentInfo?.folder) return null;
            const { folder, system, tools } = this.agentInfo;
            const names = new Set(tools.map(tool => tool.name));
            return {
                schemas: tools,
                has: name => names.has(name),
                // Changes and commands are approved in a native window.
                run: (name, args) => invoke('agent_run', { name, args }),
                context: `The user's project folder ${folder} is open on their ${system} computer. `
                    + 'Use the file and command tools to work in it; paths are relative to that folder. '
                    + 'Look at files before changing them, and say what you changed.'
            };
        }
    };
}
