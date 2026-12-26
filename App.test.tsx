import { expect, open, test, type AccessibilityNode, type App } from "nsh/test";
import {
  PERMISSION_POLL_BACKGROUND_MS,
  PERMISSION_POLL_GATED_MS,
  createGateAwareSnapshotSetter,
  getPermissionPollIntervalMs,
  hasPermissionChanged,
  needsPermissionGate,
  pollPermissionSnapshot,
} from "./src/controller";
import {
  LIQUID_OPTICAL_TRANSITION_SHADER,
  LIQUID_POPOVER_CURTAIN_CONFIG,
  LIQUID_SPRINGS,
  LIQUID_TRANSITION_CONFIG,
  createLiquidHoverPress,
} from "./src/liquidGlass";
import {
  MACOS_POPOVER_SIZE,
  MACOS_POPOVER_WINDOW_SIZE,
  POPOVER_GAP,
  POPOVER_SHADOW_INSET,
  buildVisibleSiteRows,
  createSyncDraftState,
  filterAppRows,
  filterSiteRows,
  getCurrentSiteDisplay,
  resetSyncDraftState,
  resolveInheritedParentDomain,
  resolvePopoverOrigin,
  resolvePopoverWindowLayout,
  resolveSitesToggleTarget,
  shouldShowCurrentSiteStrip,
  shouldIgnoreTrayClickAfterBlur,
} from "./src/popover";
import type {
  AppRowSnapshot,
  AppSnapshot,
  BrowserExtensionStatus,
} from "./src/types";

const DESKTOP_OPTS = { platform: "macos" as const, width: 460, height: 640 };
const SHORT_WINDOW_OPTS = { platform: "macos" as const, width: 460, height: 300 };
const POPOVER_OPTS = {
  platform: "macos" as const,
  width: MACOS_POPOVER_SIZE.width,
  height: MACOS_POPOVER_SIZE.height,
};
const POPOVER_CURTAIN_OPTS = {
  platform: "macos" as const,
  width: MACOS_POPOVER_WINDOW_SIZE.width,
  height: MACOS_POPOVER_WINDOW_SIZE.height,
  clock: {},
};

const EXPECTED_DEMO_ORDER = [
  { id: "com.microsoft.VSCode", name: "VS Code" },
  { id: "com.tencent.xinWeChat", name: "WeChat" },
  { id: "com.apple.Terminal", name: "Terminal" },
  { id: "com.apple.Safari", name: "Safari" },
  { id: "md.obsidian", name: "Obsidian" },
  { id: "com.figma.Desktop", name: "Figma" },
];

const INPUT_SOURCES = [
  { id: "com.apple.keylayout.ABC", name: "ABC" },
  { id: "com.apple.inputmethod.SCIM.ITABC", name: "Pinyin - Simplified" },
  { id: "com.apple.inputmethod.SCIM.WBX", name: "Wubi" },
];

type TileState = "Configured" | "Frequent" | "Unset";

const INITIAL_TILE_STATES: Record<string, Record<string, TileState>> = {
  "com.microsoft.VSCode": {
    "com.apple.keylayout.ABC": "Configured",
    "com.apple.inputmethod.SCIM.ITABC": "Frequent",
    "com.apple.inputmethod.SCIM.WBX": "Unset",
  },
  "com.tencent.xinWeChat": {
    "com.apple.keylayout.ABC": "Unset",
    "com.apple.inputmethod.SCIM.ITABC": "Frequent",
    "com.apple.inputmethod.SCIM.WBX": "Unset",
  },
  "com.apple.Terminal": {
    "com.apple.keylayout.ABC": "Frequent",
    "com.apple.inputmethod.SCIM.ITABC": "Unset",
    "com.apple.inputmethod.SCIM.WBX": "Unset",
  },
  "com.apple.Safari": {
    "com.apple.keylayout.ABC": "Unset",
    "com.apple.inputmethod.SCIM.ITABC": "Unset",
    "com.apple.inputmethod.SCIM.WBX": "Unset",
  },
  "md.obsidian": {
    "com.apple.keylayout.ABC": "Unset",
    "com.apple.inputmethod.SCIM.ITABC": "Unset",
    "com.apple.inputmethod.SCIM.WBX": "Unset",
  },
  "com.figma.Desktop": {
    "com.apple.keylayout.ABC": "Unset",
    "com.apple.inputmethod.SCIM.ITABC": "Unset",
    "com.apple.inputmethod.SCIM.WBX": "Unset",
  },
};

function accessibilityStrings(node: AccessibilityNode | null): string[] {
  if (!node) return [];
  return [
    node.label ?? "",
    node.name,
    node.description ?? "",
    ...node.children.flatMap((child) => accessibilityStrings(child)),
  ].filter((value) => value.length > 0);
}

function expectNoRemovedOrRecommendationWording(app: App) {
  const strings = [...app.texts(), ...accessibilityStrings(app.accessibility())];
  expect(strings.some((value) => value.includes("推荐"))).toBe(false);
  expect(strings.some((value) => /recommend/i.test(value))).toBe(false);
  expect(strings.some((value) => value.includes("首次输入"))).toBe(false);
  expect(app.texts().some((value) => /\d+\/\d+/.test(value))).toBe(false);
  expect(app.shows("id:auto-switch-toggle")).toBe(false);
  expect(app.shows("text:SwitchInput")).toBe(false);
  expect(app.texts()).not.toContain("SwitchInput");
  expect(app.shows("id:batch-mode-btn")).toBe(false);
  expect(app.shows("id:add-app-btn")).toBe(false);
  expect(app.shows("id:batch-toolbar")).toBe(false);
  expect(app.shows("id:feedback-banner")).toBe(false);
  expect(app.shows("id:undo-btn")).toBe(false);
  expect(app.shows("id:dismiss-feedback-btn")).toBe(false);
}

function expectNoMonogramAvatars(app: App) {
  const singleLetterTexts = app
    .texts()
    .map((text) => text.trim())
    .filter((text) => /^[A-Z]$/.test(text));
  const abcBadgeCount = EXPECTED_DEMO_ORDER.filter((item) =>
    app.shows(`id:input-badge-${item.id}-com.apple.keylayout.ABC`),
  ).length;
  expect(abcBadgeCount).toBe(EXPECTED_DEMO_ORDER.length);
  expect(singleLetterTexts).toEqual(Array(abcBadgeCount).fill("A"));
}

function expectCompactTitleBarControls(app: App) {
  const groupLayout = app.layout("id:app-search-group");
  expect(groupLayout).not.toBeNull();
  expect(groupLayout?.height).toBeLessThanOrEqual(32);
  expect(groupLayout?.width).toBeLessThanOrEqual(220);
  expect(groupLayout?.y).toBeGreaterThanOrEqual(0);
  expect((groupLayout?.y ?? 99) + (groupLayout?.height ?? 99)).toBeLessThanOrEqual(48);

  const inputLayout = app.layout("id:app-search-input");
  expect(inputLayout).not.toBeNull();
  expect(inputLayout?.height).toBeLessThanOrEqual(32);
  expect(inputLayout?.y).toBeGreaterThanOrEqual(0);
  expect((inputLayout?.y ?? 99) + (inputLayout?.height ?? 99)).toBeLessThanOrEqual(48);
}

function visibleAppNames(app: App): string[] {
  const expectedNames = new Set(EXPECTED_DEMO_ORDER.map((item) => item.name));
  return app.texts().filter((text) => expectedNames.has(text));
}

function expectDemoOrder(app: App) {
  expect(visibleAppNames(app)).toEqual(EXPECTED_DEMO_ORDER.map((item) => item.name));
}

function expectAllInputTiles(app: App) {
  for (const appInfo of EXPECTED_DEMO_ORDER) {
    for (const source of INPUT_SOURCES) {
      const testId = `input-tile-${appInfo.id}-${source.id}`;
      expect(app.shows(`id:${testId}`)).toBe(true);
      const tileLayout = app.layout(`id:${testId}`);
      expect(tileLayout?.width).toBe(28);
      expect(tileLayout?.height).toBe(28);
    }
  }
}

function expectTileState(app: App, appId: string, sourceId: string, state: TileState) {
  const appInfo = EXPECTED_DEMO_ORDER.find((item) => item.id === appId);
  const source = INPUT_SOURCES.find((item) => item.id === sourceId);
  expect(appInfo).toBeDefined();
  expect(source).toBeDefined();
  expect(app.accessibility(`id:input-tile-${appId}-${sourceId}`)?.label).toBe(
    `${appInfo?.name} · ${source?.name} (${state})`,
  );
}

test("renders compact demo apps, flat input tiles, and no removed controls", async () => {
  const app = await open("./src/TestEntry.tsx", DESKTOP_OPTS);

  expectNoRemovedOrRecommendationWording(app);
  expectNoMonogramAvatars(app);
  expect(app.texts()).not.toContain("批量");
  expect(app.texts()).not.toContain("+");

  expectCompactTitleBarControls(app);
  expect(app.shows("text:Search")).toBe(true);
  expect(app.value("id:app-search-input")).toBe("");
  expect(app.viewStyle("id:app-search-group")?.backgroundColor).toBeUndefined();
  expect(app.shows("id:clear-search-btn")).toBe(false);

  expect(app.shows("id:apply-recommended-btn")).toBe(true);
  expect(app.texts()).toContain("Apply (2)");
  const applyLayout = app.layout("id:apply-recommended-btn");
  expect(applyLayout).not.toBeNull();
  expect(applyLayout?.height).toBeLessThanOrEqual(32);
  expect((applyLayout?.y ?? 99) + (applyLayout?.height ?? 99)).toBeLessThanOrEqual(48);

  expectDemoOrder(app);
  for (const appInfo of EXPECTED_DEMO_ORDER) {
    expect(app.shows(`id:app-row-${appInfo.id}`)).toBe(true);
    expect(app.shows(`id:app-icon-${appInfo.id}`)).toBe(true);
    const iconLayout = app.layout(`id:app-icon-${appInfo.id}`);
    expect(iconLayout?.width).toBe(28);
    expect(iconLayout?.height).toBe(28);
  }

  expectAllInputTiles(app);
  for (const appInfo of EXPECTED_DEMO_ORDER) {
    for (const source of INPUT_SOURCES) {
      expectTileState(app, appInfo.id, source.id, INITIAL_TILE_STATES[appInfo.id][source.id]);
    }
  }

  expect(app.shows("id:input-badge-com.microsoft.VSCode-com.apple.keylayout.ABC")).toBe(true);
  expect(app.shows("id:input-icon-com.microsoft.VSCode-com.apple.keylayout.ABC")).toBe(false);
  expect(app.shows("id:input-icon-com.tencent.xinWeChat-com.apple.inputmethod.SCIM.ITABC")).toBe(true);
  expect(app.shows("id:input-badge-com.tencent.xinWeChat-com.apple.inputmethod.SCIM.ITABC")).toBe(false);
  expect(app.viewStyle("id:input-icon-com.tencent.xinWeChat-com.apple.inputmethod.SCIM.ITABC")?.opacity).toBe(1);
  expect(
    app.viewStyle("id:input-icon-com.figma.Desktop-com.apple.inputmethod.SCIM.ITABC")?.opacity,
  ).toBe(1);

  expect(
    app.viewStyle("id:input-badge-com.microsoft.VSCode-com.apple.keylayout.ABC")?.backgroundColor,
  ).toBe("#171717ff");
  expect(app.shows("id:input-icon-com.microsoft.VSCode-com.apple.inputmethod.SCIM.ITABC")).toBe(true);
  expect(
    app.viewStyle("id:input-badge-com.apple.Terminal-com.apple.keylayout.ABC")?.backgroundColor,
  ).toBe("#737373ff");
  expect(
    app.viewStyle("id:input-badge-com.figma.Desktop-com.apple.keylayout.ABC")?.backgroundColor,
  ).toBe("#d4d4d8ff");

  const selectedBg = app.viewStyle(
    "id:input-tile-com.microsoft.VSCode-com.apple.keylayout.ABC",
  )?.backgroundColor;
  const recommendedBg = app.viewStyle(
    "id:input-tile-com.tencent.xinWeChat-com.apple.inputmethod.SCIM.ITABC",
  )?.backgroundColor;
  const idleBg = app.viewStyle(
    "id:input-tile-com.figma.Desktop-com.apple.keylayout.ABC",
  )?.backgroundColor;
  expect(selectedBg).toBeUndefined();
  expect(recommendedBg).toBeUndefined();
  expect(idleBg).toBeUndefined();

  expectNoRemovedOrRecommendationWording(app);
});

