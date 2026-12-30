// Types of agents_clients / agents_connect / agents_disconnect
// (crates/app/src/agents/connect.rs, docs/agents/ipc.md).

export type ClientKind = 'claudeCode' | 'openCode';

export interface ClientView {
  client: ClientKind;
  title: string;
  installed: boolean;
  path: string | null;
  version: string | null;
  connected: boolean;
  url: string | null;
  /** The configured URL is the server's URL now. */
  urlMatches: boolean;
  /** OpenCode's config file. */
  configPath: string | null;
  lastError: string | null;
}
