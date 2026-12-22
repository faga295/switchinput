import { Image, Text, View, computed, platform, signal } from "nsh";
import type { ViewStyle } from "nsh";
import {
  Alert,
  AlertDescription,
  Button,
  Card,
  Empty,
  EmptyDescription,
  EmptyHeader,
  EmptyMedia,
  EmptyTitle,
  InputGroup,
  InputGroupAddon,
  InputGroupButton,
  InputGroupInput,
  ScrollArea,
  Separator,
} from "nsh-shadcn";
import { currentWindow, isAvailable as desktopAvailable } from "nsh/desktop";
import { SyncPage } from "./SyncPage";
import type {
  AppRowSnapshot,
  AppSnapshot,
  InputSource,
  SwitchInputController,
} from "./types";

export interface SwitchInputViewProps {
  controller: SwitchInputController;
  snapshot: () => AppSnapshot;
  onSnapshotChange: (next: AppSnapshot) => void;
}

type InputTileState = "selected" | "recommended" | "idle";

function inputTileState(row: AppRowSnapshot, source: InputSource): InputTileState {
  if (row.configured_input_id === source.id) return "selected";
  if (row.recommended_input_id === source.id) return "recommended";
  return "idle";
}

function fallbackShortLabel(id: string): string {
  const tail = id.split(".").pop() || id;
  return tail.slice(0, 6);
}

function badgeGlyph(sourceId: string | null, shortLabel: string | null): string {
  const label = (shortLabel ?? "").trim();
  const normalizedId = (sourceId ?? "").toLowerCase();
  if (label.toUpperCase() === "ABC" || normalizedId === "com.apple.keylayout.abc") {
    return "A";
  }
  if (
    label.toUpperCase() === "US" ||
    label.toUpperCase() === "U.S." ||
    normalizedId === "com.apple.keylayout.us"
  ) {
    return "U.S.";
  }
  if (label === "中文" || label === "汉语") {
    return "中";
  }
  if (label) return label;
  return sourceId ? fallbackShortLabel(sourceId) : "IME";
}

