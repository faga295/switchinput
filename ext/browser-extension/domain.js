const MAX_HOST_BYTES = 253;
const DISALLOWED_HOST_CHAR = /[\s\u0000-\u001f\u007f-\u009f/:?#]/;
const textEncoder = new TextEncoder();

function utf8ByteLength(value) {
  return textEncoder.encode(value).length;
}

export function canonicalizeSiteHost(raw) {
  if (typeof raw !== "string") {
    return null;
  }
  const trimmed = raw.trim().replace(/\.+$/, "");
  if (trimmed.length === 0 || utf8ByteLength(trimmed) > MAX_HOST_BYTES) {
    return null;
  }
  if (trimmed.startsWith(".") || trimmed.includes("..")) {
    return null;
  }
  if (DISALLOWED_HOST_CHAR.test(trimmed)) {
    return null;
  }
  const lower = trimmed.replace(/[A-Z]/g, (char) => char.toLowerCase());
  let canonical = lower;
  if (lower.startsWith("www.")) {
    const remainder = lower.slice(4);
    if (remainder.includes(".")) {
      canonical = remainder;
    }
  }
  if (canonical.length === 0 || utf8ByteLength(canonical) > MAX_HOST_BYTES) {
    return null;
  }
  return canonical;
}

export function extractHostFromUrl(rawUrl) {
  if (typeof rawUrl !== "string" || rawUrl.length === 0) {
    return null;
  }
  let parsed;
  try {
    parsed = new URL(rawUrl);
  } catch {
    return null;
  }
  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
    return null;
  }
  return canonicalizeSiteHost(parsed.hostname);
}

export function extractHostFromTab(tab) {
  const rawUrl = tab?.pendingUrl || tab?.url;
  return extractHostFromUrl(rawUrl);
}
