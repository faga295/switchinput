import { signal, type Bounds, type Point, type Signal, type Size } from "nsh";
import type { Display } from "nsh/desktop";
import type {
  AppRowSnapshot,
  BrowserExtensionStatus,
  SyncBackendKind,
} from "./types";

export const MACOS_POPOVER_SIZE: Size = { width: 420, height: 560 };
export const POPOVER_GAP = 6;
export const POPOVER_SCREEN_MARGIN = 10;

export interface PopoverShadowInset {
  top: number;
  right: number;
  bottom: number;
  left: number;
}

export const POPOVER_SHADOW_INSET = {
  top: POPOVER_GAP,
  right: 28,
  bottom: 40,
  left: 28,
} as const;
export const MACOS_POPOVER_WINDOW_SIZE: Size = {
  width:
    MACOS_POPOVER_SIZE.width +
    POPOVER_SHADOW_INSET.left +
    POPOVER_SHADOW_INSET.right,
  height:
    MACOS_POPOVER_SIZE.height +
    POPOVER_SHADOW_INSET.top +
    POPOVER_SHADOW_INSET.bottom,
};
export const BLUR_TOGGLE_SUPPRESS_MS = 260;

export const GLOBE_ICON_URI =
  "data:image/svg+xml;utf8,%3Csvg%20xmlns='http://www.w3.org/2000/svg'%20viewBox='0%200%2024%2024'%20fill='none'%20stroke='%23171717'%20stroke-width='1.75'%20stroke-linecap='round'%20stroke-linejoin='round'%3E%3Ccircle%20cx='12'%20cy='12'%20r='9'/%3E%3Cpath%20d='M3.6%209h16.8M3.6%2015h16.8'/%3E%3Cpath%20d='M12%203a13.5%2013.5%200%200%201%200%2018a13.5%2013.5%200%200%201%200-18Z'/%3E%3C/svg%3E";

export const CLOUD_ICON_URI =
  "data:image/svg+xml;utf8,%3Csvg%20xmlns='http://www.w3.org/2000/svg'%20viewBox='0%200%2024%2024'%20fill='none'%20stroke='%23171717'%20stroke-width='1.75'%20stroke-linecap='round'%20stroke-linejoin='round'%3E%3Cpath%20d='M17.5%2019H9a7%207%200%201%201%206.71-9h1.79a4.5%204.5%200%201%201%200%209Z'/%3E%3C/svg%3E";

export type MainViewMode = "apps" | "sites";
export type SitesToggleAction = "apps" | "sites" | "open-extension-store";

export function normalizeSiteHost(host: string): string {
  return host.trim().toLowerCase().replace(/\.+$/, "");
}

export function filterAppRows(rows: readonly AppRowSnapshot[]): AppRowSnapshot[] {
  return rows.filter((row) => row.kind !== "site");
}

export function filterSiteRows(rows: readonly AppRowSnapshot[]): AppRowSnapshot[] {
  return rows.filter((row) => row.kind === "site");
}

export function resolveInheritedParentDomain(
  host: string,
  siteRows: readonly AppRowSnapshot[],
): string | null {
  const normalizedHost = normalizeSiteHost(host);
  const parts = normalizedHost.split(".").filter(Boolean);
  if (parts.length <= 2) return null;

  const configuredByHost = new Map<string, string>();
  for (const row of siteRows) {
    if (!row.configured_input_id) continue;
    configuredByHost.set(normalizeSiteHost(row.name), row.name);
  }

  for (let start = 1; start <= parts.length - 2; start += 1) {
    const candidate = parts.slice(start).join(".");
    const matched = configuredByHost.get(candidate);
    if (matched) return matched;
  }
  return null;
}

export function shouldShowCurrentSiteStrip(
  extension: BrowserExtensionStatus | undefined,
  query: string,
): boolean {
  return Boolean(
    extension?.connected &&
      extension.active_site_host &&
      normalizeSiteHost(extension.active_site_host) &&
      !query.trim(),
  );
}

