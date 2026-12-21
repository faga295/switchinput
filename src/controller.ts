import type { SwitchInputBridge } from "switchinput-native";
import type { ActionResult, AppEntry, AppSnapshot, SwitchInputController } from "./types";

const FALLBACK_SNAPSHOT: AppSnapshot = {
  revision: 0,
  enabled: true,
  current_input_id: null,
  active_app: null,
  input_sources: [],
  rows: [],
  pending_recommend_count: 0,
  can_undo: false,
  undo_label: null,
  permission: {
    platform: "unknown",
    supported: false,
    input_monitoring_granted: false,
    message: null,
  },
  listener_running: false,
  last_error: null,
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
  };
}
