import { canonicalizeSiteHost } from "./domain.js";

function fallbackShortLabel(id) {
  const tail = id.split(".").pop() || id;
  return tail.slice(0, 6);
}

export function badgeGlyph(sourceId, shortLabel) {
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
  if (label) {
    return label;
  }
  return sourceId ? fallbackShortLabel(sourceId) : "IME";
}

export function inputTileState(row, source) {
  if (row?.configured_input_id === source?.id) {
    return "selected";
  }
  if (row?.recommended_input_id === source?.id) {
    return "recommended";
  }
  return "idle";
}

export function chromiumFaviconUrl(runtimeGetUrl, host, pageUrl = null) {
  const canonical = canonicalizeSiteHost(host);
  if (!canonical || typeof runtimeGetUrl !== "function") {
    return null;
  }
  let resolvedPageUrl = `https://${canonical}/`;
  if (typeof pageUrl === "string" && pageUrl.length > 0) {
    try {
      const parsed = new URL(pageUrl);
      if (
        (parsed.protocol === "http:" || parsed.protocol === "https:") &&
        canonicalizeSiteHost(parsed.hostname) === canonical
      ) {
        resolvedPageUrl = parsed.toString();
      }
    } catch {
      // Fall back to canonical https origin.
    }
  }
  const encodedPageUrl = encodeURIComponent(resolvedPageUrl);
  return runtimeGetUrl(`/_favicon/?pageUrl=${encodedPageUrl}&size=32`);
}

function rowHostName(row) {
  if (typeof row?.name === "string" && row.name.trim().length > 0) {
    return canonicalizeSiteHost(row.name) ?? row.name.trim().toLowerCase();
  }
  if (typeof row?.id === "string" && row.id.startsWith("site:")) {
    const raw = row.id.slice("site:".length);
    return canonicalizeSiteHost(raw) ?? raw.trim().toLowerCase();
  }
  return null;
}

function findParentConfiguredHost(host, configuredByHost) {
  if (!host || !host.includes(".")) {
    return null;
  }
  let cursor = host;
  while (true) {
    const dotIndex = cursor.indexOf(".");
    if (dotIndex < 0) {
      return null;
    }
    const parent = cursor.slice(dotIndex + 1);
    if (!parent.includes(".")) {
      return null;
    }
    if (configuredByHost.has(parent)) {
      return parent;
    }
    cursor = parent;
  }
}

export function buildPopupRows(snapshot, activeHost, query = "") {
  const rawRows = Array.isArray(snapshot?.site_rows) ? snapshot.site_rows : [];
  const canonicalActive = canonicalizeSiteHost(activeHost);
  const configuredByHost = new Map();
  const normalizedRows = [];

  for (const row of rawRows) {
    const host = rowHostName(row);
    if (!host) {
      continue;
    }
    const configuredId = row.configured_input_id ?? null;
    if (configuredId) {
      configuredByHost.set(host, configuredId);
    }
    normalizedRows.push({
      id: row.id || `site:${host}`,
      name: host,
      kind: "site",
      icon_uri: row.icon_uri ?? null,
      configured_input_id: configuredId,
      recommended_input_id: row.recommended_input_id ?? null,
      inherited_from: row.inherited_from ?? null,
      is_active: false,
    });
  }

  for (const row of normalizedRows) {
    if (!row.configured_input_id && !row.inherited_from) {
      row.inherited_from = findParentConfiguredHost(row.name, configuredByHost);
    }
  }

  let orderedRows = normalizedRows;
  if (canonicalActive) {
    const activeIndex = normalizedRows.findIndex((row) => row.name === canonicalActive);
    if (activeIndex >= 0) {
      const [activeRow] = normalizedRows.splice(activeIndex, 1);
      activeRow.is_active = true;
      orderedRows = [activeRow, ...normalizedRows];
    } else {
      const pinnedRow = {
        id: `site:${canonicalActive}`,
        name: canonicalActive,
        kind: "site",
        icon_uri: null,
        configured_input_id: null,
        recommended_input_id: null,
        inherited_from: findParentConfiguredHost(canonicalActive, configuredByHost),
        is_active: true,
      };
      orderedRows = [pinnedRow, ...normalizedRows];
    }
  }

  const keyword = (query ?? "").trim().toLowerCase();
  if (!keyword) {
    return orderedRows;
  }
  return orderedRows.filter((row) => row.name.toLowerCase().includes(keyword));
}

function isSnapshotPayload(data) {
  return (
    Boolean(data) &&
    typeof data === "object" &&
    Array.isArray(data.input_sources) &&
    Array.isArray(data.site_rows)
  );
}

function normalizeSnapshot(data) {
  return {
    input_sources: Array.isArray(data?.input_sources) ? data.input_sources : [],
    site_rows: Array.isArray(data?.site_rows) ? data.site_rows : [],
    pending_site_recommend_count:
      typeof data?.pending_site_recommend_count === "number"
        ? data.pending_site_recommend_count
        : 0,
    active_site_host: data?.active_site_host ?? null,
    browser_app_input_id: data?.browser_app_input_id ?? null,
    browser_app_name: data?.browser_app_name ?? null,
  };
}