export function resolveSitesToggleTarget(
  currentMode: MainViewMode,
  extension: BrowserExtensionStatus | undefined,
  hasSiteRows = false,
): SitesToggleAction {
  if (currentMode === "sites") {
    return "apps";
  }
  return extension?.connected || hasSiteRows ? "sites" : "open-extension-store";
}

function synthesizeSiteRow(
  host: string,
  allSiteRows: readonly AppRowSnapshot[],
  iconUri: string | null = null,
): AppRowSnapshot {
  return {
    id: `site:${host}`,
    name: host,
    kind: "site",
    icon_uri: iconUri,
    configured_input_id: null,
    recommended_input_id: null,
    recommended_count: 0,
    use_count: 0,
    total_samples: 0,
    last_seen_ms: 0,
    is_active: true,
    is_running: true,
    inherited_from: resolveInheritedParentDomain(host, allSiteRows),
  };
}

function withResolvedInheritance(
  row: AppRowSnapshot,
  allSiteRows: readonly AppRowSnapshot[],
): AppRowSnapshot {
  if (row.configured_input_id || row.inherited_from) {
    return row;
  }
  const inheritedFrom = resolveInheritedParentDomain(row.name, allSiteRows);
  return inheritedFrom ? { ...row, inherited_from: inheritedFrom } : row;
}

export function getCurrentSiteDisplay(
  rows: readonly AppRowSnapshot[],
  extension: BrowserExtensionStatus | undefined,
): AppRowSnapshot | null {
  if (!extension?.connected || !extension.active_site_host) return null;
  const activeHost = normalizeSiteHost(extension.active_site_host);
  if (!activeHost) return null;

  const siteRows = filterSiteRows(rows);
  const existing = siteRows.find(
    (row) =>
      row.id === `site:${activeHost}` ||
      normalizeSiteHost(row.name) === activeHost,
  );
  if (existing) {
    return withResolvedInheritance({ ...existing, is_active: true }, siteRows);
  }
  return synthesizeSiteRow(
    activeHost,
    siteRows,
    extension.active_site_icon_uri ?? null,
  );
}

export function buildVisibleSiteRows(
  rows: readonly AppRowSnapshot[],
  extension: BrowserExtensionStatus | undefined,
  query: string,
  orderedIds?: readonly string[],
): AppRowSnapshot[] {
  const siteRows = filterSiteRows(rows);
  const siteMap = new Map<string, AppRowSnapshot>(
    siteRows.map((row) => [row.id, row]),
  );
  const orderedSiteRows: AppRowSnapshot[] = [];
  const seenIds = new Set<string>();

  if (orderedIds) {
    for (const id of orderedIds) {
      const row = siteMap.get(id);
      if (row) {
        orderedSiteRows.push(row);
        seenIds.add(id);
      }
    }
  }
  for (const row of siteRows) {
    if (!seenIds.has(row.id)) {
      orderedSiteRows.push(row);
      seenIds.add(row.id);
    }
  }

  const activeHost =
    extension?.connected && extension.active_site_host
      ? normalizeSiteHost(extension.active_site_host)
      : "";

  const combined: AppRowSnapshot[] = [];
  let activeRowId: string | null = null;
  if (activeHost) {
    const existing = orderedSiteRows.find(
      (row) =>
        row.id === `site:${activeHost}` ||
        normalizeSiteHost(row.name) === activeHost,
    );
    if (existing) {
      activeRowId = existing.id;
      combined.push(
        withResolvedInheritance({ ...existing, is_active: true }, siteRows),
      );
    } else {
      combined.push(
        synthesizeSiteRow(
          activeHost,
          siteRows,
          extension?.active_site_icon_uri ?? null,
        ),
      );
    }
  }

  for (const row of orderedSiteRows) {
    if (row.id === activeRowId) continue;
    combined.push(withResolvedInheritance(row, siteRows));
  }

  const keyword = query.trim().toLowerCase();
  if (!keyword) return combined;
  return combined.filter((row) => row.name.toLowerCase().includes(keyword));
}