export function SwitchInputView(props: SwitchInputViewProps) {
  const win = desktopAvailable ? currentWindow() : null;
  const titleBar = computed(() => {
    const area = win ? win.titleBar() : { height: 0, left: 0, right: 0 };
    return {
      height: Math.max(48, area.height),
      left: area.left > 0 ? area.left + 8 : platform.os === "macos" ? 78 : 14,
      right: area.right > 0 ? area.right + 8 : platform.os === "windows" ? 138 : 14,
    };
  });
  const query = signal("");
  const searchFocused = signal(false);
  const syncPageOpen = signal(false);

  const syncSnapshot = () => {
    props.onSnapshotChange(props.controller.snapshot());
  };

  const toggleSyncPage = () => {
    syncPageOpen.set(!syncPageOpen());
    syncSnapshot();
  };

  const closeSyncPage = () => {
    syncPageOpen.set(false);
    searchFocused.set(false);
    syncSnapshot();
  };

  const rowMap = computed<Map<string, AppRowSnapshot>>(
    () =>
      new Map(
        props.snapshot().rows.map((row): [string, AppRowSnapshot] => [
          row.id,
          row,
        ]),
      ),
  );

  const pinnedOrder = computed<string[]>(
    (previous) => {
      const rows = props.snapshot().rows;
      const presentIds = new Set(rows.map((row) => row.id));
      const order = previous
        ? previous.filter((id) => presentIds.has(id))
        : [];
      const knownIds = new Set(order);
      for (const row of rows) {
        if (!knownIds.has(row.id)) {
          knownIds.add(row.id);
          order.push(row.id);
        }
      }
      return order;
    },
    {
      equals: (a, b) =>
        a.length === b.length && a.every((id, index) => id === b[index]),
    },
  );

  const inputSources = computed(() => props.snapshot().input_sources, {
    equals: (a, b) =>
      a.length === b.length &&
      a.every(
        (source, index) =>
          source.id === b[index].id &&
          source.name === b[index].name &&
          source.short_label === b[index].short_label &&
          source.icon_uri === b[index].icon_uri,
      ),
  });

  const filteredRowIds = computed<string[]>(
    () => {
      const keyword = query().trim().toLowerCase();
      const order = pinnedOrder();
      if (!keyword) return order;
      const rows = rowMap();
      return order.filter((id) => {
        const row = rows.get(id);
        if (!row) return false;
        return (
          row.name.toLowerCase().includes(keyword) ||
          row.id.toLowerCase().includes(keyword)
        );
      });
    },
    {
      equals: (a, b) =>
        a.length === b.length && a.every((id, index) => id === b[index]),
    },
  );

  const isEmpty = computed(() => filteredRowIds().length === 0);

  const handleApplyRecommended = () => {
    props.controller.applyRecommended();
    syncSnapshot();
  };

  const handleToggleSource = (rowId: string, sourceId: string) => {
    const row = rowMap().get(rowId);
    props.controller.setRule(
      rowId,
      row && row.configured_input_id === sourceId ? null : sourceId,
    );
    syncSnapshot();
  };

  const sources = () => inputSources();
  const permission = () => props.snapshot().permission;

  const renderRow = (rowId: string, index: number) => {
    const row = () => rowMap().get(rowId);
    return (
      <View>
        {index > 0 ? <Separator /> : null}
        <View
          testID={`app-row-${rowId}`}
          style={{
            flexDirection: "row",
            alignItems: "center",
            justifyContent: "space-between",
            paddingHorizontal: 14,
            paddingVertical: 10,
            gap: 10,
          }}
        >
          <View
            style={{
              flex: 1,
              flexDirection: "row",
              alignItems: "center",
              gap: 10,
            }}
          >
            {row()?.icon_uri ? (
              <Image
                testID={`app-icon-${rowId}`}
                src={row()?.icon_uri ?? ""}
                style={{ width: 28, height: 28, borderRadius: 6 }}
              />
            ) : (
              <View
                testID={`app-icon-${rowId}`}
                class="bg-muted border border-border"
                style={{
                  width: 28,
                  height: 28,
                  borderRadius: 6,
                  alignItems: "center",
                  justifyContent: "center",
                }}
              >
                <View
                  style={{
                    width: 10,
                    height: 10,
                    borderRadius: 2,
                    backgroundColor: "#171717",
                  }}
                />
              </View>
            )}

            <View
              style={{
                flex: 1,
                flexDirection: "row",
                alignItems: "center",
                gap: 6,
              }}
            >
              <Text
                class="text-foreground"
                style={{
                  fontSize: 13.5,
                  fontWeight: "500",
                  numberOfLines: 1,
                }}
              >
                {row()?.name ?? rowId}
              </Text>
              {row()?.is_active ? (
                <View
                  style={{
                    width: 6,
                    height: 6,
                    borderRadius: 3,
                    backgroundColor: "#171717",
                  }}
                />
              ) : null}
            </View>
          </View>

          <View
            style={{
              flexDirection: "row",
              alignItems: "center",
              gap: 4,
            }}
          >
            {sources().map((source) => {
              const tileState = () => {
                const currentRow = row();
                return currentRow ? inputTileState(currentRow, source) : "idle";
              };
              const isSelected = () => tileState() === "selected";
              const isRecommended = () => tileState() === "recommended";
              const iconFill = () =>
                isSelected()
                  ? "#171717"
                  : isRecommended()
                    ? "#737373"
                    : "#d4d4d8";
              const stateText = () =>
                isSelected()
                  ? "Configured"
                  : isRecommended()
                    ? "Frequent"
                    : "Unset";
              const glyph = badgeGlyph(source.id, source.short_label);
              const isSingleChar = [...glyph].length === 1;
              return (
                <Button
                  testID={`input-tile-${rowId}-${source.id}`}
                  variant="ghost"
                  size="icon-sm"
                  class="w-7 h-7 rounded-md bg-transparent hover:bg-neutral-100 cursor-default"
                  style={{ cursor: "default" }}
                  accessibilityLabel={`${row()?.name ?? rowId} · ${source.name} (${stateText()})`}
                  onPress={() => handleToggleSource(rowId, source.id)}
                >
                  {source.icon_uri ? (
                    <Image
                      testID={`input-icon-${rowId}-${source.id}`}
                      src={source.icon_uri}
                      style={{
                        width: 18,
                        height: 18,
                        tintColor: iconFill(),
                      }}
                    />
                  ) : (
                    <View
                      testID={`input-badge-${rowId}-${source.id}`}
                      style={{
                        width: isSingleChar ? 20 : undefined,
                        minWidth: 20,
                        height: 20,
                        paddingHorizontal: isSingleChar ? 0 : 4,
                        borderRadius: 5,
                        backgroundColor: iconFill(),
                        alignItems: "center",
                        justifyContent: "center",
                      }}
                    >
                      <Text
                        style={{
                          fontSize: isSingleChar ? 11 : 10,
                          lineHeight: isSingleChar ? 13 : 12,
                          fontWeight: "700",
                          color: "#ffffff",
                          numberOfLines: 1,
                        }}
                      >
                        {glyph}
                      </Text>
                    </View>
                  )}
                </Button>
              );
            })}
          </View>
        </View>
      </View>
    );
  };

  return (
    <View class="flex-1 bg-muted/40">
      <View
        desktop={{ windowDrag: true }}
        style={{
          height: titleBar().height,
          flexDirection: "row",
          alignItems: "center",
          justifyContent: "space-between",
          gap: 8,
          paddingLeft: titleBar().left,
          paddingRight: titleBar().right,
        }}
      >
        {syncPageOpen() ? (
          <Button
            testID="sync-back-btn"
            variant="ghost"
            size="xs"
            icon="chevron-left"
            class="h-7 px-2 text-xs font-medium text-neutral-700 hover:bg-neutral-100 cursor-default"
            style={{ cursor: "default" }}
            label="返回"
            onPress={closeSyncPage}
          />
        ) : (
          <View
            testID="app-search-group"
            style={{
              flexDirection: "row",
              alignItems: "center",
            }}
            class={
              searchFocused()
                ? "h-7 w-48 max-w-[200px] overflow-hidden rounded-md bg-white border border-neutral-400"
                : "h-7 w-48 max-w-[200px] overflow-hidden rounded-md bg-transparent border border-transparent hover:bg-white focus-within:bg-white focus-within:border-neutral-400"
            }
          >
            <InputGroup class="flex-1 h-full border-0 bg-transparent shadow-none focus-within:border-transparent focus-within:ring-0">
              <InputGroupAddon
                align="inline-start"
                icon="search"
                class="py-0 pl-2 pr-0 text-muted-foreground"
              />
              <InputGroupInput
                testID="app-search-input"
                value={query()}
                placeholder="Search"
                class="h-7 px-1.5 py-0 text-[13px] md:text-[13px]"
                style={{ fontSize: 13 } as unknown as ViewStyle}
                onChange={({ value }) => query.set(value)}
                onFocus={() => searchFocused.set(true)}
                onBlur={() => searchFocused.set(false)}
              />
              {query().length > 0 ? (
                <InputGroupAddon align="inline-end" class="py-0 pr-1.5">
                  <InputGroupButton
                    testID="clear-search-btn"
                    size="icon-xs"
                    icon="x"
                    class="cursor-default"
                    style={{ cursor: "default" }}
                    accessibilityLabel="Clear search"
                    onPress={() => query.set("")}
                  />
                </InputGroupAddon>
              ) : null}
            </InputGroup>
          </View>
        )}
        <View
          testID="titlebar-actions"
          style={{
            flexDirection: "row",
            alignItems: "center",
            gap: 6,
          }}
        >
          <Button
            testID="sync-settings-btn"
            variant="ghost"
            size="icon-sm"
            icon={
              props.snapshot().sync.state === "syncing"
                ? "loader-circle"
                : "cloud"
            }
            accessibilityLabel="Cross-device sync"
            class="w-7 h-7 rounded-md bg-transparent hover:bg-neutral-100 cursor-default"
            style={{ cursor: "default" }}
            onPress={toggleSyncPage}
          />
          {props.snapshot().pending_recommend_count > 0 ? (
            <Button
              testID="apply-recommended-btn"
              variant="default"
              size="xs"
              class="h-7 px-2.5 text-xs cursor-default"
              style={{ cursor: "default" }}
              label={`Apply (${props.snapshot().pending_recommend_count})`}
              onPress={handleApplyRecommended}
            />
          ) : null}
        </View>
      </View>

      {syncPageOpen() ? (
        <SyncPage
          controller={props.controller}
          snapshot={props.snapshot}
          onSnapshotChange={props.onSnapshotChange}
          onClose={closeSyncPage}
        />
      ) : (
        <View
          style={{
            flex: 1,
            paddingHorizontal: 14,
            paddingBottom: 14,
            gap: 10,
          }}
        >
          {!permission().supported ||
          !permission().input_monitoring_granted ||
          !permission().accessibility_granted ? (
            <Alert testID="permission-banner" icon="triangle-alert">
              <AlertDescription
                description={
                  permission().message ||
                  "Grant Input Monitoring and Accessibility permissions to enable automatic switching and typing habit recording."
                }
              >
                {permission().supported ? (
                  <View style={{ flexDirection: "row", gap: 8 }}>
                    {!permission().input_monitoring_granted ? (
                      <Button
                        testID="request-permission-btn"
                        size="xs"
                        variant="default"
                        class="cursor-default"
                        style={{ cursor: "default" }}
                        label={
                          !permission().accessibility_granted
                            ? "Input Monitoring"
                            : "Grant Access"
                        }
                        onPress={() => {
                          props.controller.requestPermission();
                          props.onSnapshotChange(props.controller.refresh());
                        }}
                      />
                    ) : null}
                    {!permission().accessibility_granted ? (
                      <Button
                        testID="request-accessibility-btn"
                        size="xs"
                        variant="default"
                        class="cursor-default"
                        style={{ cursor: "default" }}
                        label={
                          !permission().input_monitoring_granted
                            ? "Accessibility"
                            : "Grant Accessibility"
                        }
                        onPress={() => {
                          props.controller.requestAccessibilityPermission();
                          props.onSnapshotChange(props.controller.refresh());
                        }}
                      />
                    ) : null}
                    <Button
                      testID="recheck-permission-btn"
                      size="xs"
                      variant="outline"
                      class="cursor-default"
                      style={{ cursor: "default" }}
                      label="Recheck"
                      onPress={() => {
                        props.onSnapshotChange(props.controller.refresh());
                      }}
                    />
                  </View>
                ) : null}
              </AlertDescription>
            </Alert>
          ) : null}

          <Card class="flex-1 py-0 gap-0 overflow-hidden">
            <ScrollArea
              class="flex-1"
              style={{ display: isEmpty() ? "none" : "flex" }}
            >
              <View>
                {filteredRowIds().map((rowId, index) =>
                  renderRow(rowId, index),
                )}
              </View>
            </ScrollArea>
            {isEmpty() ? (
              <Empty class="flex-1">
                <EmptyHeader>
                  <EmptyMedia variant="icon" icon="search" />
                  <EmptyTitle
                    title={query().trim() ? "No matching apps" : "No apps yet"}
                  />
                  <EmptyDescription
                    description={
                      query().trim()
                        ? "Try a different keyword or clear the search."
                        : "Switch to any app and start typing to record its input source."
                    }
                  />
                </EmptyHeader>
              </Empty>
            ) : null}
          </Card>
        </View>
      )}
    </View>
  );
}
