import { signal, type Bounds, type Point, type Signal, type Size } from "nsh";
import type { Display } from "nsh/desktop";
import type { SyncBackendKind } from "./types";

export const MACOS_POPOVER_SIZE: Size = { width: 420, height: 560 };
export const POPOVER_GAP = 6;
export const POPOVER_SCREEN_MARGIN = 10;
export const BLUR_TOGGLE_SUPPRESS_MS = 260;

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
    syncDraft: createSyncDraftState(),
    inputMonitoringRequested: signal(false),
  };
}
