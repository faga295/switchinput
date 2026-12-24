import { View, mount, signal } from "nsh";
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

  const patchSyncState = (next: AppSnapshot): AppSnapshot => {
    if (!holdSyncing() || !next.sync.active_backend) {
      return next;
    }
    return {
      ...next,
      sync: {
        ...next.sync,
        state: "syncing",
      },
    };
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
        <View style={{ flexDirection: "row", gap: 4, padding: 4 }}>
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