test("filters apps in the compact search box and toggles its focus styling", async () => {
  const app = await open("./src/TestEntry.tsx", DESKTOP_OPTS);

  expectCompactTitleBarControls(app);
  expect(app.viewStyle("id:app-search-group")?.backgroundColor).toBeUndefined();

  await app.type("id:app-search-input", "WeChat");
  expect(app.value("id:app-search-input")).toBe("WeChat");
  expect(app.viewStyle("id:app-search-group")?.backgroundColor).toBe("#ffffffff");
  expect(app.shows("id:app-row-com.tencent.xinWeChat")).toBe(true);
  expect(app.shows("id:app-row-com.figma.Desktop")).toBe(false);
  expect(app.shows("id:input-tile-com.tencent.xinWeChat-com.apple.inputmethod.SCIM.ITABC")).toBe(true);
  expect(app.shows("id:clear-search-btn")).toBe(true);

  await app.press("id:clear-search-btn");
  expect(app.value("id:app-search-input")).toBe("");
  expect(app.shows("id:clear-search-btn")).toBe(false);
  expect(app.shows("id:app-row-com.figma.Desktop")).toBe(true);
  expect(app.shows("id:app-row-com.tencent.xinWeChat")).toBe(true);

  await app.type("id:app-search-input", "no-such-app");
  expect(app.shows("id:app-row-com.tencent.xinWeChat")).toBe(false);
  expect(app.texts()).toContain("No matching apps");
  expect(app.texts()).toContain("Try a different keyword or clear the search.");
  expectNoRemovedOrRecommendationWording(app);
  await app.press("id:clear-search-btn");
  expect(app.shows("id:app-row-com.microsoft.VSCode")).toBe(true);

  await app.clear("id:app-search-input");
  expect(app.shows("id:app-row-md.obsidian")).toBe(true);

  await app.press("id:input-tile-com.figma.Desktop-com.apple.keylayout.ABC");
  expect(app.viewStyle("id:app-search-group")?.backgroundColor).toBeUndefined();
});

test("keeps input tile labels accessible without tooltip overlays", async () => {
  const app = await open("./src/TestEntry.tsx", DESKTOP_OPTS);
  const pinyinTile = "input-tile-com.tencent.xinWeChat-com.apple.inputmethod.SCIM.ITABC";

  expect(app.accessibility(`id:${pinyinTile}`)?.label).toBe(
    "WeChat · Pinyin - Simplified (Frequent)",
  );
  await app.hover(`id:${pinyinTile}`);
  await app.wait(300);
  expect(app.texts()).not.toContain("Pinyin - Simplified · Frequent");
});

test("toggles app defaults in place without reordering or showing a feedback banner", async () => {
  const app = await open("./src/TestEntry.tsx", DESKTOP_OPTS);

  expect(app.shows("id:feedback-banner")).toBe(false);
  expectDemoOrder(app);
  const figmaLayoutBefore = app.layout("id:app-row-com.figma.Desktop");
  expect(figmaLayoutBefore).not.toBeNull();

  const figmaPinyin = "input-tile-com.figma.Desktop-com.apple.inputmethod.SCIM.ITABC";
  await app.press(`id:${figmaPinyin}`);
  expectTileState(app, "com.figma.Desktop", "com.apple.inputmethod.SCIM.ITABC", "Configured");
  expectTileState(app, "com.figma.Desktop", "com.apple.keylayout.ABC", "Unset");
  expect(app.shows("id:feedback-banner")).toBe(false);
  expect(app.shows("id:undo-btn")).toBe(false);
  expect(app.shows("id:dismiss-feedback-btn")).toBe(false);
  expectDemoOrder(app);
  expect(app.layout("id:app-row-com.figma.Desktop")?.y).toBe(figmaLayoutBefore?.y);

  await app.press(`id:${figmaPinyin}`);
  expectTileState(app, "com.figma.Desktop", "com.apple.inputmethod.SCIM.ITABC", "Unset");
  expect(app.shows("id:feedback-banner")).toBe(false);
  expectDemoOrder(app);

  const terminalAbc = "input-tile-com.apple.Terminal-com.apple.keylayout.ABC";
  expectTileState(app, "com.apple.Terminal", "com.apple.keylayout.ABC", "Frequent");
  await app.press(`id:${terminalAbc}`);
  expectTileState(app, "com.apple.Terminal", "com.apple.keylayout.ABC", "Configured");
  expectTileState(app, "com.apple.Terminal", "com.apple.inputmethod.SCIM.ITABC", "Unset");
  expect(app.shows("id:feedback-banner")).toBe(false);
  expectDemoOrder(app);

  await app.press(`id:${terminalAbc}`);
  expectTileState(app, "com.apple.Terminal", "com.apple.keylayout.ABC", "Frequent");
  expect(app.shows("id:feedback-banner")).toBe(false);
  expectDemoOrder(app);

  const terminalPinyin = "input-tile-com.apple.Terminal-com.apple.inputmethod.SCIM.ITABC";
  await app.press(`id:${terminalPinyin}`);
  expectTileState(app, "com.apple.Terminal", "com.apple.inputmethod.SCIM.ITABC", "Configured");
  expectTileState(app, "com.apple.Terminal", "com.apple.keylayout.ABC", "Unset");
  await app.press(`id:${terminalAbc}`);
  expectTileState(app, "com.apple.Terminal", "com.apple.keylayout.ABC", "Configured");
  expectTileState(app, "com.apple.Terminal", "com.apple.inputmethod.SCIM.ITABC", "Unset");

  const vscodeAbc = "input-tile-com.microsoft.VSCode-com.apple.keylayout.ABC";
  const vscodePinyin = "input-tile-com.microsoft.VSCode-com.apple.inputmethod.SCIM.ITABC";
  await app.press(`id:${vscodePinyin}`);
  expectTileState(app, "com.microsoft.VSCode", "com.apple.inputmethod.SCIM.ITABC", "Configured");
  expectTileState(app, "com.microsoft.VSCode", "com.apple.keylayout.ABC", "Unset");
  await app.press(`id:${vscodeAbc}`);
  expectTileState(app, "com.microsoft.VSCode", "com.apple.keylayout.ABC", "Configured");
  expectTileState(app, "com.microsoft.VSCode", "com.apple.inputmethod.SCIM.ITABC", "Unset");
  expectTileState(app, "com.microsoft.VSCode", "com.apple.inputmethod.SCIM.WBX", "Unset");

  expectDemoOrder(app);
  expect(app.layout("id:app-row-com.figma.Desktop")?.y).toBe(figmaLayoutBefore?.y);
  expect(app.shows("id:feedback-banner")).toBe(false);
  expectNoRemovedOrRecommendationWording(app);
});

test("applies pending frequent defaults without overwriting existing rules", async () => {
  const app = await open("./src/TestEntry.tsx", DESKTOP_OPTS);

  expect(app.shows("id:feedback-banner")).toBe(false);
  expect(app.shows("id:apply-recommended-btn")).toBe(true);
  expect(app.texts()).toContain("Apply (2)");

  await app.press("id:apply-recommended-btn");
  expect(app.shows("id:apply-recommended-btn")).toBe(false);
  expect(app.shows("id:feedback-banner")).toBe(false);
  expect(app.shows("id:undo-btn")).toBe(false);
  expect(app.shows("id:dismiss-feedback-btn")).toBe(false);
  expectDemoOrder(app);

  expectTileState(app, "com.microsoft.VSCode", "com.apple.keylayout.ABC", "Configured");
  expectTileState(app, "com.microsoft.VSCode", "com.apple.inputmethod.SCIM.ITABC", "Frequent");
  expect(
    app.viewStyle("id:input-badge-com.microsoft.VSCode-com.apple.keylayout.ABC")?.backgroundColor,
  ).toBe("#171717ff");
  expect(app.shows("id:input-icon-com.microsoft.VSCode-com.apple.inputmethod.SCIM.ITABC")).toBe(true);
  expectTileState(app, "com.tencent.xinWeChat", "com.apple.inputmethod.SCIM.ITABC", "Configured");
  expectTileState(app, "com.tencent.xinWeChat", "com.apple.keylayout.ABC", "Unset");
  expectTileState(app, "com.apple.Terminal", "com.apple.keylayout.ABC", "Configured");
  expectTileState(app, "com.apple.Terminal", "com.apple.inputmethod.SCIM.ITABC", "Unset");
  expectTileState(app, "com.apple.Safari", "com.apple.keylayout.ABC", "Unset");
  expectTileState(app, "md.obsidian", "com.apple.keylayout.ABC", "Unset");
  expectTileState(app, "com.figma.Desktop", "com.apple.keylayout.ABC", "Unset");
  expect(
    app.viewStyle("id:input-badge-com.apple.Terminal-com.apple.keylayout.ABC")?.backgroundColor,
  ).toBe("#171717ff");
  expect(
    app.viewStyle("id:input-icon-com.tencent.xinWeChat-com.apple.inputmethod.SCIM.ITABC")?.opacity,
  ).toBe(1);
  expectAllInputTiles(app);
  expectNoRemovedOrRecommendationWording(app);
});

test("keeps scroll position and row order when toggling a tile in a short window", async () => {
  const app = await open("./src/TestEntry.tsx", SHORT_WINDOW_OPTS);

  expectDemoOrder(app);
  const vscodeBefore = app.layout("id:app-row-com.microsoft.VSCode");
  expect(vscodeBefore).not.toBeNull();
  expect(vscodeBefore?.clipped).toBe(false);

  await app.scroll("id:app-row-com.figma.Desktop", 160);
  const vscodeScrolled = app.layout("id:app-row-com.microsoft.VSCode");
  expect(vscodeScrolled).not.toBeNull();
  expect(vscodeScrolled?.clipped).toBe(true);

  const figmaAbc = "input-tile-com.figma.Desktop-com.apple.keylayout.ABC";
  await app.press(`id:${figmaAbc}`);
  expectTileState(app, "com.figma.Desktop", "com.apple.keylayout.ABC", "Configured");
  expect(
    app.viewStyle("id:input-badge-com.figma.Desktop-com.apple.keylayout.ABC")?.backgroundColor,
  ).toBe("#171717ff");

  const vscodeAfter = app.layout("id:app-row-com.microsoft.VSCode");
  expect(vscodeAfter?.clipped).toBe(true);
  expect(Math.abs((vscodeAfter?.y ?? -9999) - (vscodeScrolled?.y ?? -10000))).toBeLessThan(1);
  expectDemoOrder(app);
  expect(app.shows("id:feedback-banner")).toBe(false);
});

test("places the cross-device sync trigger left of Apply in the titlebar", async () => {
  const app = await open("./src/TestEntry.tsx", DESKTOP_OPTS);

  expect(app.shows("id:sync-settings-btn")).toBe(true);
  expect(app.accessibility("id:sync-settings-btn")?.label).toBe("Cross-device sync");
  expect(app.shows("id:sync-status-indicator")).toBe(false);

  const syncLayout = app.layout("id:sync-settings-btn");
  const applyLayout = app.layout("id:apply-recommended-btn");
  expect(syncLayout).not.toBeNull();
  expect(applyLayout).not.toBeNull();
  expect(syncLayout!.height).toBeLessThanOrEqual(32);
  expect(syncLayout!.width).toBeLessThanOrEqual(32);
  expect(syncLayout!.y).toBeGreaterThanOrEqual(0);
  expect(syncLayout!.y + syncLayout!.height).toBeLessThanOrEqual(48);
  expect(applyLayout!.y).toBeGreaterThanOrEqual(0);
  expect(applyLayout!.y + applyLayout!.height).toBeLessThanOrEqual(48);
  expect(syncLayout!.x + syncLayout!.width).toBeLessThanOrEqual(applyLayout!.x + 0.5);
  expect(
    Math.abs(
      syncLayout!.y +
        syncLayout!.height / 2 -
        (applyLayout!.y + applyLayout!.height / 2),
    ),
  ).toBeLessThan(2);

  expectNoRemovedOrRecommendationWording(app);
});

