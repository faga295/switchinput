import { View, mount, signal } from "nsh";
import { Button } from "nsh-shadcn";
import { Window } from "nsh/desktop";
import { SwitchInputBridge } from "switchinput-native";
import { createSwitchInputController } from "./controller";
import { MACOS_POPOVER_SIZE, createSwitchInputUiState } from "./popover";
import { SwitchInputView } from "./SwitchInputView";

function TestPopoverApp() {
  const bridge = SwitchInputBridge.createDemo();
  const controller = createSwitchInputController(bridge);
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
        <View style={{ flexDirection: "row", padding: 4 }}>
          <Button
            testID="test-toggle-popover-mount"
            size="xs"
            label={mounted() ? "Simulate Close" : "Simulate Reopen"}
            onPress={() => mounted.set(!mounted())}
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
