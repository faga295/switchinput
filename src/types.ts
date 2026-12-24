export interface InputSource {
  id: string;
  name: string;
  short_label: string;
  is_current: boolean;
  icon_uri: string | null;
}

export interface AppEntry {
  id: string;
  name: string;
  use_count: number;
  last_used_ms: number;
  icon_uri: string | null;
  is_running: boolean;
}

export type TargetKind = "app" | "site";

export interface AppRowSnapshot {
  id: string;
  name: string;
  kind?: TargetKind;
  icon_uri: string | null;
  configured_input_id: string | null;
  recommended_input_id: string | null;
  recommended_count: number;
  use_count: number;
  total_samples: number;
  last_seen_ms: number;
  is_active: boolean;
  is_running: boolean;
  inherited_from?: string | null;
}

export interface BrowserExtensionStatus {
  connected: boolean;
  connected_browsers: string[];
  active_site_host: string | null;
  active_site_icon_uri?: string | null;
  active_browser_app_id: string | null;
  active_browser_name: string | null;
  extension_dir: string | null;
}

export interface PermissionStatus {
  platform: string;
  supported: boolean;
  input_monitoring_granted: boolean;
  accessibility_granted: boolean;
  message: string | null;
}

export interface ActionResult {
  updated: number;
  skipped_existing: number;
  message: string;
  can_undo: boolean;
}

export type SyncBackendKind = "webdav" | "s3" | "github" | "azure";

export type SyncRuntimeState = "idle" | "syncing" | "synced" | "error";

export interface WebDavConfig {
  url: string;
  username: string;
  folder: string;
}

export interface S3Config {
  endpoint: string;
  bucket: string;
  region: string;
  access_key_id: string;
  folder: string;
}

export interface GitHubConfig {
  repo: string;
  branch: string;
  folder: string;
}

export interface AzureBlobConfig {
  container_url: string;
  folder: string;
}

export interface SyncSettings {
  active_backend: SyncBackendKind | null;
  last_active_backend: SyncBackendKind | null;
  webdav: WebDavConfig;
  s3: S3Config;
  github: GitHubConfig;
  azure: AzureBlobConfig;
}

export interface SyncSecretsPresence {
  webdav: boolean;
  s3: boolean;
  github: boolean;
  azure: boolean;
}

export interface SyncStatusSnapshot {
  platform: string;
  remote_file_name: string;
  active_backend: SyncBackendKind | null;
  state: SyncRuntimeState;
  target_summary: string | null;
  last_synced_ms: number | null;
  last_error: string | null;
  settings: SyncSettings;
  secrets_present: SyncSecretsPresence;
}

export interface SaveSyncConfigRequest {
  backend: SyncBackendKind;
  webdav?: WebDavConfig;
  s3?: S3Config;
  github?: GitHubConfig;
  azure?: AzureBlobConfig;
  secret?: string | null;
}

export interface SaveSyncConfigResult {
  ok: boolean;
  error: string | null;
  snapshot: AppSnapshot;
}

export interface AppSnapshot {
  revision: number;
  enabled: boolean;
  current_input_id: string | null;
  active_app: AppEntry | null;
  active_target_id?: string | null;
  input_sources: InputSource[];
  rows: AppRowSnapshot[];
  pending_recommend_count: number;
  pending_site_recommend_count?: number;
  browser_extension?: BrowserExtensionStatus;
  can_undo: boolean;
  undo_label: string | null;
  permission: PermissionStatus;
  listener_running: boolean;
  last_error: string | null;
  sync: SyncStatusSnapshot;
}

export interface SwitchInputController {
  start(): void;
  stop(): void;
  revision(): number;
  snapshot(): AppSnapshot;
  refresh(): AppSnapshot;
  installedApps(): AppEntry[];
  setEnabled(enabled: boolean): AppSnapshot;
  setRule(appId: string, inputId: string | null): ActionResult;
  applyRecommended(): ActionResult;
  applyRecommendedSites(): ActionResult;
  batchSetRule(appIds: string[], inputId: string | null): ActionResult;
  addApp(appId: string, appName: string, inputId: string | null): ActionResult;
  undo(): ActionResult;
  requestPermission(): boolean;
  requestAccessibilityPermission(): boolean;
  refreshPermissions(): AppSnapshot;
  relaunchApp(): boolean;
  openExtensionInstallGuide(): boolean;
  saveSyncConfig(req: SaveSyncConfigRequest): SaveSyncConfigResult;
  disableSync(): AppSnapshot;
}
