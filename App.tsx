import { computed, effect, mount, signal } from "nsh";
import { Application, Tray, Window, isAvailable as desktopAvailable } from "nsh/desktop";
import { SwitchInputBridge } from "switchinput-native";
import trayIcon from "./assets/tray-icon.svg";
import { needsPermissionGate } from "./src/PermissionGate";
import { createSwitchInputController } from "./src/controller";
import { SwitchInputView } from "./src/SwitchInputView";

const bridge = new SwitchInputBridge();
const controller = createSwitchInputController(bridge);
controller.start();

function App() {
  const snapshot = signal(controller.snapshot());
  const windowOpen = signal(true);
  const launchAtLogin = signal(false);
  const gateRequired = computed(() => needsPermissionGate(snapshot().permission));

  if (desktopAvailable) {
    Application.setQuitMode("explicit");
    void Application.launchAtLogin()
      .then((value) => launchAtLogin.set(value))
      .catch(() => {});
  }

  const openMainWindow = () => {
    windowOpen.set(true);
    snapshot.set(controller.refresh());
    Window.get("main")?.focus();
  };

  effect(() => {
    if (!desktopAvailable) return;
    const offReopen = Application.on("reopen", openMainWindow);
    const offQuit = Application.on("quit", () => {
      controller.stop();
    });
    return () => {
      offReopen();
      offQuit();
    };
  });

  // Lightweight revision polling for background app-switch and first-input updates
  effect(() => {
    let lastRevision = snapshot().revision;
    const timer = setInterval(() => {
      const currentRevision = controller.revision();
      if (currentRevision !== lastRevision) {
        lastRevision = currentRevision;
        snapshot.set(controller.snapshot());
      }
    }, 600);
    return () => clearInterval(timer);
  });

  effect(() => {
    if (!gateRequired()) return;
    const timer = setInterval(() => {
      const current = snapshot();
      const next = controller.refreshPermissions();
      const permissionChanged =
        next.permission.input_monitoring_granted !==
          current.permission.input_monitoring_granted ||
        next.permission.accessibility_granted !==
          current.permission.accessibility_granted ||
        next.permission.supported !== current.permission.supported;
      if (permissionChanged && !needsPermissionGate(next.permission)) {
        snapshot.set(controller.refresh());
      } else if (permissionChanged || next.revision !== current.revision) {
        snapshot.set(next);
      }
    }, 500);
    return () => clearInterval(timer);
  });

  // System tray menu synced with live SwitchInput state
  effect(() => {
    if (!desktopAvailable) return;
    const snap = snapshot();
    const visible = windowOpen();
    const autoStart = launchAtLogin();

    Tray.set({
      icon: trayIcon,
      tooltip: snap.enabled
        ? "SwitchInput · Auto-switch on"
        : "SwitchInput · Auto-switch paused",
      onClick: () => {
        if (visible) {
          Window.get("main")?.focus();
        } else {
          openMainWindow();
        }
      },
      menu: [
        {
          label: visible ? "Hide Window" : "Show Window",
          onSelect: () => {
            if (visible) {
              windowOpen.set(false);
            } else {
              openMainWindow();
            }
          },
        },
        { type: "separator" },
        {
          label: "Auto-switch Input Source",
          checked: snap.enabled,
          onSelect: () => {
            snapshot.set(controller.setEnabled(!snap.enabled));
          },
        },
        {
          label:
            snap.pending_recommend_count > 0
              ? `Apply Frequent (${snap.pending_recommend_count})`
              : "Apply Frequent",
          disabled: snap.pending_recommend_count === 0,
          onSelect: () => {
            controller.applyRecommended();
            snapshot.set(controller.snapshot());
          },
        },
        { type: "separator" },
        {
          label: "Launch at Login",
          checked: autoStart,
          onSelect: () => {
            const next = !autoStart;
            void Application.setLaunchAtLogin(next)
              .then(() => launchAtLogin.set(next))
              .catch(() => {});
          },
        },
        { type: "separator" },
        {
          label: "Quit SwitchInput",
          onSelect: () => {
            controller.stop();
            Application.quit();
          },
        },
      ],
    });
  });

  return (
    <Window
      id="main"
      title="SwitchInput"
      titleBar={{ style: "hidden", height: 48 }}
      defaultSize={{ width: 500, height: 640 }}
      minSize={{ width: 460, height: 480 }}
      restoreBounds
      open={windowOpen()}
      onOpenChange={({ open }) => windowOpen.set(open)}
      onFocusChange={({ focused }) => {
        if (focused) {
          snapshot.set(controller.refresh());
        }
      }}
    >
      <SwitchInputView
        controller={controller}
        snapshot={() => snapshot()}
        onSnapshotChange={(next) => snapshot.set(next)}
      />
    </Window>
  );
}

mount(App);