test("opens the in-window sync page with four backend forms and live path previews", async () => {
  const app = await open("./src/TestEntry.tsx", DESKTOP_OPTS);

  await app.press("id:sync-settings-btn");
  expect(app.shows("id:sync-page")).toBe(true);
  expect(app.shows("id:sync-form")).toBe(true);
  expect(app.shows("id:sync-summary")).toBe(false);
  expect(app.shows("id:sync-back-btn")).toBe(true);
  expect(app.accessibility("id:sync-back-btn")?.label).toBe("返回");
  expect(app.shows("id:app-search-input")).toBe(false);
  expect(app.shows("id:sync-disable-btn")).toBe(false);
  expect(app.shows("id:sync-switch-hint")).toBe(false);
  expect(app.texts()).toContain("跨设备同步");
  expect(app.texts()).toContain("未开启 · 绑定后按当前系统自动同步");
  expect(app.texts()).toContain("改规则自动推送 · 启动与聚焦静默拉取");
  expect(app.shows("text:立即同步")).toBe(false);
  expect(app.shows("text:手动同步")).toBe(false);
  expect(app.shows("text:口令")).toBe(false);
  expect(app.shows("id:sync-cancel-btn")).toBe(true);
  expect(app.shows("text:取消")).toBe(true);
  expect(app.shows("text:开启同步")).toBe(true);

  for (const backend of ["webdav", "s3", "github", "azure"]) {
    expect(app.shows(`id:sync-backend-${backend}`)).toBe(true);
  }

  expect(app.shows("id:sync-github-repo")).toBe(true);
  expect(app.shows("id:sync-github-branch")).toBe(true);
  expect(app.shows("id:sync-github-folder")).toBe(true);
  expect(app.shows("id:sync-github-secret")).toBe(true);
  expect(app.texts()).toContain("switchinput/macos.json");
  await app.type("id:sync-github-folder", "team");
  await app.type("id:sync-github-secret", "draft-token");
  expect(app.texts()).toContain("team/switchinput/macos.json");

  await app.press("id:sync-backend-webdav");
  expect(app.texts()).toContain("跨设备同步");
  expect(app.shows("id:sync-webdav-url")).toBe(true);
  expect(app.shows("id:sync-webdav-username")).toBe(true);
  expect(app.shows("id:sync-webdav-secret")).toBe(true);
  expect(app.shows("id:sync-webdav-folder")).toBe(true);
  expect(app.shows("id:sync-github-repo")).toBe(false);
  await app.type("id:sync-webdav-folder", "dav");
  expect(app.texts()).toContain("dav/switchinput/macos.json");

  await app.press("id:sync-backend-s3");
  expect(app.texts()).toContain("跨设备同步");
  expect(app.shows("id:sync-s3-endpoint")).toBe(true);
  expect(app.shows("id:sync-s3-bucket")).toBe(true);
  expect(app.shows("id:sync-s3-region")).toBe(true);
  expect(app.shows("id:sync-s3-access-key")).toBe(true);
  expect(app.shows("id:sync-s3-secret")).toBe(true);
  expect(app.shows("id:sync-s3-folder")).toBe(true);
  await app.type("id:sync-s3-folder", "backup");
  expect(app.texts()).toContain("backup/switchinput/macos.json");

  await app.press("id:sync-backend-azure");
  expect(app.texts()).toContain("跨设备同步");
  expect(app.shows("id:sync-azure-url")).toBe(true);
  expect(app.shows("id:sync-azure-secret")).toBe(true);
  expect(app.shows("id:sync-azure-folder")).toBe(true);
  await app.type("id:sync-azure-folder", "azure");
  expect(app.texts()).toContain("azure/switchinput/macos.json");

  await app.press("id:sync-backend-github");
  expect(app.value("id:sync-github-secret")).toBe("draft-token");
  expect(app.value("id:sync-github-folder")).toBe("team");
});

test("follows Magpie form flow: enables GitHub sync, edits/switches/cancels, and turns off without titlebar dot", async () => {
  const app = await open("./src/TestEntry.tsx", DESKTOP_OPTS);

  await app.press("id:sync-settings-btn");
  await app.type("id:sync-github-repo", "not-a-repo");
  await app.type("id:sync-github-secret", "github-token");
  await app.press("id:sync-save-btn");

  expect(app.shows("id:sync-error-banner")).toBe(true);
  expect(app.texts().some((text) => text.includes("仓库格式应为 owner/repo。"))).toBe(true);
  expect(app.shows("id:sync-disable-btn")).toBe(false);
  expect(app.shows("id:sync-status-indicator")).toBe(false);
  expect(app.shows("id:sync-form")).toBe(true);

  await app.clear("id:sync-github-repo");
  await app.type("id:sync-github-repo", "https://github.com/owner/repo.git");
  await app.type("id:sync-github-folder", "team");
  await app.press("id:sync-save-btn");

  expect(app.shows("id:sync-error-banner")).toBe(false);
  expect(app.shows("id:sync-form")).toBe(false);
  expect(app.shows("id:sync-summary")).toBe(true);
  expect(app.shows("id:sync-edit-btn")).toBe(true);
  expect(app.shows("id:sync-disable-btn")).toBe(false);
  expect(app.texts()).toContain("GitHub 同步");
  expect(
    app
      .texts()
      .some(
        (text) =>
          text.includes("已自动同步") &&
          text.includes("github://owner/repo · 默认分支"),
      ),
  ).toBe(true);
  expect(app.shows("id:sync-status-indicator")).toBe(false);
  expect(app.texts()).toContain("team/switchinput/macos.json");

  await app.press("id:sync-edit-btn");
  expect(app.shows("id:sync-form")).toBe(true);
  expect(app.shows("id:sync-disable-btn")).toBe(true);
  expect(app.shows("text:关闭同步")).toBe(true);
  expect(app.shows("text:取消")).toBe(true);
  expect(app.shows("text:保存")).toBe(true);
  expect(app.accessibility("id:sync-backend-github")?.label).toBe("GitHub · 使用中");
  expect(app.texts()).toContain("当前正同步到这里。");
  expect(app.value("id:sync-github-repo")).toBe("owner/repo");
  expect(app.value("id:sync-github-secret")).toBe("");
  expect(app.shows("text:已保存 · 输入新的即可替换")).toBe(true);

  await app.press("id:sync-backend-s3");
  expect(app.texts()).toContain("GitHub 同步");
  expect(app.shows("text:改为同步到 S3")).toBe(true);
  expect(
    app
      .texts()
      .some((text) =>
        text.includes("当前同步到 GitHub。保存后将改为同步到这里"),
      ),
  ).toBe(true);

  await app.press("id:sync-cancel-btn");
  expect(app.shows("id:sync-form")).toBe(false);
  expect(app.shows("id:sync-summary")).toBe(true);

  await app.press("id:sync-edit-btn");
  await app.press("id:sync-disable-btn");
  expect(app.shows("id:sync-form")).toBe(false);
  expect(app.shows("id:sync-summary")).toBe(true);
  expect(app.shows("id:sync-disable-btn")).toBe(false);
  expect(app.shows("id:sync-status-indicator")).toBe(false);
  expect(app.shows("id:sync-setup-btn")).toBe(true);
  expect(app.texts()).toContain("跨设备同步");
  expect(app.texts()).toContain("未开启 · 绑定后按当前系统自动同步");
  expect(app.texts().some((text) => text.includes("已自动同步"))).toBe(false);

  await app.press("id:sync-setup-btn");
  expect(app.shows("id:sync-form")).toBe(true);
  expect(app.shows("text:开启同步")).toBe(true);
  expect(app.accessibility("id:sync-backend-github")?.label).toBe("GitHub");
  expect(app.value("id:sync-github-repo")).toBe("owner/repo");
  expect(app.shows("text:已保存 · 输入新的即可替换")).toBe(true);
});

test("returns to the app list with back, cancel from initial setup, and sync trigger", async () => {
  const app = await open("./src/TestEntry.tsx", DESKTOP_OPTS);

  await app.press("id:sync-settings-btn");
  expect(app.shows("id:sync-page")).toBe(true);
  await app.press("id:sync-settings-btn");
  expect(app.shows("id:sync-page")).toBe(false);
  expect(app.shows("id:app-search-input")).toBe(true);
  expect(app.shows("id:app-row-com.microsoft.VSCode")).toBe(true);

  await app.press("id:sync-settings-btn");
  expect(app.shows("id:sync-page")).toBe(true);
  await app.press("id:sync-back-btn");
  expect(app.shows("id:sync-page")).toBe(false);
  expect(app.shows("id:app-search-input")).toBe(true);
  expect(app.shows("id:app-row-com.microsoft.VSCode")).toBe(true);
  expect(app.shows("id:apply-recommended-btn")).toBe(true);

  await app.press("id:sync-settings-btn");
  expect(app.shows("id:sync-form")).toBe(true);
  await app.press("id:sync-cancel-btn");
  expect(app.shows("id:sync-page")).toBe(false);
  expect(app.shows("id:app-search-input")).toBe(true);
});

test("rejects Azure container URL containing a SAS query string without enabling sync", async () => {
  const app = await open("./src/TestEntry.tsx", DESKTOP_OPTS);

  await app.press("id:sync-settings-btn");
  await app.press("id:sync-backend-azure");
  await app.type(
    "id:sync-azure-url",
    "https://acct.blob.core.windows.net/container?sv=2024&sig=TOPSECRET",
  );
  await app.type("id:sync-azure-secret", "sv=2024&sig=TOPSECRET");
  await app.press("id:sync-save-btn");

  expect(app.shows("id:sync-error-banner")).toBe(true);
  expect(app.texts().some((text) => text.includes("容器地址不要包含"))).toBe(true);
  expect(app.shows("id:sync-disable-btn")).toBe(false);
  expect(app.shows("id:sync-status-indicator")).toBe(false);
});

test("normalizes supported GitHub repo URLs to owner/repo", async () => {
  const app = await open("./src/TestEntry.tsx", DESKTOP_OPTS);

  await app.press("id:sync-settings-btn");
  await app.type("id:sync-github-repo", "https://www.github.com/owner/repo");
  await app.type("id:sync-github-secret", "github-token");
  await app.press("id:sync-save-btn");

  expect(app.shows("id:sync-error-banner")).toBe(false);
  expect(app.shows("id:sync-summary")).toBe(true);
  expect(
    app.texts().some((text) => text.includes("github://owner/repo · 默认分支")),
  ).toBe(true);

  for (const input of [
    "owner/repo",
    "https://github.com/owner/repo",
    "https://github.com/owner/repo.git",
    "github.com/owner/repo",
    "https://github.com/owner/repo?tab=readme-ov-file",
    "https://github.com/owner/repo#readme",
    "git@github.com:owner/repo.git",
  ]) {
    await app.press("id:sync-edit-btn");
    await app.clear("id:sync-github-repo");
    await app.type("id:sync-github-repo", input);
    await app.press("id:sync-save-btn");

    expect(app.shows("id:sync-error-banner")).toBe(false);
    expect(app.shows("id:sync-summary")).toBe(true);
    expect(
      app.texts().some((text) => text.includes("github://owner/repo · 默认分支")),
    ).toBe(true);
  }
});

test("rejects malformed GitHub repo slugs without enabling sync", async () => {
  const app = await open("./src/TestEntry.tsx", DESKTOP_OPTS);

  await app.press("id:sync-settings-btn");
  await app.type("id:sync-github-secret", "github-token");

  for (const input of [
    "git@gitlab.com:owner/repo.git",
    "owner/repo?bad=1",
    "owner/repo#frag",
    "https://github.com/owner/repo/tree/main",
    "./repo",
    "owner/..",
  ]) {
    await app.clear("id:sync-github-repo");
    await app.type("id:sync-github-repo", input);
    await app.press("id:sync-save-btn");

    expect(app.shows("id:sync-error-banner")).toBe(true);
    expect(
      app.texts().some((text) => text.includes("仓库格式应为 owner/repo。")),
    ).toBe(true);
    expect(app.shows("id:sync-form")).toBe(true);
    expect(app.shows("id:sync-disable-btn")).toBe(false);
    expect(app.shows("id:sync-status-indicator")).toBe(false);
    expect(app.texts()).toContain("未开启 · 绑定后按当前系统自动同步");
  }
});

