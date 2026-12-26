import { View, mount, signal } from "nsh";
import { Window } from "nsh/desktop";
import { SwitchInputBridge } from "switchinput-native";
import { createSwitchInputController } from "./controller";
import { LiquidPopoverFrame } from "./liquidGlass";
import {
  MACOS_POPOVER_WINDOW_SIZE,
  POPOVER_SHADOW_INSET,
  createSwitchInputUiState,
} from "./popover";
import { SwitchInputView } from "./SwitchInputView";

function TestPopoverCurtainApp() {
  const bridge = SwitchInputBridge.createDemo();
  const controller = createSwitchInputController(bridge);
  const snapshot = signal(controller.snapshot());
  const uiState = createSwitchInputUiState();
  const open = signal(true);

  return (
    <Window
      id="main"
      title="SwitchInput"
      frame="none"
      transparent={true}
      shadow={false}
      defaultSize={MACOS_POPOVER_WINDOW_SIZE}
    >
      <View style={{ flex: 1 }}>
        {open() ? (
          <LiquidPopoverFrame
            inset={POPOVER_SHADOW_INSET}
            onDismiss={() => open.set(false)}
          >
            <SwitchInputView
              controller={controller}
              snapshot={() => snapshot()}
              onSnapshotChange={(next) => snapshot.set(next)}
              popoverMode={true}
              uiState={uiState}
            />
          </LiquidPopoverFrame>
        ) : (
          <View testID="popover-dismissed-state" style={{ flex: 1 }} />
        )}
      </View>
    </Window>
  );
}

mount(TestPopoverCurtainApp);