export interface ResolvePopoverOriginOptions {
  anchorBounds: Bounds | null;
  displays: readonly Display[];
  size: Size;
  gap?: number;
  margin?: number;
}

function containsPoint(bounds: Bounds, x: number, y: number): boolean {
  return (
    x >= bounds.origin.x &&
    x < bounds.origin.x + bounds.size.width &&
    y >= bounds.origin.y &&
    y < bounds.origin.y + bounds.size.height
  );
}

function clamp(value: number, min: number, max: number): number {
  return Math.min(Math.max(value, min), max);
}

function pickTargetDisplay(
  anchorBounds: Bounds | null,
  displays: readonly Display[],
): { display: Display; matchedAnchor: boolean } | null {
  if (displays.length === 0) return null;
  if (anchorBounds) {
    const anchorCenterX = anchorBounds.origin.x + anchorBounds.size.width / 2;
    const anchorCenterY = anchorBounds.origin.y + anchorBounds.size.height / 2;
    const exact = displays.find((display) =>
      containsPoint(display.bounds, anchorCenterX, anchorCenterY),
    );
    if (exact) {
      return { display: exact, matchedAnchor: true };
    }
  }
  const fallback = displays.find((display) => display.primary) ?? displays[0] ?? null;
  return fallback ? { display: fallback, matchedAnchor: false } : null;
}

export function resolvePopoverOrigin(
  options: ResolvePopoverOriginOptions,
): Point | null {
  const target = pickTargetDisplay(options.anchorBounds, options.displays);
  if (!target) return null;

  const visible = target.display.visibleBounds;
  const gap = options.gap ?? POPOVER_GAP;
  const margin = options.margin ?? POPOVER_SCREEN_MARGIN;

  let rawX: number;
  let rawY: number;
  if (options.anchorBounds && target.matchedAnchor) {
    rawX =
      options.anchorBounds.origin.x +
      options.anchorBounds.size.width / 2 -
      options.size.width / 2;
    rawY = Math.max(
      visible.origin.y + gap,
      options.anchorBounds.origin.y + options.anchorBounds.size.height + gap,
    );
  } else {
    rawX = visible.origin.x + visible.size.width - options.size.width - margin;
    rawY = visible.origin.y + gap;
  }

  const minX = visible.origin.x + margin;
  const maxX = Math.max(
    minX,
    visible.origin.x + visible.size.width - options.size.width - margin,
  );
  const minY = visible.origin.y + gap;
  const maxY = Math.max(
    minY,
    visible.origin.y + visible.size.height - options.size.height - margin,
  );

  return {
    x: Math.round(clamp(rawX, minX, maxX)),
    y: Math.round(clamp(rawY, minY, maxY)),
  };
}

export interface PopoverWindowLayout {
  cardOrigin: Point;
  windowBounds: Bounds;
  inset: PopoverShadowInset;
}

export function resolvePopoverWindowLayout(
  options: ResolvePopoverOriginOptions,
): PopoverWindowLayout | null {
  const target = pickTargetDisplay(options.anchorBounds, options.displays);
  if (!target) return null;

  const cardOrigin = resolvePopoverOrigin(options);
  if (!cardOrigin) return null;

  const visible = target.display.visibleBounds;
  const cardLeft = cardOrigin.x;
  const cardTop = cardOrigin.y;
  const cardRight = cardOrigin.x + options.size.width;
  const cardBottom = cardOrigin.y + options.size.height;

  const winLeft = Math.min(
    cardLeft,
    Math.round(Math.max(visible.origin.x, cardLeft - POPOVER_SHADOW_INSET.left)),
  );
  const winTop = Math.min(
    cardTop,
    Math.round(Math.max(visible.origin.y, cardTop - POPOVER_SHADOW_INSET.top)),
  );
  const winRight = Math.max(
    cardRight,
    Math.round(
      Math.min(
        visible.origin.x + visible.size.width,
        cardRight + POPOVER_SHADOW_INSET.right,
      ),
    ),
  );
  const winBottom = Math.max(
    cardBottom,
    Math.round(
      Math.min(
        visible.origin.y + visible.size.height,
        cardBottom + POPOVER_SHADOW_INSET.bottom,
      ),
    ),
  );

  return {
    cardOrigin,
    windowBounds: {
      origin: { x: winLeft, y: winTop },
      size: { width: winRight - winLeft, height: winBottom - winTop },
    },
    inset: {
      top: cardTop - winTop,
      right: winRight - cardRight,
      bottom: winBottom - cardBottom,
      left: cardLeft - winLeft,
    },
  };
}

