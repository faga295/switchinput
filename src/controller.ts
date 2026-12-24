import type { SwitchInputBridge } from "switchinput-native";
import type {
  ActionResult,
  AppEntry,
  AppSnapshot,
  PermissionStatus,
  SaveSyncConfigRequest,
  SaveSyncConfigResult,
  SwitchInputController,
} from "./types";

export const PERMISSION_POLL_GATED_MS = 500;
export const PERMISSION_POLL_BACKGROUND_MS = 2000;

export function getPermissionPollIntervalMs(
  isMacPopover: boolean,
  gateRequired: boolean,
): number | null {
  if (gateRequired) {
    return PERMISSION_POLL_GATED_MS;
  }
  if (isMacPopover) {
    return PERMISSION_POLL_BACKGROUND_MS;
  }
  return null;
}

export function hasPermissionChanged(
  current: PermissionStatus,
  next: PermissionStatus,
): boolean {
  return (
    next.input_monitoring_granted !== current.input_monitoring_granted ||
    next.accessibility_granted !== current.accessibility_granted ||
    next.supported !== current.supported
  );
}

export function pollPermissionSnapshot(
  controller: Pick<SwitchInputController, "refreshPermissions">,
  currentSnapshot: () => AppSnapshot,
  applySnapshot: (next: AppSnapshot) => void,
): boolean {
  const current = currentSnapshot();
  const next = controller.refreshPermissions();
  if (
    hasPermissionChanged(current.permission, next.permission) ||
    next.revision !== current.revision
  ) {
    applySnapshot(next);
    return true;
  }
  return false;
}

export function needsPermissionGate(permission: PermissionStatus): boolean {
  return (
    permission.supported &&
    (!permission.input_monitoring_granted || !permission.accessibility_granted)
  );
}

export function createGateAwareSnapshotSetter(
  controller: Pick<SwitchInputController, "refresh">,
  snapshot: { set: (next: AppSnapshot) => void },
  gateRequired: () => boolean,
): (next: AppSnapshot) => void {
  return (next: AppSnapshot) => {
    if (gateRequired() && !needsPermissionGate(next.permission)) {
      snapshot.set(controller.refresh());
      return;
    }
    snapshot.set(next);
  };
}

const FALLBACK_SNAPSHOT: AppSnapshot = {
  revision: 0,
  enabled: true,
  current_input_id: null,
  active_app: null,
  input_sources: [],
  rows: [],
  pending_recommend_count: 0,
  pending_site_recommend_count: 0,
  browser_extension: {
    connected: false,
    connected_browsers: [],
    active_site_host: null,
    active_browser_app_id: null,
    active_browser_name: null,
    extension_dir: null,
  },
  can_undo: false,
  undo_label: null,
  permission: {
    platform: "unknown",
    supported: false,
    input_monitoring_granted: false,
    accessibility_granted: false,
    message: null,
  },
  listener_running: false,
  last_error: null,
  sync: {
    platform: "unknown",
    remote_file_name: "unknown.json",
    active_backend: null,
    state: "idle",
    target_summary: null,
    last_synced_ms: null,
    last_error: null,
    settings: {
      active_backend: null,
      last_active_backend: null,
      webdav: { url: "", username: "", folder: "" },
      s3: {
        endpoint: "",
        bucket: "",
        region: "",
        access_key_id: "",
        folder: "",
      },
      github: { repo: "", branch: "", folder: "" },
      azure: { container_url: "", folder: "" },
    },
    secrets_present: {
      webdav: false,
      s3: false,
      github: false,
      azure: false,
    },
  },
};

function parseJson<T>(raw: string, fallback: T): T {
  try {
    const parsed = JSON.parse(raw) as T | null;
    return parsed ?? fallback;
  } catch {
    return fallback;
  }
}

export function createSwitchInputController(bridge: SwitchInputBridge): SwitchInputController {
  return {
    start() {
      bridge.start();
    },
    stop() {
      bridge.stop();
    },
    revision() {
      return bridge.revision;
    },
    snapshot() {
      return parseJson<AppSnapshot>(bridge.snapshotJson(), FALLBACK_SNAPSHOT);
    },
    refresh() {
      return parseJson<AppSnapshot>(bridge.refresh(), FALLBACK_SNAPSHOT);
    },
    installedApps() {
      return parseJson<AppEntry[]>(bridge.installedAppsJson(), []);
    },
    setEnabled(enabled: boolean) {
      return parseJson<AppSnapshot>(bridge.setEnabled(enabled), FALLBACK_SNAPSHOT);
    },
    setRule(appId: string, inputId: string | null) {
      return parseJson<ActionResult>(bridge.setRuleJson(appId, inputId), {
        updated: 0,
        skipped_existing: 0,
        message: "",
        can_undo: false,
      });
    },
    applyRecommended() {
      return parseJson<ActionResult>(bridge.applyRecommendedJson(), {
        updated: 0,
        skipped_existing: 0,
        message: "",
        can_undo: false,
      });
    },
    applyRecommendedSites() {
      return parseJson<ActionResult>(bridge.applyRecommendedSitesJson(), {
        updated: 0,
        skipped_existing: 0,
        message: "",
        can_undo: false,
      });
    },
    batchSetRule(appIds: string[], inputId: string | null) {
      return parseJson<ActionResult>(
        bridge.batchSetRuleJson(JSON.stringify(appIds), inputId),
        {
          updated: 0,
          skipped_existing: 0,
          message: "",
          can_undo: false,
        },
      );
    },
    addApp(appId: string, appName: string, inputId: string | null) {
      return parseJson<ActionResult>(bridge.addAppJson(appId, appName, inputId), {
        updated: 0,
        skipped_existing: 0,
        message: "",
        can_undo: false,
      });
    },
    undo() {
      return parseJson<ActionResult>(bridge.undoJson(), {
        updated: 0,
        skipped_existing: 0,
        message: "",
        can_undo: false,
      });
    },
    requestPermission() {
      return bridge.requestPermission();
    },
    requestAccessibilityPermission() {
      return bridge.requestAccessibilityPermission();
    },
    refreshPermissions() {
      return parseJson<AppSnapshot>(bridge.refreshPermissions(), FALLBACK_SNAPSHOT);
    },
    relaunchApp() {
      return bridge.relaunchApp();
    },
    openExtensionInstallGuide() {
      return bridge.openExtensionInstallGuide();
    },
    saveSyncConfig(req: SaveSyncConfigRequest) {
      return parseJson<SaveSyncConfigResult>(
        bridge.saveSyncConfigJson(JSON.stringify(req)),
        {
          ok: false,
          error: "Invalid sync save response",
          snapshot: FALLBACK_SNAPSHOT,
        },
      );
    },
    disableSync() {
      return parseJson<AppSnapshot>(bridge.disableSyncJson(), FALLBACK_SNAPSHOT);
    },
  };
}
