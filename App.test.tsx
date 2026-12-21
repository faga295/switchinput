import { expect, open, test, type AccessibilityNode, type App } from "nsh/test";

const DESKTOP_OPTS = { platform: "macos" as const, width: 460, height: 640 };
const SHORT_WINDOW_OPTS = { platform: "macos" as const, width: 460, height: 300 };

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