test("keeps active GitHub sync healthy after a Rust-rejected S3 switch", async () => {
  const app = await open("./src/TestEntry.tsx", DESKTOP_OPTS);

  await app.press("id:sync-settings-btn");
  await app.type("id:sync-github-repo", "owner/repo");
  await app.type("id:sync-github-secret", "github-token");
  await app.press("id:sync-save-btn");
  expect(app.shows("id:sync-summary")).toBe(true);
  expect(app.viewStyle("id:sync-status-dot")?.backgroundColor).toBe("#171717ff");

  await app.press("id:sync-edit-btn");
  await app.press("id:sync-backend-s3");
  await app.type("id:sync-s3-endpoint", "https://bad host");
  await app.type("id:sync-s3-bucket", "bucket");
  await app.type("id:sync-s3-access-key", "AKID");
  await app.type("id:sync-s3-secret", "s3-secret");
  await app.press("id:sync-save-btn");

  expect(app.shows("id:sync-form")).toBe(true);
  expect(app.shows("id:sync-error-banner")).toBe(true);
  expect(
    app.texts().some((text) => text.includes("S3 endpoint has an invalid host")),
  ).toBe(true);
  expect(app.viewStyle("id:sync-status-dot")?.backgroundColor).toBe("#171717ff");

  await app.press("id:sync-backend-github");
  expect(app.shows("id:sync-error-banner")).toBe(false);
  expect(app.shows("id:sync-github-repo")).toBe(true);

  await app.press("id:sync-cancel-btn");
  expect(app.shows("id:sync-summary")).toBe(true);
  expect(app.shows("id:sync-error-banner")).toBe(false);
  expect(app.viewStyle("id:sync-status-dot")?.backgroundColor).toBe("#171717ff");
  expect(app.texts().some((text) => text.includes("已自动同步"))).toBe(true);
  expect(
    app.texts().some((text) => text.includes("S3 endpoint has an invalid host")),
  ).toBe(false);
  expect(app.shows("id:sync-status-indicator")).toBe(false);
});

test("keeps disabled sync neutral after a Rust-rejected S3 setup save", async () => {
  const app = await open("./src/TestEntry.tsx", DESKTOP_OPTS);

  await app.press("id:sync-settings-btn");
  await app.press("id:sync-backend-s3");
  await app.type("id:sync-s3-endpoint", "https://bad host");
  await app.type("id:sync-s3-bucket", "bucket");
  await app.type("id:sync-s3-access-key", "AKID");
  await app.type("id:sync-s3-secret", "s3-secret");
  await app.press("id:sync-save-btn");

  expect(app.shows("id:sync-form")).toBe(true);
  expect(app.shows("id:sync-error-banner")).toBe(true);
  expect(
    app.texts().some((text) => text.includes("S3 endpoint has an invalid host")),
  ).toBe(true);
  expect(app.viewStyle("id:sync-status-dot")?.backgroundColor).toBe("#a1a1aaff");

  await app.press("id:sync-cancel-btn");
  expect(app.shows("id:sync-page")).toBe(false);

  await app.press("id:sync-settings-btn");
  expect(app.shows("id:sync-page")).toBe(true);
  expect(app.shows("id:sync-error-banner")).toBe(false);
  expect(app.viewStyle("id:sync-status-dot")?.backgroundColor).toBe("#a1a1aaff");
  expect(
    app.texts().some((text) => text.includes("S3 endpoint has an invalid host")),
  ).toBe(false);
  expect(app.texts()).toContain("未开启 · 绑定后按当前系统自动同步");
});

test("rejects S3 endpoints containing query or fragment parameters", async () => {
  const app = await open("./src/TestEntry.tsx", DESKTOP_OPTS);

  await app.press("id:sync-settings-btn");
  await app.press("id:sync-backend-s3");
  await app.type("id:sync-s3-endpoint", "https://s3.example.com?bad=1");
  await app.type("id:sync-s3-bucket", "bucket");
  await app.type("id:sync-s3-access-key", "AKID");
  await app.type("id:sync-s3-secret", "s3-secret");
  await app.press("id:sync-save-btn");

  expect(app.shows("id:sync-error-banner")).toBe(true);
  expect(
    app.texts().some((text) => text.includes("Endpoint 不要包含 ? 或 # 参数。")),
  ).toBe(true);
  expect(app.shows("id:sync-disable-btn")).toBe(false);
  expect(app.shows("id:sync-status-indicator")).toBe(false);
});

test("rejects Azure SAS tokens containing whitespace", async () => {
  const app = await open("./src/TestEntry.tsx", DESKTOP_OPTS);

  await app.press("id:sync-settings-btn");
  await app.press("id:sync-backend-azure");
  await app.type("id:sync-azure-url", "https://acct.blob.core.windows.net/container");
  await app.type("id:sync-azure-secret", "sv=2024 sig=TOPSECRET");
  await app.press("id:sync-save-btn");

  expect(app.shows("id:sync-error-banner")).toBe(true);
  expect(
    app.texts().some((text) => text.includes("SAS 令牌不能包含空白字符。")),
  ).toBe(true);
  expect(app.shows("id:sync-disable-btn")).toBe(false);
  expect(app.shows("id:sync-status-indicator")).toBe(false);
});

test("restores the last active backend after disabling sync", async () => {
  const app = await open("./src/TestEntry.tsx", DESKTOP_OPTS);

  await app.press("id:sync-settings-btn");
  await app.press("id:sync-backend-webdav");
  await app.type("id:sync-webdav-url", "https://dav.example.com/dav/");
  await app.type("id:sync-webdav-secret", "dav-secret");
  await app.press("id:sync-save-btn");
  expect(app.shows("id:sync-summary")).toBe(true);
  expect(app.texts()).toContain("WebDAV 同步");

  await app.press("id:sync-edit-btn");
  await app.press("id:sync-backend-github");
  await app.type("id:sync-github-repo", "owner/repo");
  await app.type("id:sync-github-secret", "github-token");
  await app.press("id:sync-save-btn");
  expect(app.shows("id:sync-summary")).toBe(true);
  expect(app.texts()).toContain("GitHub 同步");

  await app.press("id:sync-edit-btn");
  await app.press("id:sync-disable-btn");
  expect(app.shows("id:sync-summary")).toBe(true);
  expect(app.texts()).toContain("跨设备同步");
  expect(app.shows("id:sync-setup-btn")).toBe(true);

  await app.press("id:sync-setup-btn");
  expect(app.shows("id:sync-form")).toBe(true);
  expect(app.shows("id:sync-github-repo")).toBe(true);
  expect(app.value("id:sync-github-repo")).toBe("owner/repo");
  expect(app.shows("id:sync-webdav-url")).toBe(false);
  expect(app.accessibility("id:sync-backend-github")?.label).toBe("GitHub");
  expect(app.accessibility("id:sync-backend-webdav")?.label).toBe("WebDAV");
});

test("enforces hard permission gate until both permissions are allowed", async () => {
  const app = await open("./src/TestGateEntry.tsx", DESKTOP_OPTS);

  expect(app.shows("id:permission-gate")).toBe(true);
  expect(app.shows("id:permission-icon-input-monitoring")).toBe(true);
  expect(app.shows("id:permission-icon-accessibility")).toBe(true);
  expect(app.shows("id:allow-input-monitoring-btn")).toBe(true);
  expect(app.shows("id:allow-accessibility-btn")).toBe(true);
  expect(app.shows("id:app-search-group")).toBe(false);
  expect(app.shows("id:sync-settings-btn")).toBe(false);
  expect(app.shows("id:apply-recommended-btn")).toBe(false);
  expect(app.shows("text:VS Code")).toBe(false);

  const axRow = app.layout("id:permission-row-accessibility");
  const imRow = app.layout("id:permission-row-input-monitoring");
  expect(axRow).not.toBeNull();
  expect(imRow).not.toBeNull();
  expect((axRow?.y ?? 999) < (imRow?.y ?? 0)).toBe(true);

  await expect(app.press("id:allow-input-monitoring-btn")).rejects.toThrow(/disabled/);
  expect(app.shows("id:permission-granted-input-monitoring")).toBe(false);
  expect(app.shows("id:allow-input-monitoring-btn")).toBe(true);

  await app.press("id:allow-accessibility-btn");
  expect(app.shows("id:permission-granted-accessibility")).toBe(true);
  expect(app.texts()).toContain("Allowed");
  expect(app.shows("id:allow-accessibility-btn")).toBe(false);
  expect(app.shows("id:permission-gate")).toBe(true);
  expect(app.shows("id:app-search-group")).toBe(false);

  await app.press("id:allow-input-monitoring-btn");
  expect(app.shows("id:permission-gate")).toBe(false);
  expect(app.shows("id:app-search-group")).toBe(true);
  expect(app.shows("id:sync-settings-btn")).toBe(true);
  expect(app.shows("text:VS Code")).toBe(true);
});

function makeGateSnapshot(
  revision: number,
  inputMonitoring: boolean,
  accessibility: boolean,
): AppSnapshot {
  return {
    revision,
    enabled: true,
    current_input_id: null,
    active_app: null,
    input_sources: [],
    rows: [],
    pending_recommend_count: 0,
    can_undo: false,
    undo_label: null,
    permission: {
      platform: "macos",
      supported: true,
      input_monitoring_granted: inputMonitoring,
      accessibility_granted: accessibility,
      message: null,
    },
    listener_running: true,
    last_error: null,
    sync: {
      platform: "macos",
      remote_file_name: "macos.json",
      active_backend: null,
      state: "idle",
      target_summary: null,
      last_synced_ms: null,
      last_error: null,
      settings: {
        active_backend: null,
        last_active_backend: null,
        webdav: { url: "", username: "", folder: "" },
        s3: { endpoint: "", bucket: "", region: "", access_key_id: "", folder: "" },
        github: { repo: "", branch: "", folder: "" },
        azure: { container_url: "", folder: "" },
      },
      secrets_present: { webdav: false, s3: false, github: false, azure: false },
    },
  };
}

test("unlocks gated snapshot via controller.refresh() exactly once", () => {
  let current = makeGateSnapshot(1, false, false);
  const refreshedSnapshot = makeGateSnapshot(3, true, true);
  let refreshCalls = 0;
  const applied: AppSnapshot[] = [];

  const snapshot = {
    set(next: AppSnapshot) {
      current = next;
      applied.push(next);
    },
  };
  const applySnapshot = createGateAwareSnapshotSetter(
    {
      refresh() {
        refreshCalls += 1;
        return refreshedSnapshot;
      },
    },
    snapshot,
    () => needsPermissionGate(current.permission),
  );

  const stillGated = makeGateSnapshot(2, false, true);
  applySnapshot(stillGated);
  expect(refreshCalls).toBe(0);
  expect(current).toBe(stillGated);

  const unlockedFromAllowOrPoller = makeGateSnapshot(2, true, true);
  applySnapshot(unlockedFromAllowOrPoller);
  expect(refreshCalls).toBe(1);
  expect(current).toBe(refreshedSnapshot);

  const postUnlockUpdate = makeGateSnapshot(4, true, true);
  applySnapshot(postUnlockUpdate);
  expect(refreshCalls).toBe(1);
  expect(current).toBe(postUnlockUpdate);
  expect(applied).toEqual([stillGated, refreshedSnapshot, postUnlockUpdate]);
});

