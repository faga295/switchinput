import { Image, Text, View, computed, signal, type Signal } from "nsh";
import { Badge, Card, Separator } from "nsh-shadcn";
import { Application, isAvailable as desktopAvailable } from "nsh/desktop";
import accessibilityIcon from "../assets/permission-accessibility.svg";
import inputMonitoringIcon from "../assets/permission-input-monitoring.svg";
import { needsPermissionGate } from "./controller";
import { LiquidButton, LiquidPopIn } from "./liquidGlass";
import type { AppSnapshot, SwitchInputController } from "./types";

export { needsPermissionGate };

export interface PermissionGateProps {
  controller: SwitchInputController;
  snapshot: () => AppSnapshot;
  onSnapshotChange: (next: AppSnapshot) => void;
  inputMonitoringRequested?: Signal<boolean>;
}

export function PermissionGate(props: PermissionGateProps) {
  const inputMonitoringRequested = props.inputMonitoringRequested ?? signal(false);
  const inputMonitoringGranted = computed(
    () => props.snapshot().permission.input_monitoring_granted,
  );
  const accessibilityGranted = computed(
    () => props.snapshot().permission.accessibility_granted,
  );
  const inputMonitoringLocked = computed(
    () => !accessibilityGranted() && !inputMonitoringGranted(),
  );

  const allowInputMonitoring = () => {
    if (inputMonitoringLocked()) return;
    props.controller.requestPermission();
    inputMonitoringRequested.set(true);
    props.onSnapshotChange(props.controller.refreshPermissions());
  };

  const allowAccessibility = () => {
    props.controller.requestAccessibilityPermission();
    props.onSnapshotChange(props.controller.refreshPermissions());
  };

  return (
    <View
      testID="permission-gate"
      style={{
        flex: 1,
        justifyContent: "center",
        paddingHorizontal: 20,
        paddingBottom: 20,
      }}
    >
      <View style={{ gap: 6, marginBottom: 16 }}>
        <Text
          class="text-foreground"
          style={{ fontSize: 20, fontWeight: "600" }}
        >
          Permissions Required
        </Text>
        <Text class="text-muted-foreground" style={{ fontSize: 13 }}>
          Grant both macOS permissions to start using SwitchInput.
        </Text>
      </View>

      <Card class="py-0 gap-0 overflow-hidden" style={{ borderCurve: "continuous" }}>
        <View
          testID="permission-row-accessibility"
          style={{
            flexDirection: "row",
            alignItems: "center",
            justifyContent: "space-between",
            gap: 12,
            padding: 14,
          }}
        >
          <View
            style={{
              flex: 1,
              flexDirection: "row",
              alignItems: "center",
              gap: 12,
            }}
          >
            <Image
              testID="permission-icon-accessibility"
              src={accessibilityIcon}
              style={{ width: 34, height: 34, borderRadius: 8 }}
            />
            <View style={{ flex: 1, gap: 4 }}>
              <Text class="text-foreground" style={{ fontSize: 14, fontWeight: "500" }}>
                Accessibility
              </Text>
              <Text class="text-muted-foreground" style={{ fontSize: 12 }}>
                Detect floating launchers and panels like Tinycast, Spotlight, and Raycast.
              </Text>
            </View>
          </View>
          {accessibilityGranted() ? (
            <LiquidPopIn fromScale={0.82}>
              <Badge
                testID="permission-granted-accessibility"
                variant="outline"
                icon="check"
                label="Allowed"
                class="h-6 px-2.5 rounded-md bg-emerald-50 border-emerald-200 text-emerald-700 font-medium"
                style={{ cursor: "default" }}
              />
            </LiquidPopIn>
          ) : (
            <LiquidButton
              testID="allow-accessibility-btn"
              size="xs"
              variant="default"
              class="cursor-default"
              style={{ cursor: "default" }}
              label="Allow"
              onPress={allowAccessibility}
            />
          )}
        </View>

        <Separator />

        <View
          testID="permission-row-input-monitoring"
          style={{
            flexDirection: "row",
            alignItems: "center",
            justifyContent: "space-between",
            gap: 12,
            padding: 14,
          }}
        >
          <View
            style={{
              flex: 1,
              flexDirection: "row",
              alignItems: "center",
              gap: 12,
              opacity: inputMonitoringLocked() ? 0.6 : 1,
            }}
          >
            <Image
              testID="permission-icon-input-monitoring"
              src={inputMonitoringIcon}
              style={{ width: 34, height: 34, borderRadius: 8 }}
            />
            <View style={{ flex: 1, gap: 4 }}>
              <Text class="text-foreground" style={{ fontSize: 14, fontWeight: "500" }}>
                Input Monitoring
              </Text>
              <Text class="text-muted-foreground" style={{ fontSize: 12 }}>
                {inputMonitoringLocked()
                  ? "Allow Accessibility first so you only restart once."
                  : "Learn typing habits and remember your preferred input source."}
              </Text>
            </View>
          </View>
          {inputMonitoringGranted() ? (
            <LiquidPopIn fromScale={0.82}>
              <Badge
                testID="permission-granted-input-monitoring"
                variant="outline"
                icon="check"
                label="Allowed"
                class="h-6 px-2.5 rounded-md bg-emerald-50 border-emerald-200 text-emerald-700 font-medium"
                style={{ cursor: "default" }}
              />
            </LiquidPopIn>
          ) : (
            <LiquidButton
              testID="allow-input-monitoring-btn"
              size="xs"
              variant="default"
              disabled={inputMonitoringLocked()}
              class="cursor-default"
              style={{ cursor: "default" }}
              label="Allow"
              onPress={allowInputMonitoring}
            />
          )}
        </View>
      </Card>

      <Text class="text-muted-foreground" style={{ fontSize: 12, marginTop: 12 }}>
        Allow Accessibility first, then Input Monitoring so macOS only asks to Quit &amp; Reopen once.
      </Text>
      {inputMonitoringRequested() && !inputMonitoringGranted() ? (
        <View style={{ marginTop: 10, alignItems: "flex-start" }}>
          <LiquidButton
            testID="relaunch-app-btn"
            size="xs"
            variant="outline"
            class="cursor-default"
            style={{ cursor: "default" }}
            label="Already enabled? Relaunch"
            onPress={() => {
              if (props.controller.relaunchApp() && desktopAvailable) {
                Application.quit();
              }
            }}
          />
        </View>
      ) : null}
    </View>
  );
}
