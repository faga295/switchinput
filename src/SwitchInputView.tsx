import { Image, Text, View, computed, platform, reduceMotion, signal } from "nsh";
import type { ViewStyle } from "nsh";
import {
  Alert,
  AlertDescription,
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
  Spinner,
} from "nsh-shadcn";
import { currentWindow, isAvailable as desktopAvailable } from "nsh/desktop";
import { PermissionGate, needsPermissionGate } from "./PermissionGate";
import { LiquidButton, LiquidPopIn, LiquidTransition } from "./liquidGlass";
import {
  CLOUD_ICON_URI,
  GLOBE_ICON_URI,
  buildVisibleSiteRows,
  filterAppRows,
  filterSiteRows,
  getCurrentSiteDisplay,
  resetSyncDraftState,
  resolveSitesToggleTarget,
  shouldShowCurrentSiteStrip,
  type MainViewMode,
  type SwitchInputUiState,
} from "./popover";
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
  popoverMode?: boolean;
  uiState?: SwitchInputUiState;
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
    if (props.popoverMode) {
      return {
        height: 44,
        left: 14,
        right: 14,
      };
    }
    const area = win ? win.titleBar() : { height: 0, left: 0, right: 0 };
    return {
      height: Math.max(48, area.height),
      left: area.left > 0 ? area.left + 8 : platform.os === "macos" ? 78 : 14,
      right: area.right > 0 ? area.right + 8 : platform.os === "windows" ? 138 : 14,
    };
  });
  const query = props.uiState?.query ?? signal("");
  const searchFocused = signal(false);
  const syncPageOpen = props.uiState?.syncPageOpen ?? signal(false);
  const viewMode = props.uiState?.viewMode ?? signal<MainViewMode>("apps");
  const syncLoading = () => props.snapshot().sync.state === "syncing";

  const syncSnapshot = () => {
    props.onSnapshotChange(props.controller.snapshot());
  };

  const closeSyncPage = () => {
    syncPageOpen.set(false);
    searchFocused.set(false);
    if (props.uiState) {
      resetSyncDraftState(props.uiState.syncDraft);
    }
    syncSnapshot();
  };

  const toggleSyncPage = () => {
    if (syncPageOpen()) {
      closeSyncPage();
      return;
    }
    syncPageOpen.set(true);
    syncSnapshot();
  };

  const toggleSitesView = () => {
    if (syncPageOpen()) {
      syncPageOpen.set(false);
      if (props.uiState) {
        resetSyncDraftState(props.uiState.syncDraft);
      }
    }
    const nextAction = resolveSitesToggleTarget(
      viewMode(),
      props.snapshot().browser_extension,
      filterSiteRows(props.snapshot().rows).length > 0,
    );
    if (nextAction === "open-extension-store") {
      props.controller.openExtensionInstallGuide();
      viewMode.set("apps");
      syncSnapshot();
      return;
    }
    viewMode.set(nextAction);
    query.set("");
    searchFocused.set(false);
    syncSnapshot();
  };

  const handleOpenInstallGuide = () => {
    props.controller.openExtensionInstallGuide();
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

  const appRows = computed<AppRowSnapshot[]>(() =>
    filterAppRows(props.snapshot().rows),
  );

  const pinnedOrder = computed<string[]>(
    (previous) => {
      const rows = appRows();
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

  const sitePinnedOrder = computed<string[]>(
    (previous) => {
      const rows = filterSiteRows(props.snapshot().rows);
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

  const visibleSiteRows = computed<AppRowSnapshot[]>(() =>
    buildVisibleSiteRows(
      props.snapshot().rows,
      props.snapshot().browser_extension,
      query(),
      sitePinnedOrder(),
    ),
  );

  const isSitesEmpty = computed(() => visibleSiteRows().length === 0);

  const showCurrentSiteStrip = computed(() =>
    shouldShowCurrentSiteStrip(props.snapshot().browser_extension, query()),
  );

  const currentSiteDisplay = computed<AppRowSnapshot | null>(() =>
    showCurrentSiteStrip()
      ? getCurrentSiteDisplay(
          props.snapshot().rows,
          props.snapshot().browser_extension,
        )
      : null,
  );

  const pendingApplyCount = computed(() => {
    if (syncPageOpen()) return 0;
    if (viewMode() === "sites") {
      return props.snapshot().pending_site_recommend_count ?? 0;
    }
    return props.snapshot().pending_recommend_count;
  });

  const isSitesModeActive = computed(
    () => viewMode() === "sites",
  );

  const handleApplyRecommended = () => {
    if (viewMode() === "sites") {
      props.controller.applyRecommendedSites();
    } else {
      props.controller.applyRecommended();
    }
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
  const gateRequired = computed(() =>
    needsPermissionGate(props.snapshot().permission),
  );
  const permissionUnsupported = computed(
    () => !props.snapshot().permission.supported,
  );
  const activeSurface = computed<"gate" | "sync" | "sites" | "apps">(() => {
    if (gateRequired()) return "gate";
    if (syncPageOpen()) return "sync";
    if (viewMode() === "sites") return "sites";
    return "apps";
  });
  const activeSurfaceOrder = computed(() => {
    const surface = activeSurface();
    if (surface === "gate") return -1;
    if (surface === "apps") return 0;
    if (surface === "sites") return 1;
    return 2;
  });

  const renderInputTiles = (
    rowId: string,
    getRow: () => AppRowSnapshot | undefined,
  ) => (
    <View
      style={{
        flexDirection: "row",
        alignItems: "center",
        gap: 4,
        flexShrink: 0,
      }}
    >
      {sources().map((source) => {
        const tileState = () => {
          const currentRow = getRow();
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
          <LiquidButton
            testID={`input-tile-${rowId}-${source.id}`}
            variant="ghost"
            size="icon-sm"
            hoverScale={1.07}
            pressScale={1.12}
            class="w-7 h-7 rounded-md bg-transparent hover:bg-neutral-100 cursor-default"
            style={{ cursor: "default" }}
            accessibilityLabel={`${getRow()?.name ?? rowId} · ${source.name} (${stateText()})`}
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
                  borderCurve: "continuous",
                  backgroundColor: iconFill(),
                  alignItems: "center",
                  justifyContent: "center",
                  transitionProperty: reduceMotion()
                    ? undefined
                    : "background-color",
                  transitionTimingFunction: reduceMotion()
                    ? undefined
                    : "spring(256, 19.2)",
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
          </LiquidButton>
        );
      })}
    </View>
  );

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
            minWidth: 0,
            overflow: "hidden",
          }}
        >
          <View
            style={{
              flex: 1,
              minWidth: 0,
              overflow: "hidden",
              flexDirection: "row",
              alignItems: "center",
              gap: 10,
            }}
          >
            {row()?.icon_uri ? (
              <Image
                testID={`app-icon-${rowId}`}
                src={row()?.icon_uri ?? ""}
                style={{ width: 28, height: 28, borderRadius: 6, flexShrink: 0 }}
              />
            ) : (
              <View
                testID={`app-icon-${rowId}`}
                class="bg-muted border border-border"
                style={{
                  width: 28,
                  height: 28,
                  borderRadius: 6,
                  flexShrink: 0,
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
                minWidth: 0,
                overflow: "hidden",
                flexDirection: "row",
                alignItems: "center",
                gap: 6,
              }}
            >
              <Text
                testID={`app-name-${rowId}`}
                class="text-foreground"
                style={{
                  fontSize: 13.5,
                  fontWeight: "500",
                  flexShrink: 1,
                  minWidth: 0,
                  overflow: "hidden",
                  numberOfLines: 1,
                  textOverflow: "ellipsis",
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
                    flexShrink: 0,
                    backgroundColor: "#171717",
                  }}
                />
              ) : null}
            </View>
          </View>

          {renderInputTiles(rowId, row)}
        </View>
      </View>
    );
  };

  const renderSiteRow = (site: AppRowSnapshot, index: number) => {
    const showInherited = !site.configured_input_id && Boolean(site.inherited_from);
    return (
      <View>
        {index > 0 ? <Separator /> : null}
        <View
          testID={`site-row-${site.id}`}
          style={{
            flexDirection: "row",
            alignItems: "center",
            justifyContent: "space-between",
            paddingHorizontal: 14,
            paddingVertical: 10,
            gap: 10,
            minWidth: 0,
            overflow: "hidden",
          }}
        >
          <View
            style={{
              flex: 1,
              flexDirection: "row",
              alignItems: "center",
              gap: 10,
              minWidth: 0,
              overflow: "hidden",
            }}
          >
            <View
              testID={`site-icon-${site.id}`}
              style={{
                width: 28,
                height: 28,
                flexShrink: 0,
                alignItems: "center",
                justifyContent: "center",
              }}
            >
              {site.icon_uri ? (
                <Image
                  src={site.icon_uri}
                  style={{ width: 22, height: 22, borderRadius: 5 }}
                />
              ) : (
                <View
                  class="bg-muted border border-border"
                  style={{
                    width: 22,
                    height: 22,
                    borderRadius: 5,
                    alignItems: "center",
                    justifyContent: "center",
                  }}
                >
                  <Image
                    src={GLOBE_ICON_URI}
                    style={{ width: 13, height: 13, tintColor: "#737373" }}
                  />
                </View>
              )}
            </View>

            <View style={{ flex: 1, minWidth: 0, overflow: "hidden", gap: 1 }}>
              <View
                style={{
                  flexDirection: "row",
                  alignItems: "center",
                  gap: 6,
                  minWidth: 0,
                  overflow: "hidden",
                }}
              >
                <Text
                  testID={`site-name-${site.id}`}
                  class="text-foreground"
                  style={{
                    fontSize: 13.5,
                    fontWeight: "500",
                    flexShrink: 1,
                    minWidth: 0,
                    overflow: "hidden",
                    numberOfLines: 1,
                    textOverflow: "ellipsis",
                  }}
                >
                  {site.name}
                </Text>
                {site.is_active ? (
                  <View
                    style={{
                      width: 6,
                      height: 6,
                      borderRadius: 3,
                      flexShrink: 0,
                      backgroundColor: "#171717",
                    }}
                  />
                ) : null}
              </View>
              {showInherited ? (
                <Text
                  class="text-muted-foreground"
                  style={{
                    fontSize: 11,
                    lineHeight: 14,
                    minWidth: 0,
                    overflow: "hidden",
                    numberOfLines: 1,
                    textOverflow: "ellipsis",
                  }}
                >
                  {`Inherits ${site.inherited_from}`}
                </Text>
              ) : null}
            </View>
          </View>

          {renderInputTiles(site.id, () => rowMap().get(site.id) ?? site)}
        </View>
      </View>
    );
  };

  const renderCurrentSiteStrip = (site: AppRowSnapshot) => {
    const showInherited = !site.configured_input_id && Boolean(site.inherited_from);
    return (
      <View>
        <View
          testID="current-site-strip"
          class="bg-muted/40"
          style={{
            flexDirection: "row",
            alignItems: "center",
            justifyContent: "space-between",
            paddingHorizontal: 14,
            paddingVertical: 8,
            gap: 10,
            minWidth: 0,
            overflow: "hidden",
          }}
        >
          <View
            style={{
              flex: 1,
              flexDirection: "row",
              alignItems: "center",
              gap: 8,
              minWidth: 0,
              overflow: "hidden",
            }}
          >
            <View
              style={{
                width: 22,
                height: 22,
                flexShrink: 0,
                alignItems: "center",
                justifyContent: "center",
              }}
            >
              {site.icon_uri ? (
                <Image
                  src={site.icon_uri}
                  style={{ width: 18, height: 18, borderRadius: 4 }}
                />
              ) : (
                <View
                  class="bg-muted border border-border"
                  style={{
                    width: 18,
                    height: 18,
                    borderRadius: 4,
                    alignItems: "center",
                    justifyContent: "center",
                  }}
                >
                  <Image
                    src={GLOBE_ICON_URI}
                    style={{ width: 11, height: 11, tintColor: "#737373" }}
                  />
                </View>
              )}
            </View>
            <View style={{ flex: 1, minWidth: 0, overflow: "hidden", gap: 1 }}>
              <View
                style={{
                  flexDirection: "row",
                  alignItems: "center",
                  gap: 6,
                  minWidth: 0,
                  overflow: "hidden",
                }}
              >
                <Text
                  class="text-foreground"
                  style={{
                    fontSize: 12.5,
                    fontWeight: "500",
                    flexShrink: 1,
                    minWidth: 0,
                    overflow: "hidden",
                    numberOfLines: 1,
                    textOverflow: "ellipsis",
                  }}
                >
                  {site.name}
                </Text>
                <View
                  testID="current-site-active-dot"
                  style={{
                    width: 6,
                    height: 6,
                    borderRadius: 3,
                    flexShrink: 0,
                    backgroundColor: "#171717",
                  }}
                />
              </View>
              {showInherited ? (
                <Text
                  class="text-muted-foreground"
                  style={{
                    fontSize: 10.5,
                    lineHeight: 13,
                    minWidth: 0,
                    overflow: "hidden",
                    numberOfLines: 1,
                    textOverflow: "ellipsis",
                  }}
                >
                  {`Inherits ${site.inherited_from}`}
                </Text>
              ) : null}
            </View>
          </View>

          {renderInputTiles(site.id, () => rowMap().get(site.id) ?? site)}
        </View>
        <Separator />
      </View>
    );
  };

  const content = (
    <View class="flex-1 bg-muted/40">
      <View
        testID="switchinput-header"
        desktop={props.popoverMode ? undefined : { windowDrag: true }}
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
        {gateRequired() ? null : syncPageOpen() ? (
          <LiquidButton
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
              borderCurve: "continuous",
              transitionProperty: reduceMotion()
                ? undefined
                : "border-color, box-shadow",
              transitionTimingFunction: reduceMotion()
                ? undefined
                : "spring(256, 19.2)",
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
                placeholder={viewMode() === "sites" ? "Search sites" : "Search"}
                class="h-7 px-1.5 py-0 text-[13px] md:text-[13px]"
                style={{ fontSize: 13 } as unknown as ViewStyle}
                onChange={({ value }) => query.set(value)}
                onFocus={() => searchFocused.set(true)}
                onBlur={() => searchFocused.set(false)}
              />
              {query().length > 0 ? (
                <InputGroupAddon align="inline-end" class="py-0 pr-1.5">
                  <LiquidPopIn fromScale={0.45} fromX={-6}>
                    <InputGroupButton
                      testID="clear-search-btn"
                      size="icon-xs"
                      icon="x"
                      class="cursor-default"
                      style={{ cursor: "default" }}
                      accessibilityLabel="Clear search"
                      onPress={() => query.set("")}
                    />
                  </LiquidPopIn>
                </InputGroupAddon>
              ) : null}
            </InputGroup>
          </View>
        )}
        {gateRequired() ? null : (
          <View
            testID="titlebar-actions"
            style={{
              flexDirection: "row",
              alignItems: "center",
              gap: 6,
            }}
          >
            <LiquidButton
              testID="sites-toggle-btn"
              variant="ghost"
              size="icon-sm"
              accessibilityLabel="Website input rules"
              class={
                isSitesModeActive()
                  ? "w-7 h-7 gap-0 rounded-md bg-neutral-200/80 hover:bg-neutral-200 cursor-default"
                  : "w-7 h-7 gap-0 rounded-md bg-transparent hover:bg-neutral-100 cursor-default"
              }
              style={{ cursor: "default" }}
              onPress={toggleSitesView}
            >
              <Image
                src={GLOBE_ICON_URI}
                style={{ width: 15, height: 15, tintColor: "#171717" }}
              />
            </LiquidButton>
            <LiquidButton
              testID="sync-settings-btn"
              variant="ghost"
              size="icon-sm"
              accessibilityLabel="Cross-device sync"
              class="w-7 h-7 gap-0 rounded-md bg-transparent hover:bg-neutral-100 cursor-default"
              style={{ cursor: "default" }}
              onPress={toggleSyncPage}
            >
              {syncLoading() ? (
                <Spinner testID="sync-settings-spinner" />
              ) : (
                <Image
                  testID="sync-settings-icon"
                  src={CLOUD_ICON_URI}
                  style={{ width: 15, height: 15, tintColor: "#171717" }}
                />
              )}
            </LiquidButton>
            {pendingApplyCount() > 0 ? (
              <LiquidPopIn fromScale={0.86}>
                <LiquidButton
                  testID="apply-recommended-btn"
                  variant="default"
                  size="xs"
                  class="h-7 px-2.5 text-xs cursor-default"
                  style={{ cursor: "default" }}
                  label={`Apply (${pendingApplyCount()})`}
                  onPress={handleApplyRecommended}
                />
              </LiquidPopIn>
            ) : null}
          </View>
        )}
      </View>

      <LiquidTransition
        value={activeSurface()}
        order={activeSurfaceOrder()}
        duration={210}
        class={gateRequired() ? undefined : "bg-background"}
        style={{ flex: 1 }}
      >
        {gateRequired() ? (
          <PermissionGate
            controller={props.controller}
            snapshot={props.snapshot}
            onSnapshotChange={props.onSnapshotChange}
            inputMonitoringRequested={props.uiState?.inputMonitoringRequested}
          />
        ) : syncPageOpen() ? (
          <SyncPage
            controller={props.controller}
            snapshot={props.snapshot}
            onSnapshotChange={props.onSnapshotChange}
            onClose={closeSyncPage}
            draftState={props.uiState?.syncDraft}
          />
        ) : viewMode() === "sites" ? (
          <View
            testID="sites-view"
            style={{
              flex: 1,
            }}
          >
            <Separator />
            <View class="flex-1 bg-background overflow-hidden">
              {!props.snapshot().browser_extension?.connected ? (
                <View>
                  <View
                    testID="sites-disconnected-strip"
                    class="bg-muted/40"
                    style={{
                      flexDirection: "row",
                      alignItems: "center",
                      justifyContent: "space-between",
                      paddingHorizontal: 14,
                      paddingVertical: 7,
                      gap: 8,
                    }}
                  >
                    <Text
                      class="text-muted-foreground"
                      style={{
                        fontSize: 11.5,
                        lineHeight: 16,
                        numberOfLines: 1,
                        textOverflow: "ellipsis",
                        flex: 1,
                        minWidth: 0,
                        overflow: "hidden",
                      }}
                    >
                      Browser extension disconnected
                    </Text>
                    <LiquidButton
                      testID="sites-install-extension-btn"
                      variant="ghost"
                      size="xs"
                      class="h-6 px-2 text-xs text-neutral-700 hover:bg-neutral-200/70 cursor-default"
                      style={{ cursor: "default" }}
                      label="Install extension"
                      onPress={handleOpenInstallGuide}
                    />
                  </View>
                  <Separator />
                </View>
              ) : null}
              <ScrollArea
                class="flex-1"
                style={{ display: isSitesEmpty() ? "none" : "flex" }}
              >
                <View>
                  {visibleSiteRows().map((site, index) =>
                    renderSiteRow(site, index),
                  )}
                </View>
              </ScrollArea>
              {isSitesEmpty() ? (
                <Empty class="flex-1">
                  <EmptyHeader>
                    <EmptyMedia variant="icon">
                      <Image
                        src={GLOBE_ICON_URI}
                        style={{ width: 20, height: 20, tintColor: "#737373" }}
                      />
                    </EmptyMedia>
                    <EmptyTitle
                      title={query().trim() ? "No matching sites" : "No sites yet"}
                    />
                    <EmptyDescription
                      description={
                        query().trim()
                          ? "Try a different keyword or clear the search."
                          : "Visit websites with the browser extension enabled to configure them here."
                      }
                    />
                  </EmptyHeader>
                </Empty>
              ) : null}
            </View>
          </View>
        ) : (
          <View
            style={{
              flex: 1,
            }}
          >
            {permissionUnsupported() ? (
              <View style={{ paddingHorizontal: 14, paddingBottom: 10 }}>
                <Alert testID="permission-banner" icon="triangle-alert">
                  <AlertDescription
                    description={
                      permission().message ||
                      "Grant Input Monitoring and Accessibility permissions to enable automatic switching and typing habit recording."
                    }
                  />
                </Alert>
              </View>
            ) : null}

            <Separator />
            <View class="flex-1 bg-background overflow-hidden">
              {currentSiteDisplay()
                ? renderCurrentSiteStrip(currentSiteDisplay()!)
                : null}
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
            </View>
          </View>
        )}
      </LiquidTransition>
    </View>
  );

  if (props.popoverMode) {
    return (
      <View
        testID="popover-shell"
        class="flex-1 bg-background border border-border/80 overflow-hidden"
        style={{ borderRadius: 12, borderCurve: "continuous" }}
      >
        {content}
      </View>
    );
  }

  return content;
}