test("resolvePopoverOrigin anchors below tray icon, clamps to edges, and handles multi-display/fallback", () => {
  const primaryDisplay = {
    id: "0000000000000001",
    bounds: { origin: { x: 0, y: 0 }, size: { width: 1440, height: 900 } },
    visibleBounds: { origin: { x: 0, y: 25 }, size: { width: 1440, height: 875 } },
    primary: true,
    name: "Built-in",
    scaleFactor: 2,
    cutouts: [],
  };
  const secondaryDisplay = {
    id: "0000000000000002",
    bounds: { origin: { x: 1440, y: 0 }, size: { width: 1920, height: 1080 } },
    visibleBounds: { origin: { x: 1440, y: 25 }, size: { width: 1920, height: 1055 } },
    primary: false,
    name: "External",
    scaleFactor: 2,
    cutouts: [],
  };

  expect(
    resolvePopoverOrigin({
      anchorBounds: null,
      displays: [],
      size: MACOS_POPOVER_SIZE,
    }),
  ).toBeNull();

  // Centered below a mid-bar tray icon
  expect(
    resolvePopoverOrigin({
      anchorBounds: { origin: { x: 900, y: 0 }, size: { width: 28, height: 24 } },
      displays: [primaryDisplay],
      size: MACOS_POPOVER_SIZE,
    }),
  ).toEqual({ x: 704, y: 31 });

  // Right-edge clamp when tray icon is near right side of menu bar
  expect(
    resolvePopoverOrigin({
      anchorBounds: { origin: { x: 1390, y: 0 }, size: { width: 28, height: 24 } },
      displays: [primaryDisplay],
      size: MACOS_POPOVER_SIZE,
    }),
  ).toEqual({ x: 1010, y: 31 });

  // Left-edge clamp when tray icon is near left edge
  expect(
    resolvePopoverOrigin({
      anchorBounds: { origin: { x: 20, y: 0 }, size: { width: 28, height: 24 } },
      displays: [primaryDisplay],
      size: MACOS_POPOVER_SIZE,
    }),
  ).toEqual({ x: 10, y: 31 });

  // Multi-display: chooses secondary display containing the tray icon
  expect(
    resolvePopoverOrigin({
      anchorBounds: { origin: { x: 3200, y: 0 }, size: { width: 28, height: 24 } },
      displays: [primaryDisplay, secondaryDisplay],
      size: MACOS_POPOVER_SIZE,
    }),
  ).toEqual({ x: 2930, y: 31 });

  // Fallback when anchorBounds is null (e.g. Spotlight reopen / initial permission gate)
  expect(
    resolvePopoverOrigin({
      anchorBounds: null,
      displays: [primaryDisplay, secondaryDisplay],
      size: MACOS_POPOVER_SIZE,
    }),
  ).toEqual({ x: 1010, y: 31 });

  expect(
    resolvePopoverOrigin({
      anchorBounds: { origin: { x: -200, y: 0 }, size: { width: 28, height: 24 } },
      displays: [primaryDisplay, secondaryDisplay],
      size: MACOS_POPOVER_SIZE,
    }),
  ).toEqual({ x: 1010, y: 31 });

  expect(
    resolvePopoverOrigin({
      anchorBounds: { origin: { x: 100, y: -1080 }, size: { width: 28, height: 24 } },
      displays: [primaryDisplay, secondaryDisplay],
      size: MACOS_POPOVER_SIZE,
    }),
  ).toEqual({ x: 1010, y: 31 });

  expect(
    resolvePopoverOrigin({
      anchorBounds: { origin: { x: 100, y: 900 }, size: { width: 28, height: 24 } },
      displays: [primaryDisplay, secondaryDisplay],
      size: MACOS_POPOVER_SIZE,
    }),
  ).toEqual({ x: 1010, y: 31 });
});

test("POPOVER_SHADOW_INSET, MACOS_POPOVER_WINDOW_SIZE, and resolvePopoverWindowLayout keep card aligned and clamped", () => {
  const primaryDisplay = {
    id: "0000000000000001",
    bounds: { origin: { x: 0, y: 0 }, size: { width: 1440, height: 900 } },
    visibleBounds: { origin: { x: 0, y: 25 }, size: { width: 1440, height: 875 } },
    primary: true,
    name: "Built-in",
    scaleFactor: 2,
    cutouts: [],
  };
  const secondaryDisplay = {
    id: "0000000000000002",
    bounds: { origin: { x: 1440, y: 0 }, size: { width: 1920, height: 1080 } },
    visibleBounds: { origin: { x: 1440, y: 25 }, size: { width: 1920, height: 1055 } },
    primary: false,
    name: "External",
    scaleFactor: 2,
    cutouts: [],
  };
  const shortDisplay = {
    id: "0000000000000003",
    bounds: { origin: { x: 0, y: 0 }, size: { width: 1440, height: 600 } },
    visibleBounds: { origin: { x: 0, y: 25 }, size: { width: 1440, height: 575 } },
    primary: true,
    name: "Short",
    scaleFactor: 2,
    cutouts: [],
  };

  expect(POPOVER_SHADOW_INSET).toEqual({
    top: POPOVER_GAP,
    right: 28,
    bottom: 40,
    left: 28,
  });
  expect(MACOS_POPOVER_WINDOW_SIZE).toEqual({
    width: MACOS_POPOVER_SIZE.width + 56,
    height: MACOS_POPOVER_SIZE.height + POPOVER_GAP + 40,
  });
  expect(
    resolvePopoverWindowLayout({
      anchorBounds: null,
      displays: [],
      size: MACOS_POPOVER_SIZE,
    }),
  ).toBeNull();

  const centered = resolvePopoverWindowLayout({
    anchorBounds: { origin: { x: 900, y: 0 }, size: { width: 28, height: 24 } },
    displays: [primaryDisplay],
    size: MACOS_POPOVER_SIZE,
  });
  expect(centered).not.toBeNull();
  expect(centered!.inset).toEqual({ top: 6, right: 28, bottom: 40, left: 28 });
  expect(centered!.windowBounds.origin.x + centered!.inset.left).toBe(centered!.cardOrigin.x);
  expect(centered!.windowBounds.origin.y + centered!.inset.top).toBe(centered!.cardOrigin.y);
  expect(centered!.windowBounds.origin.x).toBeGreaterThanOrEqual(primaryDisplay.visibleBounds.origin.x);
  expect(centered!.windowBounds.origin.y).toBeGreaterThanOrEqual(primaryDisplay.visibleBounds.origin.y);
  expect(centered!.windowBounds.origin.x + centered!.windowBounds.size.width).toBeLessThanOrEqual(
    primaryDisplay.visibleBounds.origin.x + primaryDisplay.visibleBounds.size.width,
  );
  expect(centered!.windowBounds.origin.y + centered!.windowBounds.size.height).toBeLessThanOrEqual(
    primaryDisplay.visibleBounds.origin.y + primaryDisplay.visibleBounds.size.height,
  );

  const rightFallback = resolvePopoverWindowLayout({
    anchorBounds: null,
    displays: [primaryDisplay],
    size: MACOS_POPOVER_SIZE,
  });
  expect(rightFallback).not.toBeNull();
  expect(rightFallback!.cardOrigin).toEqual({ x: 1010, y: 31 });
  expect(rightFallback!.inset.right).toBe(10);
  expect(rightFallback!.windowBounds.origin.x + rightFallback!.windowBounds.size.width).toBeLessThanOrEqual(
    primaryDisplay.visibleBounds.origin.x + primaryDisplay.visibleBounds.size.width,
  );
  expect(rightFallback!.windowBounds.size.width - rightFallback!.inset.left - rightFallback!.inset.right).toBe(
    MACOS_POPOVER_SIZE.width,
  );

  const leftEdge = resolvePopoverWindowLayout({
    anchorBounds: { origin: { x: 0, y: 0 }, size: { width: 28, height: 24 } },
    displays: [primaryDisplay],
    size: MACOS_POPOVER_SIZE,
  });
  expect(leftEdge).not.toBeNull();
  expect(leftEdge!.cardOrigin.x).toBe(10);
  expect(leftEdge!.inset.left).toBe(10);
  expect(leftEdge!.windowBounds.origin.x).toBeGreaterThanOrEqual(primaryDisplay.visibleBounds.origin.x);

  const shortScreen = resolvePopoverWindowLayout({
    anchorBounds: { origin: { x: 900, y: 0 }, size: { width: 28, height: 24 } },
    displays: [shortDisplay],
    size: MACOS_POPOVER_SIZE,
  });
  expect(shortScreen).not.toBeNull();
  expect(shortScreen!.cardOrigin.y).toBe(31);
  expect(shortScreen!.inset.bottom).toBe(9);
  expect(shortScreen!.windowBounds.origin.y + shortScreen!.windowBounds.size.height).toBeLessThanOrEqual(
    shortDisplay.visibleBounds.origin.y + shortDisplay.visibleBounds.size.height,
  );
  expect(shortScreen!.windowBounds.size.height - shortScreen!.inset.top - shortScreen!.inset.bottom).toBe(
    MACOS_POPOVER_SIZE.height,
  );

  const secondaryLeftEdge = resolvePopoverWindowLayout({
    anchorBounds: { origin: { x: 1440, y: 0 }, size: { width: 28, height: 24 } },
    displays: [primaryDisplay, secondaryDisplay],
    size: MACOS_POPOVER_SIZE,
  });
  expect(secondaryLeftEdge).not.toBeNull();
  expect(secondaryLeftEdge!.windowBounds.origin.x).toBeGreaterThanOrEqual(
    secondaryDisplay.visibleBounds.origin.x,
  );
});

test("exports LIQUID_POPOVER_CURTAIN_CONFIG matching curtain unfold preset", () => {
  expect(LIQUID_POPOVER_CURTAIN_CONFIG).toEqual({
    unfoldDurationMs: 220,
    opacityDurationMs: 110,
    fromTranslateY: -6,
    fromShadowScaleY: 0.24,
    fromClipBottomPercent: 76,
    borderRadius: 12,
    shadow:
      "0 13px 16px -4px rgba(15, 23, 42, 0.15), 0 4px 6px -2px rgba(15, 23, 42, 0.08)",
  });
});

test("popover backdrop does not steal keyboard focus on Tab + Space/Enter", async () => {
  const app = await open("./src/TestPopoverCurtainEntry.tsx", POPOVER_CURTAIN_OPTS);
  await app.clock!.fastForward(300);

  expect(app.shows("id:popover-shell")).toBe(true);
  expect(app.shows("id:popover-dismissed-state")).toBe(false);

  await app.keyboard.press("Tab");
  await app.keyboard.press("Space");
  expect(app.shows("id:popover-shell")).toBe(true);
  expect(app.shows("id:popover-dismissed-state")).toBe(false);

  await app.keyboard.press("Enter");
  expect(app.shows("id:popover-shell")).toBe(true);
  expect(app.shows("id:popover-dismissed-state")).toBe(false);
});

test("pressing transparent popover backdrop margin dismisses the popover", async () => {
  const app = await open("./src/TestPopoverCurtainEntry.tsx", POPOVER_CURTAIN_OPTS);
  await app.clock!.fastForward(300);

  expect(app.shows("id:popover-shell")).toBe(true);
  await app.press("id:popover-backdrop", { position: { x: 4, y: 4 } });
  expect(app.shows("id:popover-dismissed-state")).toBe(true);
  expect(app.shows("id:popover-shell")).toBe(false);
});

test("popover curtain renders immediately at full opacity with reducedMotion", async () => {
  const app = await open("./src/TestPopoverCurtainEntry.tsx", {
    ...POPOVER_CURTAIN_OPTS,
    reducedMotion: true,
  });

  expect(app.shows("id:popover-shell")).toBe(true);
  expect(app.viewStyle("id:popover-shell")?.effectiveOpacity).toBe(1);
});

test("shouldIgnoreTrayClickAfterBlur suppresses immediate reopen right after blur close", () => {
  expect(shouldIgnoreTrayClickAfterBlur(null, 1000)).toBe(false);
  expect(shouldIgnoreTrayClickAfterBlur(1000, 1000)).toBe(true);
  expect(shouldIgnoreTrayClickAfterBlur(1000, 1259)).toBe(true);
  expect(shouldIgnoreTrayClickAfterBlur(1000, 1260)).toBe(false);
  expect(shouldIgnoreTrayClickAfterBlur(1000, 999)).toBe(false);
});

