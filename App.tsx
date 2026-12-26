import { View, computed, effect, mount, platform, signal, type Bounds, type Point } from "nsh";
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
  getPermissionPollIntervalMs,
  needsPermissionGate,
  pollPermissionSnapshot,
} from "./src/controller";
import { LiquidPopoverCurtain } from "./src/liquidGlass";
import {
  MACOS_POPOVER_SIZE,
  MACOS_POPOVER_WINDOW_SIZE,
  POPOVER_SHADOW_INSET,
  createSwitchInputUiState,
  resolvePopoverOrigin,
  resolvePopoverWindowOrigin,
  shouldIgnoreTrayClickAfterBlur,
} from "./src/popover";
import { SwitchInputView } from "./src/SwitchInputView";

const bridge = new SwitchInputBridge();
const controller = createSwitchInputController(bridge);
controller.start();

function App() {
  const isMacPopover = desktopAvailable && platform.os === "macos";
  const snapshot = signal(controller.snapshot());
  const uiState = isMacPopover ? createSwitchInputUiState() : undefined;
  const windowOpen = signal(!isMacPopover);
  const launchAtLogin = signal(false);
  const gateRequired = computed(() => needsPermissionGate(snapshot().permission));
  const applySnapshot = createGateAwareSnapshotSetter(controller, snapshot, gateRequired);
  const lastTrayBounds = signal<Bounds | null>(null);
  const popoverOrigin = signal<Point | null>(null);
  let lastBlurClosedAt: number | null = null;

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
    const cardOrigin = resolvePopoverOrigin({
      anchorBounds: anchorBounds ?? lastTrayBounds(),
      displays: displays(),
      size: MACOS_POPOVER_SIZE,
    });
    const origin = resolvePopoverWindowOrigin(cardOrigin);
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
    if (!gateRequired() && uiState) {
      uiState.inputMonitoringRequested.set(false);
    }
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
    const intervalMs = getPermissionPollIntervalMs(isMacPopover, gateRequired());
    if (intervalMs === null) return;
    const timer = setInterval(() => {
      pollPermissionSnapshot(controller, () => snapshot(), applySnapshot);
    }, intervalMs);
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
        defaultSize={MACOS_POPOVER_WINDOW_SIZE}
        defaultPosition={popoverOrigin() ?? "center"}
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
        shadow={false}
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
        <View
          style={{
            flex: 1,
            position: "relative",
            paddingTop: POPOVER_SHADOW_INSET.top,
            paddingRight: POPOVER_SHADOW_INSET.right,
            paddingBottom: POPOVER_SHADOW_INSET.bottom,
            paddingLeft: POPOVER_SHADOW_INSET.left,
          }}
        >
          <View
            style={{
              position: "absolute",
              top: 0,
              right: 0,
              bottom: 0,
              left: 0,
            }}
            onPress={() => windowOpen.set(false)}
          />
          <LiquidPopoverCurtain>
            <SwitchInputView
              controller={controller}
              snapshot={() => snapshot()}
              onSnapshotChange={applySnapshot}
              popoverMode={true}
              uiState={uiState}
            />
          </LiquidPopoverCurtain>
        </View>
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
      />
    </Window>
  );
}

mount(App);