export function shouldIgnoreTrayClickAfterBlur(
  lastBlurClosedAt: number | null,
  now: number,
  windowMs: number = BLUR_TOGGLE_SUPPRESS_MS,
): boolean {
  return (
    lastBlurClosedAt !== null &&
    now >= lastBlurClosedAt &&
    now - lastBlurClosedAt < windowMs
  );
}

export interface SyncDraftState {
  initialized: boolean;
  formOpen: Signal<boolean>;
  openedFromSummary: Signal<boolean>;
  selectedBackend: Signal<SyncBackendKind>;
  localError: Signal<string | null>;
  webdavUrl: Signal<string>;
  webdavUsername: Signal<string>;
  webdavFolder: Signal<string>;
  webdavSecret: Signal<string>;
  s3Endpoint: Signal<string>;
  s3Bucket: Signal<string>;
  s3Region: Signal<string>;
  s3AccessKey: Signal<string>;
  s3Folder: Signal<string>;
  s3Secret: Signal<string>;
  githubRepo: Signal<string>;
  githubBranch: Signal<string>;
  githubFolder: Signal<string>;
  githubSecret: Signal<string>;
  azureUrl: Signal<string>;
  azureFolder: Signal<string>;
  azureSecret: Signal<string>;
}

export interface SwitchInputUiState {
  query: Signal<string>;
  syncPageOpen: Signal<boolean>;
  viewMode: Signal<MainViewMode>;
  syncDraft: SyncDraftState;
  inputMonitoringRequested: Signal<boolean>;
}

export function createSyncDraftState(): SyncDraftState {
  return {
    initialized: false,
    formOpen: signal(true),
    openedFromSummary: signal(false),
    selectedBackend: signal<SyncBackendKind>("github"),
    localError: signal<string | null>(null),
    webdavUrl: signal(""),
    webdavUsername: signal(""),
    webdavFolder: signal(""),
    webdavSecret: signal(""),
    s3Endpoint: signal(""),
    s3Bucket: signal(""),
    s3Region: signal(""),
    s3AccessKey: signal(""),
    s3Folder: signal(""),
    s3Secret: signal(""),
    githubRepo: signal(""),
    githubBranch: signal(""),
    githubFolder: signal(""),
    githubSecret: signal(""),
    azureUrl: signal(""),
    azureFolder: signal(""),
    azureSecret: signal(""),
  };
}

export function resetSyncDraftState(draft: SyncDraftState): void {
  draft.initialized = false;
  draft.formOpen.set(true);
  draft.openedFromSummary.set(false);
  draft.selectedBackend.set("github");
  draft.localError.set(null);
  draft.webdavUrl.set("");
  draft.webdavUsername.set("");
  draft.webdavFolder.set("");
  draft.webdavSecret.set("");
  draft.s3Endpoint.set("");
  draft.s3Bucket.set("");
  draft.s3Region.set("");
  draft.s3AccessKey.set("");
  draft.s3Folder.set("");
  draft.s3Secret.set("");
  draft.githubRepo.set("");
  draft.githubBranch.set("");
  draft.githubFolder.set("");
  draft.githubSecret.set("");
  draft.azureUrl.set("");
  draft.azureFolder.set("");
  draft.azureSecret.set("");
}

export function createSwitchInputUiState(): SwitchInputUiState {
  return {
    query: signal(""),
    syncPageOpen: signal(false),
    viewMode: signal<MainViewMode>("apps"),
    syncDraft: createSyncDraftState(),
    inputMonitoringRequested: signal(false),
  };
}