test("popover mode renders compact 420x560 layout without macOS traffic-light offset and preserves SyncPage draft across close/reopen", async () => {
  const app = await open("./src/TestPopoverEntry.tsx", POPOVER_OPTS);

  expect(app.shows("id:popover-shell")).toBe(true);
  const searchLayout = app.layout("id:app-search-group");
  const syncBtnLayout = app.layout("id:sync-settings-btn");
  const applyBtnLayout = app.layout("id:apply-recommended-btn");
  expect(searchLayout).not.toBeNull();
  expect(syncBtnLayout).not.toBeNull();
  expect(applyBtnLayout).not.toBeNull();
  // No 78px traffic-light offset in popover mode
  expect((searchLayout?.x ?? 999) < 30).toBe(true);
  // Header actions fit cleanly inside 420px width
  expect((applyBtnLayout?.x ?? 0) + (applyBtnLayout?.width ?? 0) <= 420).toBe(true);
  expect((syncBtnLayout?.x ?? 0) + (syncBtnLayout?.width ?? 0) <= (applyBtnLayout?.x ?? 0)).toBe(true);

  // Preserve search query across close/reopen
  await app.type("id:app-search-input", "Code");
  expect(app.shows("id:app-row-com.microsoft.VSCode")).toBe(true);
  expect(app.shows("id:app-row-com.tencent.xinWeChat")).toBe(false);

  await app.press("id:test-toggle-popover-mount");
  expect(app.shows("id:popover-closed-placeholder")).toBe(true);
  await app.press("id:test-toggle-popover-mount");
  expect(app.value("id:app-search-input")).toBe("Code");
  expect(app.shows("id:app-row-com.microsoft.VSCode")).toBe(true);

  // Open SyncPage, switch to WebDAV, type partial draft + secret, then simulate blur close & reopen
  await app.press("id:sync-settings-btn");
  expect(app.shows("id:sync-page")).toBe(true);
  await app.press("id:sync-backend-webdav");
  await app.type("id:sync-webdav-url", "https://dav.draft.example/dav/");
  await app.type("id:sync-webdav-username", "alice");
  await app.type("id:sync-webdav-secret", "draft-secret-token");

  await app.press("id:test-toggle-popover-mount");
  expect(app.shows("id:popover-closed-placeholder")).toBe(true);
  await app.press("id:test-toggle-popover-mount");

  // Draft state & active SyncPage survive close/reopen
  expect(app.shows("id:sync-page")).toBe(true);
  expect(app.shows("id:sync-webdav-url")).toBe(true);
  expect(app.value("id:sync-webdav-url")).toBe("https://dav.draft.example/dav/");
  expect(app.value("id:sync-webdav-username")).toBe("alice");
  expect(app.value("id:sync-webdav-secret")).toBe("draft-secret-token");

  // Explicit Cancel discards the unsaved draft and returns to app list
  await app.press("id:sync-cancel-btn");
  expect(app.shows("id:sync-page")).toBe(false);
  expect(app.shows("id:app-search-input")).toBe(true);

  await app.press("id:sync-settings-btn");
  expect(app.shows("id:sync-page")).toBe(true);
  expect(app.shows("id:sync-github-repo")).toBe(true);
  expect(app.shows("id:sync-webdav-url")).toBe(false);
});

test("popover permission gate preserves relaunch button across unmount/remount and resets after unlock", async () => {
  const app = await open("./src/TestPopoverGateEntry.tsx", POPOVER_OPTS);

  expect(app.shows("id:permission-gate")).toBe(true);
  expect(app.shows("id:relaunch-app-btn")).toBe(false);

  await app.press("id:allow-accessibility-btn");
  expect(app.shows("id:permission-granted-accessibility")).toBe(true);
  expect(app.shows("id:relaunch-app-btn")).toBe(false);

  await app.press("id:allow-input-monitoring-btn");
  expect(app.shows("id:permission-gate")).toBe(true);
  expect(app.shows("id:relaunch-app-btn")).toBe(true);

  await app.press("id:test-toggle-popover-mount");
  expect(app.shows("id:popover-closed-placeholder")).toBe(true);
  await app.press("id:test-toggle-popover-mount");
  expect(app.shows("id:permission-gate")).toBe(true);
  expect(app.shows("id:relaunch-app-btn")).toBe(true);

  await app.press("id:test-grant-input-monitoring");
  expect(app.shows("id:permission-gate")).toBe(false);
  expect(app.shows("id:app-search-input")).toBe(true);
  expect(app.shows("text:VS Code")).toBe(true);

  await app.press("id:test-revoke-input-monitoring");
  expect(app.shows("id:permission-gate")).toBe(true);
  expect(app.shows("id:relaunch-app-btn")).toBe(false);
});

test("popover mode reopens sync-form directly after disabling sync and exiting via back, and cancel exits sync-page", async () => {
  const app = await open("./src/TestPopoverEntry.tsx", POPOVER_OPTS);

  await app.press("id:sync-settings-btn");
  expect(app.shows("id:sync-form")).toBe(true);
  await app.type("id:sync-github-repo", "owner/repo");
  await app.type("id:sync-github-secret", "github-token");
  await app.press("id:sync-save-btn");
  expect(app.shows("id:sync-summary")).toBe(true);

  await app.press("id:sync-edit-btn");
  expect(app.shows("id:sync-form")).toBe(true);
  await app.press("id:sync-disable-btn");
  expect(app.shows("id:sync-summary")).toBe(true);

  await app.press("id:sync-back-btn");
  expect(app.shows("id:sync-page")).toBe(false);
  expect(app.shows("id:app-search-input")).toBe(true);

  await app.press("id:sync-settings-btn");
  expect(app.shows("id:sync-page")).toBe(true);
  expect(app.shows("id:sync-form")).toBe(true);
  expect(app.shows("id:sync-summary")).toBe(false);
  expect(app.value("id:sync-github-repo")).toBe("owner/repo");
  expect(app.value("id:sync-github-secret")).toBe("");

  await app.press("id:sync-cancel-btn");
  expect(app.shows("id:sync-page")).toBe(false);
  expect(app.shows("id:app-search-input")).toBe(true);
});

test("renders animated Spinner in titlebar sync button while saving enters syncing state", async () => {
  const app = await open("./src/TestPopoverEntry.tsx", POPOVER_OPTS);

  expect(app.shows("id:sync-settings-btn")).toBe(true);
  expect(app.shows("id:sync-settings-spinner")).toBe(false);
  expect(app.shows("id:sync-settings-icon")).toBe(true);

  await app.press("id:test-toggle-syncing");
  await app.press("id:sync-settings-btn");
  expect(app.shows("id:sync-form")).toBe(true);

  await app.type("id:sync-github-repo", "owner/repo");
  await app.type("id:sync-github-secret", "github-token");
  await app.press("id:sync-save-btn");

  expect(app.shows("id:sync-summary")).toBe(true);
  expect(app.shows("text:自动同步中…")).toBe(true);
  expect(app.shows("id:sync-settings-spinner")).toBe(true);
  expect(app.shows("id:sync-settings-icon")).toBe(false);
  expect(app.accessibility("id:sync-settings-spinner")?.role).toBe("progressbar");
  expect(app.accessibility("id:sync-settings-btn")?.label).toBe("Cross-device sync");

  const btnLayout = app.layout("id:sync-settings-btn");
  const spinnerLayout = app.layout("id:sync-settings-spinner");
  expect(btnLayout).not.toBeNull();
  expect(spinnerLayout).not.toBeNull();
  expect(Math.abs(spinnerLayout!.width - 16)).toBeLessThan(1);
  expect(Math.abs(spinnerLayout!.height - 16)).toBeLessThan(1);
  expect(
    Math.abs(
      spinnerLayout!.x +
        spinnerLayout!.width / 2 -
        (btnLayout!.x + btnLayout!.width / 2),
    ),
  ).toBeLessThan(1.5);
  expect(
    Math.abs(
      spinnerLayout!.y +
        spinnerLayout!.height / 2 -
        (btnLayout!.y + btnLayout!.height / 2),
    ),
  ).toBeLessThan(1.5);

  await app.press("id:test-toggle-syncing");
  expect(app.shows("id:sync-settings-spinner")).toBe(false);
  expect(app.shows("id:sync-settings-icon")).toBe(true);
  expect(app.shows("text:自动同步中…")).toBe(false);

  await app.press("id:sync-settings-btn");
  expect(app.shows("id:sync-page")).toBe(false);
});

test("resetSyncDraftState clears all 4 backend drafts and secrets, and leaving SyncPage via back or toggle clears unsaved state", async () => {
  const draft = createSyncDraftState();
  draft.initialized = true;
  draft.formOpen.set(false);
  draft.openedFromSummary.set(true);
  draft.selectedBackend.set("azure");
  draft.localError.set("invalid");
  draft.webdavUrl.set("https://dav.example.com");
  draft.webdavUsername.set("alice");
  draft.webdavFolder.set("dav-dir");
  draft.webdavSecret.set("dav-secret");
  draft.s3Endpoint.set("https://s3.example.com");
  draft.s3Bucket.set("bucket");
  draft.s3Region.set("auto");
  draft.s3AccessKey.set("AKIA");
  draft.s3Folder.set("s3-dir");
  draft.s3Secret.set("s3-secret");
  draft.githubRepo.set("owner/repo");
  draft.githubBranch.set("main");
  draft.githubFolder.set("gh-dir");
  draft.githubSecret.set("gh-secret");
  draft.azureUrl.set("https://acct.blob.core.windows.net/container");
  draft.azureFolder.set("az-dir");
  draft.azureSecret.set("az-secret");

  resetSyncDraftState(draft);

  expect(draft.initialized).toBe(false);
  expect(draft.formOpen()).toBe(true);
  expect(draft.openedFromSummary()).toBe(false);
  expect(draft.selectedBackend()).toBe("github");
  expect(draft.localError()).toBeNull();
  expect(draft.webdavUrl()).toBe("");
  expect(draft.webdavUsername()).toBe("");
  expect(draft.webdavFolder()).toBe("");
  expect(draft.webdavSecret()).toBe("");
  expect(draft.s3Endpoint()).toBe("");
  expect(draft.s3Bucket()).toBe("");
  expect(draft.s3Region()).toBe("");
  expect(draft.s3AccessKey()).toBe("");
  expect(draft.s3Folder()).toBe("");
  expect(draft.s3Secret()).toBe("");
  expect(draft.githubRepo()).toBe("");
  expect(draft.githubBranch()).toBe("");
  expect(draft.githubFolder()).toBe("");
  expect(draft.githubSecret()).toBe("");
  expect(draft.azureUrl()).toBe("");
  expect(draft.azureFolder()).toBe("");
  expect(draft.azureSecret()).toBe("");

  const app = await open("./src/TestPopoverEntry.tsx", POPOVER_OPTS);

  await app.press("id:sync-settings-btn");
  await app.press("id:sync-backend-webdav");
  await app.type("id:sync-webdav-url", "https://dav.unsaved.example/dav/");
  await app.type("id:sync-webdav-username", "bob");
  await app.type("id:sync-webdav-folder", "notes");
  await app.type("id:sync-webdav-secret", "plain-webdav-secret");
  await app.press("id:sync-backend-s3");
  await app.type("id:sync-s3-endpoint", "https://s3.unsaved.example");
  await app.type("id:sync-s3-secret", "plain-s3-secret");

  await app.press("id:sync-back-btn");
  expect(app.shows("id:sync-page")).toBe(false);

  await app.press("id:sync-settings-btn");
  expect(app.shows("id:sync-github-repo")).toBe(true);
  expect(app.value("id:sync-github-repo")).toBe("");
  expect(app.value("id:sync-github-secret")).toBe("");
  await app.press("id:sync-backend-webdav");
  expect(app.value("id:sync-webdav-url")).toBe("");
  expect(app.value("id:sync-webdav-username")).toBe("");
  expect(app.value("id:sync-webdav-folder")).toBe("");
  expect(app.value("id:sync-webdav-secret")).toBe("");
  await app.press("id:sync-backend-s3");
  expect(app.value("id:sync-s3-endpoint")).toBe("");
  expect(app.value("id:sync-s3-secret")).toBe("");

  await app.press("id:sync-backend-azure");
  await app.type("id:sync-azure-url", "https://acct.blob.core.windows.net/c");
  await app.type("id:sync-azure-folder", "team");
  await app.type("id:sync-azure-secret", "plain-azure-sas");
  await app.press("id:sync-backend-github");
  await app.type("id:sync-github-repo", "unsaved/repo");
  await app.type("id:sync-github-secret", "plain-gh-secret");

  await app.press("id:sync-settings-btn");
  expect(app.shows("id:sync-page")).toBe(false);

  await app.press("id:sync-settings-btn");
  expect(app.shows("id:sync-github-repo")).toBe(true);
  expect(app.value("id:sync-github-repo")).toBe("");
  expect(app.value("id:sync-github-secret")).toBe("");
  await app.press("id:sync-backend-azure");
  expect(app.value("id:sync-azure-url")).toBe("");
  expect(app.value("id:sync-azure-folder")).toBe("");
  expect(app.value("id:sync-azure-secret")).toBe("");
});

