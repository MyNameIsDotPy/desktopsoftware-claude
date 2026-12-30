export type ThemeName = 'midnight' | 'blue' | 'violet' | 'cyan' | 'ember' | 'lime' | 'amber';
export type ColorMode = 'light' | 'dark' | 'system';
export type GlassIntensity = 'off' | 'subtle' | 'normal' | 'vivid';
export type MotionLevel = 'full' | 'reduced' | 'off';
export type BackdropKind = 'mica' | 'acrylic' | 'glass' | 'none';

export interface AppSettings {
  theme: ThemeName;
  mode: ColorMode;
  glassIntensity: GlassIntensity;
  motionLevel: MotionLevel;
  backdrop: BackdropKind;
  desktopNotifications: boolean;
  closeToTray: boolean;
  updateChannel: 'stable' | 'beta' | 'off';
  autoCheckUpdates: boolean;
  skippedVersion: string;
  autoHideSidebar: boolean;
  sidebarCollapsed: boolean;
  metricsIntervalMs: 1000 | 2000 | 5000;
  networkUnit: 'bits' | 'bytes';
  startMinimized: boolean;
  startWithWindows: boolean;
  alwaysStartAsAdmin: boolean;
  logLevel: 'error' | 'warn' | 'info' | 'debug';
  /** AI agents: allowed folders and the MCP server (docs/agents/ipc.md). */
  agents: AgentSettings;
}

/** What agents may do inside a folder. */
export type AgentRootAccess = 'read' | 'readWrite';

/** One folder agents may use. */
export interface AgentRoot {
  path: string;
  access: AgentRootAccess;
}

/** The `agents` object of the settings. */
export interface AgentSettings {
  /** `null` until the first start stores the defaults; changed only with `agents_roots_set`. */
  roots: AgentRoot[] | null;
  /** 1024-65535, default 47615. */
  mcpPort: number;
  /** 1-60, default 10. */
  approvalWaitMinutes: number;
  enabled: boolean;
}

export interface ReadyInfo {
  version: string;
  platform: string;
}

export type ViewId =
  | 'dashboard'
  | 'performance'
  | 'overlay'
  | 'keyboard'
  | 'processes'
  | 'services'
  | 'disks'
  | 'analyzer'
  | 'largefiles'
  | 'cleaner'
  | 'quarantine'
  | 'debloat'
  | 'startup'
  | 'power'
  | 'effects'
  | 'displayColor'
  | 'notifications'
  | 'audit'
  | 'updater'
  | 'changelog'
  | 'driverScan'
  | 'programs'
  | 'driverComponents'
  | 'driverBackup'
  | 'driverTools'
  | 'driverHistory'
  | 'widgets'
  | 'widgetLook'
  | 'widgetBar'
  | 'widgetPanels'
  | 'widgetKeys'
  | 'widgetWindows'
  | 'widgetAlerts'
  | 'widgetAccounts'
  | 'widgetDesktop'
  | 'widgetNotch'
  | 'widgetInside'
  | 'agentsPending'
  | 'agentsChat'
  | 'agentsHistory'
  | 'agentsTasks'
  | 'agentsSettings'
  | 'settings';
