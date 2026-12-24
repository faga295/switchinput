import { Text, View, mount, signal } from "nsh";
import { Button } from "nsh-shadcn";
import { Window } from "nsh/desktop";
import { SwitchInputBridge } from "switchinput-native";
import { createSwitchInputController } from "./controller";
import { MACOS_POPOVER_SIZE, createSwitchInputUiState } from "./popover";
import { SwitchInputView } from "./SwitchInputView";
import type { AppSnapshot, SwitchInputController } from "./types";

function TestPopoverApp() {
  const bridge = SwitchInputBridge.createDemo();
  const baseController = createSwitchInputController(bridge);
  const holdSyncing = signal(false);
  const seedLongSite = signal(false);
  const seedDisconnectedSite = signal(false);
  const installOpenCount = signal(0);

  const patchSyncState = (next: AppSnapshot): AppSnapshot => {
    let patched = next;
    if (holdSyncing() && patched.sync.active_backend) {
      patched = {
        ...patched,
        sync: {
          ...patched.sync,
          state: "syncing",
        },
      };
    }
    if (seedLongSite()) {
      const longHost = "budapest-publish.frontend-cloud.corp.example.com";
      patched = {
        ...patched,
        browser_extension: {
          connected: true,
          active_site_host: longHost,
          active_browser_name: "ego lite",
          active_browser_id: "com.citrolabs.ego.lite",
        },
        rows: [
          {
            id: `site:${longHost}`,
            name: longHost,
            kind: "site",
            icon_uri: null,
            configured_input_id: "com.apple.keylayout.ABC",
            recommended_input_id: null,
            is_active: true,
            is_running: false,
            inherited_from: null,
          },
          ...patched.rows,
        ],
      };
    }
    if (seedDisconnectedSite()) {
      patched = {
        ...patched,
        browser_extension: {
          connected: false,
          connected_browsers: [],
          active_site_host: null,
          active_browser_app_id: null,
          active_browser_name: null,
          extension_dir: null,
        },
        rows: [
          {
            id: "site:notion.so",
            name: "notion.so",
            kind: "site",
            icon_uri: null,
            configured_input_id: "com.apple.keylayout.ABC",
            recommended_input_id: null,
            recommended_count: 0,
            use_count: 0,
            total_samples: 0,
            last_seen_ms: 0,
            is_active: false,
            is_running: false,
            inherited_from: null,
          },
          ...patched.rows,
        ],
      };
    }
    return patched;
  };

  const controller: SwitchInputController = {
    ...baseController,
    snapshot() {
      return patchSyncState(baseController.snapshot());
    },
    refresh() {
      return patchSyncState(baseController.refresh());
    },
    saveSyncConfig(req) {
      const result = baseController.saveSyncConfig(req);
      return {
        ...result,
        snapshot: patchSyncState(result.snapshot),
      };
    },
    openExtensionInstallGuide() {
      installOpenCount.set(installOpenCount() + 1);
      return true;
    },
  };

  const snapshot = signal(controller.snapshot());
  const uiState = createSwitchInputUiState();
  const mounted = signal(true);

  return (
    <Window
      id="main"
      title="SwitchInput"
      frame="none"
      defaultSize={MACOS_POPOVER_SIZE}
    >
      <View style={{ flex: 1 }}>
        <View style={{ flexDirection: "row", flexWrap: "wrap", gap: 4, padding: 4 }}>
          <Button
            testID="test-toggle-popover-mount"
            size="xs"
            label={mounted() ? "Simulate Close" : "Simulate Reopen"}
            onPress={() => mounted.set(!mounted())}
          />
          <Button
            testID="test-toggle-syncing"
            size="xs"
            label={holdSyncing() ? "Finish Syncing" : "Hold Syncing"}
            onPress={() => {
              holdSyncing.set(!holdSyncing());
              snapshot.set(controller.snapshot());
            }}
          />
          <Button
            testID="test-seed-long-site"
            size="xs"
            label="Seed Long Site"
            onPress={() => {
              seedLongSite.set(true);
              snapshot.set(controller.snapshot());
            }}
          />
          <Button
            testID="test-seed-disconnected-site"
            size="xs"
            label="Saved Site"
            onPress={() => {
              seedDisconnectedSite.set(true);
              snapshot.set(controller.snapshot());
            }}
          />
          <Text testID="test-install-open-count">{`install-opens:${installOpenCount()}`}</Text>
        </View>
        {mounted() ? (
          <SwitchInputView
            controller={controller}
            snapshot={() => snapshot()}
            onSnapshotChange={(next) => snapshot.set(next)}
            popoverMode={true}
            uiState={uiState}
          />
        ) : (
          <View testID="popover-closed-placeholder" style={{ flex: 1 }} />
        )}
      </View>
    </Window>
  );
}

mount(TestPopoverApp);