test("non-macOS SwitchInputView without uiState starts fresh across unmount/remount", async () => {
  const app = await open("./src/TestPopoverGateEntry.tsx", {
    platform: "windows",
    width: 500,
    height: 640,
  });

  await app.press("id:allow-accessibility-btn");
  await app.press("id:test-grant-input-monitoring");
  await app.press("id:test-toggle-stateless-mode");

  await app.type("id:app-search-input", "Code");
  expect(app.shows("id:app-row-com.microsoft.VSCode")).toBe(true);
  expect(app.shows("id:app-row-com.tencent.xinWeChat")).toBe(false);

  await app.press("id:sync-settings-btn");
  expect(app.shows("id:sync-page")).toBe(true);
  await app.press("id:sync-backend-webdav");
  await app.type("id:sync-webdav-url", "https://dav.win.example/dav/");
  await app.type("id:sync-webdav-secret", "win-secret");

  await app.press("id:test-toggle-popover-mount");
  expect(app.shows("id:popover-closed-placeholder")).toBe(true);
  await app.press("id:test-toggle-popover-mount");

  expect(app.shows("id:sync-page")).toBe(false);
  expect(app.shows("id:app-search-input")).toBe(true);
  expect(app.value("id:app-search-input")).toBe("");
  expect(app.shows("id:app-row-com.tencent.xinWeChat")).toBe(true);

  await app.press("id:sync-settings-btn");
  expect(app.shows("id:sync-form")).toBe(true);
  expect(app.shows("id:sync-github-repo")).toBe(true);
  await app.press("id:sync-backend-webdav");
  expect(app.value("id:sync-webdav-url")).toBe("");
  expect(app.value("id:sync-webdav-secret")).toBe("");
});

test("permission polling selects intervals across modes and detects runtime macOS permission revocation without revision change", () => {
  expect(getPermissionPollIntervalMs(true, true)).toBe(PERMISSION_POLL_GATED_MS);
  expect(getPermissionPollIntervalMs(false, true)).toBe(PERMISSION_POLL_GATED_MS);
  expect(getPermissionPollIntervalMs(true, false)).toBe(PERMISSION_POLL_BACKGROUND_MS);
  expect(getPermissionPollIntervalMs(false, false)).toBeNull();

  const unlocked = makeGateSnapshot(7, true, true);
  expect(hasPermissionChanged(unlocked.permission, unlocked.permission)).toBe(false);
  expect(
    hasPermissionChanged(unlocked.permission, {
      ...unlocked.permission,
      input_monitoring_granted: false,
    }),
  ).toBe(true);
  expect(
    hasPermissionChanged(unlocked.permission, {
      ...unlocked.permission,
      accessibility_granted: false,
    }),
  ).toBe(true);
  expect(
    hasPermissionChanged(unlocked.permission, {
      ...unlocked.permission,
      supported: false,
    }),
  ).toBe(true);

  let current = unlocked;
  let nextPermissionSnapshot = makeGateSnapshot(7, true, true);
  let refreshCalls = 0;

  const applySnapshot = createGateAwareSnapshotSetter(
    {
      refresh() {
        refreshCalls += 1;
        return makeGateSnapshot(8, true, true);
      },
    },
    {
      set(next: AppSnapshot) {
        current = next;
      },
    },
    () => needsPermissionGate(current.permission),
  );

  const controller = {
    refreshPermissions() {
      return nextPermissionSnapshot;
    },
  };

  expect(pollPermissionSnapshot(controller, () => current, applySnapshot)).toBe(false);
  expect(needsPermissionGate(current.permission)).toBe(false);

  nextPermissionSnapshot = makeGateSnapshot(7, false, true);
  expect(pollPermissionSnapshot(controller, () => current, applySnapshot)).toBe(true);
  expect(current.revision).toBe(7);
  expect(needsPermissionGate(current.permission)).toBe(true);
  expect(getPermissionPollIntervalMs(true, needsPermissionGate(current.permission))).toBe(
    PERMISSION_POLL_GATED_MS,
  );
  expect(refreshCalls).toBe(0);

  nextPermissionSnapshot = makeGateSnapshot(7, true, true);
  expect(pollPermissionSnapshot(controller, () => current, applySnapshot)).toBe(true);
  expect(refreshCalls).toBe(1);
  expect(current.revision).toBe(8);
  expect(needsPermissionGate(current.permission)).toBe(false);
  expect(getPermissionPollIntervalMs(true, needsPermissionGate(current.permission))).toBe(
    PERMISSION_POLL_BACKGROUND_MS,
  );
});

function makeSiteRow(
  id: string,
  name: string,
  overrides: Partial<AppRowSnapshot> = {},
): AppRowSnapshot {
  return {
    id,
    name,
    kind: "site",
    icon_uri: null,
    configured_input_id: null,
    recommended_input_id: null,
    recommended_count: 0,
    use_count: 0,
    total_samples: 0,
    last_seen_ms: 0,
    is_active: false,
    is_running: true,
    ...overrides,
  };
}

test("filters site rows out of apps list and resolves parent-domain inheritance", () => {
  const appRow: AppRowSnapshot = {
    id: "com.microsoft.VSCode",
    name: "VS Code",
    kind: "app",
    icon_uri: null,
    configured_input_id: "com.apple.keylayout.ABC",
    recommended_input_id: null,
    recommended_count: 0,
    use_count: 5,
    total_samples: 5,
    last_seen_ms: 100,
    is_active: false,
    is_running: true,
  };
  const legacyAppRow: AppRowSnapshot = {
    ...appRow,
    id: "com.apple.Terminal",
    name: "Terminal",
    kind: undefined,
  };
  const githubRoot = makeSiteRow("site:github.com", "github.com", {
    configured_input_id: "com.apple.keylayout.ABC",
  });
  const githubDocs = makeSiteRow("site:docs.github.com", "docs.github.com");
  const unconfiguredParent = makeSiteRow("site:example.org", "example.org");
  const mixedRows = [appRow, githubRoot, legacyAppRow, githubDocs, unconfiguredParent];

  expect(filterAppRows(mixedRows).map((row) => row.id)).toEqual([
    "com.microsoft.VSCode",
    "com.apple.Terminal",
  ]);
  expect(filterSiteRows(mixedRows).map((row) => row.id)).toEqual([
    "site:github.com",
    "site:docs.github.com",
    "site:example.org",
  ]);

  const siteRows = filterSiteRows(mixedRows);
  expect(resolveInheritedParentDomain("docs.github.com", siteRows)).toBe("github.com");
  expect(resolveInheritedParentDomain("api.docs.github.com", siteRows)).toBe("github.com");
  expect(resolveInheritedParentDomain("github.com", siteRows)).toBeNull();
  expect(resolveInheritedParentDomain("sub.example.org", siteRows)).toBeNull();
  expect(resolveInheritedParentDomain("unknown.dev", siteRows)).toBeNull();
});

test("computes current-site strip visibility, pinned visible site rows, and sites toggle routing", () => {
  const disconnected: BrowserExtensionStatus = {
    connected: false,
    connected_browsers: [],
    active_site_host: "docs.github.com",
    active_browser_app_id: null,
    active_browser_name: null,
    extension_dir: null,
  };
  const connected: BrowserExtensionStatus = {
    connected: true,
    connected_browsers: ["chrome"],
    active_site_host: "sub.github.com",
    active_browser_app_id: "com.google.Chrome",
    active_browser_name: "Google Chrome",
    extension_dir: "/tmp/ext",
  };
  const connectedNoHost: BrowserExtensionStatus = {
    ...connected,
    active_site_host: null,
  };

  expect(shouldShowCurrentSiteStrip(undefined, "")).toBe(false);
  expect(shouldShowCurrentSiteStrip(disconnected, "")).toBe(false);
  expect(shouldShowCurrentSiteStrip(connectedNoHost, "")).toBe(false);
  expect(shouldShowCurrentSiteStrip(connected, "git")).toBe(false);
  expect(shouldShowCurrentSiteStrip(connected, "")).toBe(true);

  expect(resolveSitesToggleTarget("apps", disconnected, false)).toBe("open-extension-store");
  expect(resolveSitesToggleTarget("apps", disconnected, true)).toBe("sites");
  expect(resolveSitesToggleTarget("apps", undefined, false)).toBe("open-extension-store");
  expect(resolveSitesToggleTarget("apps", undefined, true)).toBe("sites");
  expect(resolveSitesToggleTarget("apps", connected, false)).toBe("sites");
  expect(resolveSitesToggleTarget("sites", connected, false)).toBe("apps");
  expect(resolveSitesToggleTarget("sites", connected, true)).toBe("apps");
  expect(resolveSitesToggleTarget("sites", disconnected, false)).toBe("apps");
  expect(resolveSitesToggleTarget("sites", disconnected, true)).toBe("apps");

  const rows: AppRowSnapshot[] = [
    makeSiteRow("site:notion.so", "notion.so", {
      configured_input_id: "com.apple.inputmethod.SCIM.ITABC",
    }),
    makeSiteRow("site:github.com", "github.com", {
      configured_input_id: "com.apple.keylayout.ABC",
    }),
    makeSiteRow("site:docs.github.com", "docs.github.com"),
  ];

  const synthesized = getCurrentSiteDisplay(rows, connected);
  expect(synthesized).not.toBeNull();
  expect(synthesized?.id).toBe("site:sub.github.com");
  expect(synthesized?.is_active).toBe(true);
  expect(synthesized?.inherited_from).toBe("github.com");

  const pinned = buildVisibleSiteRows(rows, connected, "", [
    "site:docs.github.com",
    "site:notion.so",
    "site:github.com",
  ]);
  expect(pinned.map((row) => row.id)).toEqual([
    "site:sub.github.com",
    "site:docs.github.com",
    "site:notion.so",
    "site:github.com",
  ]);
  expect(pinned[0]?.inherited_from).toBe("github.com");
  expect(pinned[1]?.inherited_from).toBe("github.com");

  const searched = buildVisibleSiteRows(rows, connected, "notion");
  expect(searched.map((row) => row.id)).toEqual(["site:notion.so"]);

  const existingActive = buildVisibleSiteRows(rows, {
    ...connected,
    active_site_host: "github.com",
  }, "");
  expect(existingActive.map((row) => row.id)).toEqual([
    "site:github.com",
    "site:notion.so",
    "site:docs.github.com",
  ]);
  expect(existingActive[0]?.is_active).toBe(true);

  const connectedWithIcon: BrowserExtensionStatus = {
    ...connected,
    active_site_icon_uri: "file:///tmp/sub-github.png",
  };
  expect(getCurrentSiteDisplay(rows, connectedWithIcon)?.icon_uri).toBe(
    "file:///tmp/sub-github.png",
  );
  const visibleWithIcon = buildVisibleSiteRows(rows, connectedWithIcon, "");
  expect(visibleWithIcon[0]?.id).toBe("site:sub.github.com");
  expect(visibleWithIcon[0]?.icon_uri).toBe("file:///tmp/sub-github.png");
});