export function createPopupController(deps = {}) {
  const callRpc = deps.rpc;
  const getActiveTab = deps.getActiveTab || (async () => null);
  const extractLocalIconBase64 = deps.extractLocalIconBase64 || null;
  const onChange = deps.onChange || (() => {});

  const attemptedIconHosts = new Set();
  const uploadedIconHosts = new Set();

  let state = {
    status: "loading",
    error: null,
    busy: false,
    query: "",
    activeHost: null,
    activeTabUrl: null,
    activeTabFavIconUrl: null,
    snapshot: null,
    rows: [],
  };

  function emit(patch) {
    const nextSnapshot = patch.snapshot !== undefined ? patch.snapshot : state.snapshot;
    const nextActiveHost = patch.activeHost !== undefined ? patch.activeHost : state.activeHost;
    const nextQuery = patch.query !== undefined ? patch.query : state.query;
    state = {
      ...state,
      ...patch,
      snapshot: nextSnapshot,
      activeHost: nextActiveHost,
      query: nextQuery,
      rows: nextSnapshot ? buildPopupRows(nextSnapshot, nextActiveHost, nextQuery) : [],
    };
    onChange(state);
    return state;
  }

  function findSnapshotRow(host) {
    const canonical = canonicalizeSiteHost(host);
    if (!canonical || !state.snapshot) {
      return null;
    }
    return (
      state.snapshot.site_rows.find((row) => rowHostName(row) === canonical) ?? null
    );
  }

  async function maybeUploadSiteIcon(host) {
    const canonical = canonicalizeSiteHost(host);
    if (
      !canonical ||
      !extractLocalIconBase64 ||
      typeof callRpc !== "function" ||
      uploadedIconHosts.has(canonical) ||
      attemptedIconHosts.has(canonical)
    ) {
      return false;
    }
    const row = findSnapshotRow(canonical);
    if (!row || row.icon_uri) {
      return false;
    }
    attemptedIconHosts.add(canonical);
    try {
      const isActiveHost = canonical === canonicalizeSiteHost(state.activeHost);
      const tabIcon = isActiveHost ? state.activeTabFavIconUrl : null;
      const tabUrl = isActiveHost ? state.activeTabUrl : null;
      const pngBase64 = await extractLocalIconBase64(canonical, tabIcon, tabUrl);
      if (typeof pngBase64 !== "string" || pngBase64.length === 0) {
        return false;
      }
      const result = await callRpc("cache_site_icon", {
        host: canonical,
        png_base64: pngBase64,
      });
      if (result?.ok) {
        uploadedIconHosts.add(canonical);
        return true;
      }
      return false;
    } catch {
      return false;
    }
  }

  async function refreshSnapshot() {
    const res = await callRpc("get_sites_snapshot", {
      active_host: state.activeHost,
    });
    if (res?.ok && isSnapshotPayload(res.data)) {
      emit({
        status: "ready",
        error: null,
        busy: false,
        snapshot: normalizeSnapshot(res.data),
      });
      return res;
    }
    const message =
      typeof res?.error === "string" && res.error.length > 0
        ? res.error
        : "SwitchInput is not running";
    emit({
      status: "error",
      error: message,
      busy: false,
    });
    return res;
  }

  async function load() {
    emit({ status: "loading", error: null, busy: false });
    let activeHost = null;
    let activeTabUrl = null;
    let activeTabFavIconUrl = null;
    try {
      const tabInfo = await getActiveTab();
      activeHost = canonicalizeSiteHost(tabInfo?.host ?? null);
      activeTabUrl = typeof tabInfo?.url === "string" ? tabInfo.url : null;
      activeTabFavIconUrl =
        typeof tabInfo?.favIconUrl === "string" ? tabInfo.favIconUrl : null;
    } catch {
      activeHost = null;
      activeTabUrl = null;
      activeTabFavIconUrl = null;
    }
    state = {
      ...state,
      activeHost,
      activeTabUrl,
      activeTabFavIconUrl,
    };
    const res = await refreshSnapshot();
    if (res?.ok && activeHost) {
      const activeRow = findSnapshotRow(activeHost);
      if (
        activeRow &&
        !activeRow.icon_uri &&
        (activeRow.configured_input_id || activeRow.recommended_input_id)
      ) {
        void maybeUploadSiteIcon(activeHost);
      }
    }
    return state;
  }

  function setQuery(nextQuery) {
    return emit({ query: typeof nextQuery === "string" ? nextQuery : "" });
  }

  async function toggleSource(host, sourceId) {
    const canonical = canonicalizeSiteHost(host);
    if (!canonical || !sourceId || state.busy) {
      return { ok: false, error: "Invalid site or input source" };
    }
    const row = state.rows.find((item) => item.name === canonical);
    const nextInputId = row?.configured_input_id === sourceId ? null : sourceId;
    emit({ busy: true, error: null });
    const res = await callRpc("set_site_rule", {
      host: canonical,
      input_id: nextInputId,
    });
    if (!res?.ok) {
      emit({
        status: state.snapshot ? "ready" : "error",
        busy: false,
        error:
          typeof res?.error === "string" && res.error.length > 0
            ? res.error
            : "Failed to update site rule",
      });
      return res;
    }
    if (isSnapshotPayload(res.data)) {
      emit({
        status: "ready",
        busy: false,
        error: null,
        snapshot: normalizeSnapshot(res.data),
      });
    } else {
      await refreshSnapshot();
    }
    if (nextInputId !== null) {
      void maybeUploadSiteIcon(canonical);
    }
    return res;
  }

  async function applyRecommended() {
    if (state.busy) {
      return { ok: false, error: "Operation in progress" };
    }
    emit({ busy: true, error: null });
    const res = await callRpc("apply_recommended_sites", {});
    if (!res?.ok) {
      emit({
        status: state.snapshot ? "ready" : "error",
        busy: false,
        error:
          typeof res?.error === "string" && res.error.length > 0
            ? res.error
            : "Failed to apply recommendations",
      });
      return res;
    }
    if (isSnapshotPayload(res.data)) {
      emit({
        status: "ready",
        busy: false,
        error: null,
        snapshot: normalizeSnapshot(res.data),
      });
    } else {
      await refreshSnapshot();
    }
    return res;
  }

  return {
    load,
    retry: load,
    setQuery,
    toggleSource,
    applyRecommended,
    getState: () => state,
  };
}
