import { View, computed, effect, mount, signal } from "nsh";
import { Button } from "nsh-shadcn";
import { Window } from "nsh/desktop";
import { SwitchInputBridge } from "switchinput-native";
import {
  createGateAwareSnapshotSetter,
  createSwitchInputController,
  needsPermissionGate,
  pollPermissionSnapshot,
} from "./controller";
import { MACOS_POPOVER_SIZE, createSwitchInputUiState } from "./popover";
import { SwitchInputView } from "./SwitchInputView";
import type { AppSnapshot, SwitchInputController } from "./types";

function TestPopoverGateApp() {
  const bridge = SwitchInputBridge.createDemoWithPermissions(false, false);
  const baseController = createSwitchInputController(bridge);
  let inputMonitoringGranted = false;
  let accessibilityGranted = false;

  const patchPermission = (next: AppSnapshot): AppSnapshot => ({
    ...next,
    permission: {
      ...next.permission,
      input_monitoring_granted: inputMonitoringGranted,
      accessibility_granted: accessibilityGranted,
    },
  });

  const controller: SwitchInputController = {
    ...baseController,
    snapshot() {
      return patchPermission(baseController.snapshot());
    },
    refresh() {
      return patchPermission(baseController.refresh());
    },
    refreshPermissions() {
      return patchPermission(baseController.refreshPermissions());
    },
    requestAccessibilityPermission() {
      const granted = baseController.requestAccessibilityPermission();
      accessibilityGranted = true;
      return granted;
    },
    requestPermission() {
      return true;
    },
  };

  const snapshot = signal(controller.snapshot());
  const uiState = createSwitchInputUiState();
  const mounted = signal(true);
  const statelessMode = signal(false);
  const gateRequired = computed(() => needsPermissionGate(snapshot().permission));
  const applySnapshot = createGateAwareSnapshotSetter(controller, snapshot, gateRequired);

  effect(() => {
    if (!gateRequired()) {
      uiState.inputMonitoringRequested.set(false);
    }
  });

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
            label={mounted() ? "Close" : "Reopen"}
            onPress={() => mounted.set(!mounted())}
          />
          <Button
            testID="test-grant-input-monitoring"
            size="xs"
            label="Grant IM"
            onPress={() => {
              baseController.requestPermission();
              inputMonitoringGranted = true;
              pollPermissionSnapshot(controller, () => snapshot(), applySnapshot);
            }}
          />
          <Button
            testID="test-revoke-input-monitoring"
            size="xs"
            label="Revoke IM"
            onPress={() => {
              inputMonitoringGranted = false;
              pollPermissionSnapshot(controller, () => snapshot(), applySnapshot);
            }}
          />
          <Button
            testID="test-toggle-stateless-mode"
            size="xs"
            label={statelessMode() ? "Popover" : "Stateless"}
            onPress={() => statelessMode.set(!statelessMode())}
          />
        </View>
        {mounted() ? (
          statelessMode() ? (
            <SwitchInputView
              controller={controller}
              snapshot={() => snapshot()}
              onSnapshotChange={applySnapshot}
            />
          ) : (
            <SwitchInputView
              controller={controller}
              snapshot={() => snapshot()}
              onSnapshotChange={applySnapshot}
              popoverMode={true}
              uiState={uiState}
            />
          )
        ) : (
          <View testID="popover-closed-placeholder" style={{ flex: 1 }} />
        )}
      </View>
    </Window>
  );
}

mount(TestPopoverGateApp);