test("opens extension store directly when disconnected and stays on apps view", async () => {
  const app = await open("./src/TestPopoverEntry.tsx", POPOVER_OPTS);

  expect(app.shows("id:sites-toggle-btn")).toBe(true);
  expect(app.accessibility("id:sites-toggle-btn")?.label).toBe("Website input rules");
  expect(app.shows("id:current-site-strip")).toBe(false);
  expect(app.texts()).toContain("install-opens:0");
  expectNoRemovedOrRecommendationWording(app);

  const sitesLayout = app.layout("id:sites-toggle-btn");
  const syncLayout = app.layout("id:sync-settings-btn");
  expect(sitesLayout).not.toBeNull();
  expect(syncLayout).not.toBeNull();
  expect(sitesLayout!.x + sitesLayout!.width).toBeLessThanOrEqual(syncLayout!.x + 0.5);

  await app.press("id:sites-toggle-btn");
  expect(app.shows("id:site-onboarding-view")).toBe(false);
  expect(app.shows("id:sites-back-btn")).toBe(false);
  expect(app.shows("id:sites-view")).toBe(false);
  expect(app.shows("id:app-search-input")).toBe(true);
  expect(app.shows("id:apply-recommended-btn")).toBe(true);
  expect(app.shows("id:app-row-com.microsoft.VSCode")).toBe(true);
  expect(app.texts()).toContain("install-opens:1");

  await app.press("id:sync-settings-btn");
  expect(app.shows("id:sync-page")).toBe(true);
  await app.press("id:sites-toggle-btn");
  expect(app.shows("id:sync-page")).toBe(false);
  expect(app.shows("id:site-onboarding-view")).toBe(false);
  expect(app.shows("id:sites-view")).toBe(false);
  expect(app.shows("id:app-search-input")).toBe(true);
  expect(app.shows("id:apply-recommended-btn")).toBe(true);
  expect(app.shows("id:app-row-com.microsoft.VSCode")).toBe(true);
  expect(app.texts()).toContain("install-opens:2");
});

test("long site hostname truncates cleanly without overlapping input source tiles", async () => {
  const app = await open("./src/TestPopoverEntry.tsx", POPOVER_OPTS);
  await app.press("id:test-seed-long-site");
  expect(app.shows("id:current-site-strip")).toBe(true);
  expect(app.shows("id:current-site-active-dot")).toBe(true);
  expect(app.texts()).not.toContain("Current");
  await app.press("id:sites-toggle-btn");

  const rowId = "site:budapest-publish.frontend-cloud.corp.example.com";
  expect(app.shows(`id:site-row-${rowId}`)).toBe(true);

  const nameLayout = app.layout(`id:site-name-${rowId}`);
  const firstTileLayout = app.layout(
    `id:input-tile-${rowId}-com.apple.keylayout.ABC`,
  );
  expect(nameLayout).not.toBeNull();
  expect(firstTileLayout).not.toBeNull();
  expect(nameLayout!.x + nameLayout!.width).toBeLessThanOrEqual(
    firstTileLayout!.x + 0.5,
  );
});

test("opens sites view when disconnected if saved site rules exist", async () => {
  const app = await open("./src/TestPopoverEntry.tsx", POPOVER_OPTS);
  await app.press("id:test-seed-disconnected-site");
  expect(app.texts()).toContain("install-opens:0");

  await app.press("id:sites-toggle-btn");
  expect(app.shows("id:sites-view")).toBe(true);
  expect(app.shows("id:sites-disconnected-strip")).toBe(true);
  expect(app.shows("id:sites-install-extension-btn")).toBe(true);
  expect(app.shows("id:site-row-site:notion.so")).toBe(true);
  expect(app.texts()).toContain("install-opens:0");

  await app.press("id:sites-install-extension-btn");
  expect(app.texts()).toContain("install-opens:1");

  await app.press("id:sites-toggle-btn");
  expect(app.shows("id:sites-view")).toBe(false);
  expect(app.shows("id:app-row-com.microsoft.VSCode")).toBe(true);
});

test("exports liquid glass spring and transition presets", () => {
  expect(LIQUID_SPRINGS.hoverX).toEqual({ stiffness: 289, damping: 14.3, mass: 1 });
  expect(LIQUID_SPRINGS.hoverY).toEqual({ stiffness: 144, damping: 8.2, mass: 1 });
  expect(LIQUID_SPRINGS.lensMove).toEqual({ stiffness: 380, damping: 28, mass: 1 });
  expect(LIQUID_SPRINGS.lensSwellX).toEqual({ stiffness: 340, damping: 22, mass: 1 });
  expect(LIQUID_SPRINGS.lensSwellY).toEqual({ stiffness: 240, damping: 18, mass: 1 });
  expect(LIQUID_SPRINGS.pop).toEqual({ stiffness: 380, damping: 24, mass: 1 });

  expect(LIQUID_TRANSITION_CONFIG.defaultDurationMs).toBeGreaterThan(0);
  expect("exitShiftPx" in LIQUID_TRANSITION_CONFIG).toBe(false);
  expect("enterShiftPx" in LIQUID_TRANSITION_CONFIG).toBe(false);
  expect(LIQUID_OPTICAL_TRANSITION_SHADER).not.toContain("struct Uniforms");
  expect(LIQUID_OPTICAL_TRANSITION_SHADER).not.toContain("uniforms.direction");
  expect(LIQUID_OPTICAL_TRANSITION_SHADER).toContain("fn premul(");
  expect(LIQUID_OPTICAL_TRANSITION_SHADER).toContain("fn unpremul(");
  expect(LIQUID_OPTICAL_TRANSITION_SHADER).toContain("fn shade(uv: vec2f) -> vec4f");
  expect(LIQUID_OPTICAL_TRANSITION_SHADER).toContain("sample_from(");
  expect(LIQUID_OPTICAL_TRANSITION_SHADER).toContain("sample_to(");
});

test("createLiquidHoverPress exposes matching scale and transform ops and reset", () => {
  const hoverPress = createLiquidHoverPress({ hoverScale: () => 1.05 });
  expect(hoverPress.style.scale).toEqual([1, 1]);
  expect(Array.isArray(hoverPress.style.transform)).toBe(true);
  expect((hoverPress.style.transform as unknown[]).length).toBe(2);
  expect(typeof hoverPress.reset).toBe("function");
  expect(() => {
    hoverPress.onMouseEnter();
    hoverPress.reset(true);
    hoverPress.onMouseLeave();
  }).not.toThrow();
});

test("keeps LiquidPopIn controls mounted when query or pending apply count stays positive", async () => {
  const app = await open("./src/TestEntry.tsx", {
    ...DESKTOP_OPTS,
    clock: {},
  });
  await app.clock!.fastForward(300);

  expect(app.texts()).toContain("Apply (2)");
  expect(app.viewStyle("id:apply-recommended-btn")?.effectiveOpacity).toBe(1);
  const applyCountsBefore = app.workCounts();

  await app.press("id:input-tile-com.tencent.xinWeChat-com.apple.inputmethod.SCIM.ITABC");
  const applyCountsAfter = app.workCounts();

  expect(app.shows("id:apply-recommended-btn")).toBe(true);
  expect(app.texts()).toContain("Apply (1)");
  expect(app.viewStyle("id:apply-recommended-btn")?.effectiveOpacity).toBe(1);
  expect(applyCountsAfter.mountItems - applyCountsBefore.mountItems).toBeLessThan(80);
  expect(applyCountsAfter.ops - applyCountsBefore.ops).toBeLessThan(115);

  await app.type("id:app-search-input", "v");
  await app.clock!.fastForward(300);
  expect(app.shows("id:clear-search-btn")).toBe(true);
  expect(app.viewStyle("id:clear-search-btn")?.effectiveOpacity).toBe(1);
  const searchCountsBefore = app.workCounts();

  await app.type("id:app-search-input", "s");
  const searchCountsAfter = app.workCounts();

  expect(app.shows("id:clear-search-btn")).toBe(true);
  expect(app.viewStyle("id:clear-search-btn")?.effectiveOpacity).toBe(1);
  expect(searchCountsAfter.mountItems - searchCountsBefore.mountItems).toBe(0);
});

test("preserves LiquidSegmentedControl buttons across unrelated snapshot updates", async () => {
  const app = await open("./src/TestPopoverEntry.tsx", {
    ...POPOVER_OPTS,
    clock: {},
  });
  await app.press("id:sync-settings-btn");
  await app.clock!.fastForward(300);
  expect(app.shows("id:sync-backend-segmented")).toBe(true);
  await app.hover("id:sync-backend-webdav");

  const countsBefore = app.workCounts();
  await app.press("id:test-toggle-syncing");
  const countsAfter = app.workCounts();

  expect(app.shows("id:sync-backend-webdav")).toBe(true);
  expect(app.shows("id:sync-backend-s3")).toBe(true);
  expect(app.shows("id:sync-backend-github")).toBe(true);
  expect(app.shows("id:sync-backend-azure")).toBe(true);
  expect(countsAfter.ops - countsBefore.ops).toBeLessThan(40);
});

test("unlocks LiquidButton reactively and handles rapid transitions and backend switches without error", async () => {
  const gateApp = await open("./src/TestGateEntry.tsx", {
    ...DESKTOP_OPTS,
    clock: {},
  });
  expect(gateApp.enabled("id:allow-input-monitoring-btn")).toBe(false);
  await gateApp.press("id:allow-accessibility-btn");
  expect(gateApp.enabled("id:allow-input-monitoring-btn")).toBe(true);
  await gateApp.dragAndHold("id:allow-input-monitoring-btn", { x: 0, y: 0 }, { hold: 0 });
  await gateApp.drop();

  const popoverApp = await open("./src/TestPopoverEntry.tsx", {
    ...POPOVER_OPTS,
    clock: {},
  });
  await popoverApp.press("id:test-seed-disconnected-site");
  await popoverApp.press("id:sites-toggle-btn");
  await popoverApp.clock!.runFor(80);
  await popoverApp.press("id:sites-toggle-btn");
  await popoverApp.clock!.fastForward(300);
  expect(popoverApp.shows("id:sites-view")).toBe(false);
  expect(popoverApp.shows("id:app-search-input")).toBe(true);

  await popoverApp.press("id:sync-settings-btn");
  await popoverApp.clock!.runFor(80);
  await popoverApp.press("id:sync-back-btn");
  await popoverApp.clock!.fastForward(300);
  expect(popoverApp.shows("id:sync-page")).toBe(false);
  expect(popoverApp.shows("id:app-search-input")).toBe(true);

  await popoverApp.press("id:sync-settings-btn");
  await popoverApp.clock!.fastForward(300);
  await popoverApp.press("id:sync-backend-webdav");
  await popoverApp.press("id:sync-save-btn");
  expect(popoverApp.shows("id:sync-error-banner")).toBe(true);

  await popoverApp.press("id:sync-backend-github");
  expect(popoverApp.shows("id:sync-error-banner")).toBe(false);
  expect(popoverApp.shows("id:sync-github-repo")).toBe(true);
  expect(popoverApp.shows("id:sync-webdav-url")).toBe(false);
});

test("preserves interactive controls across liquid transitions, segmented switches, and validation shake", async () => {
  const app = await open("./src/TestEntry.tsx", DESKTOP_OPTS);

  expect(app.shows("id:app-search-input")).toBe(true);
  expect(app.accessibility("id:sync-settings-btn")?.label).toBe("Cross-device sync");

  await app.press("id:sync-settings-btn");
  expect(app.shows("id:sync-page")).toBe(true);
  expect(app.shows("id:sync-backend-segmented")).toBe(true);
  expect(app.accessibility("id:sync-back-btn")?.label).toBe("返回");

  await app.press("id:sync-backend-webdav");
  expect(app.shows("id:sync-webdav-url")).toBe(true);
  await app.press("id:sync-save-btn");
  expect(app.shows("id:sync-error-banner")).toBe(true);
  expect(app.shows("id:sync-form")).toBe(true);

  await app.press("id:sync-backend-github");
  expect(app.shows("id:sync-github-repo")).toBe(true);
  expect(app.shows("id:sync-error-banner")).toBe(false);

  await app.press("id:sync-back-btn");
  expect(app.shows("id:sync-page")).toBe(false);
  expect(app.shows("id:app-search-input")).toBe(true);
  expect(app.shows("id:app-row-com.microsoft.VSCode")).toBe(true);
});
