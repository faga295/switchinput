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

export interface AppRowSnapshot {
  id: string;
  name: string;
  icon_uri: string | null;
  configured_input_id: string | null;
  recommended_input_id: string | null;
  recommended_count: number;
  use_count: number;
  total_samples: number;
  last_seen_ms: number;
  is_active: boolean;
  is_running: boolean;
}

export interface PermissionStatus {
  platform: string;
  supported: boolean;
  input_monitoring_granted: boolean;
  message: string | null;
}

export interface ActionResult {
  updated: number;
  skipped_existing: number;
  message: string;
  can_undo: boolean;
}

export interface AppSnapshot {
  revision: number;
  enabled: boolean;
  current_input_id: string | null;
  active_app: AppEntry | null;
  input_sources: InputSource[];
  rows: AppRowSnapshot[];
  pending_recommend_count: number;
  can_undo: boolean;
  undo_label: string | null;
  permission: PermissionStatus;
  listener_running: boolean;
  last_error: string | null;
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
  batchSetRule(appIds: string[], inputId: string | null): ActionResult;
  addApp(appId: string, appName: string, inputId: string | null): ActionResult;
  undo(): ActionResult;
  requestPermission(): boolean;
}
