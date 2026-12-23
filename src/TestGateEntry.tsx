import { mount, signal } from "nsh";
import { Window } from "nsh/desktop";
import { SwitchInputBridge } from "switchinput-native";
import { createSwitchInputController } from "./controller";
import { SwitchInputView } from "./SwitchInputView";

function TestGateApp() {
  const bridge = SwitchInputBridge.createDemoWithPermissions(false, false);
  const controller = createSwitchInputController(bridge);
  const snapshot = signal(controller.snapshot());

  return (
    <Window
      id="main"
      title="SwitchInput"
      titleBar={{ style: "hidden", height: 48 }}
      defaultSize={{ width: 460, height: 640 }}
    >
      <SwitchInputView
        controller={controller}
        snapshot={() => snapshot()}
        onSnapshotChange={(next) => snapshot.set(next)}
      />
    </Window>
  );
}

mount(TestGateApp);
