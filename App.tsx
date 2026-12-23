import { computed, effect, mount, platform, signal, type Bounds, type Point } from "nsh";
import {
  Application,
  Tray,
  Window,
  displays,
  isAvailable as desktopAvailable,
  type WindowRef,
} from "nsh/desktop";
import { SwitchInputBridge } from "switchinput-native";
import trayIcon from "./assets/tray-icon.svg";
import {
  createGateAwareSnapshotSetter,
  createSwitchInputController,
  needsPermissionGate,
} from "./src/controller";
import {
  MACOS_POPOVER_SIZE,
  createSwitchInputUiState,
  resolvePopoverOrigin,
  shouldIgnoreTrayClickAfterBlur,
} from "./src/popover";
import { SwitchInputView } from "./src/SwitchInputView";

const bridge = new SwitchInputBridge();
const controller = createSwitchInputController(bridge);
controller.start();

function App() {
  const isMacPopover = desktopAvailable && platform.os === "macos";
  const snapshot = signal(controller.snapshot());
  const uiState = createSwitchInputUiState();
  const initialGateRequired = needsPermissionGate(snapshot().permission);
  const windowOpen = signal(isMacPopover ? initialGateRequired : true);
  const launchAtLogin = signal(false);
  const gateRequired = computed(() => needsPermissionGate(snapshot().permission));
  const applySnapshot = createGateAwareSnapshotSetter(controller, snapshot, gateRequired);
  const lastTrayBounds = signal<Bounds | null>(null);
  const initialPopoverOrigin = isMacPopover
    ? resolvePopoverOrigin({
        anchorBounds: null,
        displays: displays(),
        size: MACOS_POPOVER_SIZE,
      })
    : null;
  const popoverOrigin = signal<Point | null>(initialPopoverOrigin);
  let lastBlurClosedAt: number | null = null;
  let wasGateRequired = initialGateRequired;

  if (desktopAvailable) {
    Application.setQuitMode("explicit");
    void Application.launchAtLogin()
      .then((value) => launchAtLogin.set(value))
      .catch(() => {});
  }

  const resolveCurrentPopoverOrigin = (anchorBounds?: Bounds | null): Point | null => {
    if (anchorBounds) {
      lastTrayBounds.set(anchorBounds);
    }
    const origin = resolvePopoverOrigin({
      anchorBounds: anchorBounds ?? lastTrayBounds(),
      displays: displays(),
      size: MACOS_POPOVER_SIZE,
    });
    popoverOrigin.set(origin);
    return origin;
  };

  const applyPopoverPlacement = (win: WindowRef) => {
    const origin = popoverOrigin() ?? resolveCurrentPopoverOrigin();
    if (origin) {
      win.setBounds({ origin });
    }
    win.focus();
  };

  const openMainWindow = (anchorBounds?: Bounds | null) => {
    if (isMacPopover) {
      const origin = resolveCurrentPopoverOrigin(anchorBounds);
      const existing = Window.get("main");
      if (existing && origin) {
        existing.setBounds({ origin });
      }
    }
    windowOpen.set(true);
    snapshot.set(controller.refresh());
    Window.get("main")?.focus();
  };

  effect(() => {
    const required = gateRequired();
    if (isMacPopover && required && !wasGateRequired && !windowOpen()) {
      openMainWindow();
    }
    wasGateRequired = required;
  });

  effect(() => {
    if (!desktopAvailable) return;
    const offReopen = Application.on("reopen", () => {
      openMainWindow();
    });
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
    if (gateRequired()) return;
    let lastRevision = snapshot().revision;
    const timer = setInterval(() => {
      const currentRevision = controller.revision();
      if (currentRevision !== lastRevision) {
        lastRevision = currentRevision;
        applySnapshot(controller.snapshot());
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
      if (permissionChanged || next.revision !== current.revision) {
        applySnapshot(next);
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
      onClick: (event) => {
        if (isMacPopover) {
          if (event.bounds) {
            lastTrayBounds.set(event.bounds);
          }
          if (windowOpen()) {
            windowOpen.set(false);
            return;
          }
          if (shouldIgnoreTrayClickAfterBlur(lastBlurClosedAt, Date.now())) {
            lastBlurClosedAt = null;
            return;
          }
          openMainWindow(event.bounds);
          return;
        }
        if (visible) {
          Window.get("main")?.focus();
        } else {
          openMainWindow();
        }
      },
      menu: [
        {
          label: isMacPopover
            ? visible
              ? "Hide SwitchInput"
              : "Show SwitchInput"
            : visible
              ? "Hide Window"
              : "Show Window",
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
            applySnapshot(controller.setEnabled(!snap.enabled));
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
            applySnapshot(controller.snapshot());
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

  if (isMacPopover) {
    return (
      <Window
        id="main"
        kind="popup"
        title="SwitchInput"
        frame="none"
        defaultSize={MACOS_POPOVER_SIZE}
        defaultPosition={initialPopoverOrigin ?? "center"}
        movable={false}
        resizable={false}
        minimizable={false}
        maximizable={false}
        closeOnBlur={true}
        closeOnEscape={true}
        level="floating"
        taskbar={false}
        workspaces="all"
        transparent={true}
        shadow={true}
        open={windowOpen()}
        ref={applyPopoverPlacement}
        onOpenChange={({ open, reason }) => {
          if (!open && reason === "blur") {
            lastBlurClosedAt = Date.now();
          }
          windowOpen.set(open);
        }}
        onFocusChange={({ focused }) => {
          if (focused) {
            snapshot.set(controller.refresh());
          }
        }}
      >
        <SwitchInputView
          controller={controller}
          snapshot={() => snapshot()}
          onSnapshotChange={applySnapshot}
          popoverMode={true}
          uiState={uiState}
        />
      </Window>
    );
  }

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
        onSnapshotChange={applySnapshot}
        uiState={uiState}
      />
    </Window>
  );
}

mount(App);
