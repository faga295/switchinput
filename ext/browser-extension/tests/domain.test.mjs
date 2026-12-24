import assert from "node:assert/strict";
import test from "node:test";
import {
  canonicalizeSiteHost,
  extractHostFromTab,
  extractHostFromUrl,
} from "../domain.js";

test("canonicalizeSiteHost matches Rust canonicalize_site_host edge cases", () => {
  assert.equal(canonicalizeSiteHost("  WWW.FeiShu.CN. "), "feishu.cn");
  assert.equal(canonicalizeSiteHost("www.com"), "www.com");
  assert.equal(canonicalizeSiteHost("www.www.example.com"), "www.example.com");
  assert.equal(canonicalizeSiteHost("a.b.example.com"), "a.b.example.com");
  assert.equal(canonicalizeSiteHost("localhost"), "localhost");
  assert.equal(canonicalizeSiteHost("127.0.0.1"), "127.0.0.1");
  assert.equal(canonicalizeSiteHost("WWW.Docs.FeiShu.cn..."), "docs.feishu.cn");

  assert.equal(canonicalizeSiteHost(""), null);
  assert.equal(canonicalizeSiteHost("   "), null);
  assert.equal(canonicalizeSiteHost("."), null);
  assert.equal(canonicalizeSiteHost(".example.com"), null);
  assert.equal(canonicalizeSiteHost("a..b.com"), null);
  assert.equal(canonicalizeSiteHost("example.com/path"), null);
  assert.equal(canonicalizeSiteHost("example.com:8080"), null);
  assert.equal(canonicalizeSiteHost("example.com?a=1"), null);
  assert.equal(canonicalizeSiteHost("example.com#hash"), null);
  assert.equal(canonicalizeSiteHost("bad host.com"), null);
  assert.equal(canonicalizeSiteHost("a\nb.com"), null);
  assert.equal(canonicalizeSiteHost("a\u007fb.com"), null);
  assert.equal(canonicalizeSiteHost("a\u0085b.com"), null);
  assert.equal(canonicalizeSiteHost(`${"a".repeat(250)}.com`), null);
  assert.equal(canonicalizeSiteHost(`${"a".repeat(249)}.com`), `${"a".repeat(249)}.com`);
  assert.equal(canonicalizeSiteHost(null), null);
  assert.equal(canonicalizeSiteHost(123), null);
});

test("extractHostFromUrl accepts only http/https and uses Punycode hostname without port", () => {
  assert.equal(extractHostFromUrl("https://WWW.FeiShu.CN:8443/drive/home?x=1#top"), "feishu.cn");
  assert.equal(extractHostFromUrl("http://localhost:3000/test"), "localhost");
  assert.equal(extractHostFromUrl("http://127.0.0.1:8080/api"), "127.0.0.1");
  assert.equal(extractHostFromUrl("https://www.com/"), "www.com");
  assert.equal(extractHostFromUrl("https://中文.测试/path"), "xn--fiq228c.xn--0zwm56d");

  assert.equal(extractHostFromUrl("chrome://newtab/"), null);
  assert.equal(extractHostFromUrl("chrome://settings/"), null);
  assert.equal(extractHostFromUrl("edge://newtab/"), null);
  assert.equal(extractHostFromUrl("about:blank"), null);
  assert.equal(extractHostFromUrl("devtools://devtools/bundled/inspector.html"), null);
  assert.equal(extractHostFromUrl("file:///Users/alice/index.html"), null);
  assert.equal(extractHostFromUrl("chrome-extension://abcdef/popup.html"), null);
  assert.equal(extractHostFromUrl("moz-extension://abcdef/popup.html"), null);
  assert.equal(extractHostFromUrl("not a url"), null);
  assert.equal(extractHostFromUrl(""), null);
  assert.equal(extractHostFromUrl(undefined), null);
});

test("extractHostFromTab prefers pendingUrl over url", () => {
  assert.equal(
    extractHostFromTab({
      url: "https://feishu.cn/home",
      pendingUrl: "https://www.github.com/openai",
    }),
    "github.com"
  );
  assert.equal(
    extractHostFromTab({
      url: "https://feishu.cn/home",
      pendingUrl: "chrome://newtab/",
    }),
    null
  );
  assert.equal(
    extractHostFromTab({
      url: "https://docs.feishu.cn/wiki",
      pendingUrl: "",
    }),
    "docs.feishu.cn"
  );
  assert.equal(extractHostFromTab(null), null);
});
