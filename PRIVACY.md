# Privacy Policy — SwitchInput Browser Bridge

Last updated: 2026-12-24

## Overview

SwitchInput Browser Bridge is a companion browser extension for the local SwitchInput desktop application. Its single purpose is to report the active website domain and whether web page content has keyboard focus so SwitchInput can automatically switch your system input source (keyboard layout / IME) per website.

## Information Processed

The extension processes only the minimum local browser state required for per-site input switching:

- **Active website hostname only**: Extracted from standard `http://` and `https://` tab URLs (for example, `github.com`). URL paths, query parameters, fragments, page content, form inputs, keystrokes, cookies, and browsing history are never collected or transmitted.
- **Page focus state**: A lightweight content script (`page-focus.js`) checks `document.hasFocus()` and focus/visibility events solely to distinguish whether keyboard focus is inside the web page or in browser chrome (such as the address bar). It never reads page text, DOM content, or user input.
- **Local site favicons**: Uses the browser's local favicon cache solely to display recognizable site icons inside the extension popup and SwitchInput desktop app. Favicons for unconfigured active sites are kept only in memory; favicons are written to the local disk cache only for websites that have configured rules or recorded typing stats, and unreferenced icon files are pruned automatically.
- **Local instance identifier**: Stores a randomly generated per-profile identifier in `chrome.storage.local` to distinguish multiple browser profiles on the same device.
- **Incognito / private windows**: Incognito tabs are excluded; their domains and favicons are never reported or cached.

## Data Transmission & Storage

- All extension data stays strictly on your device and is transmitted exclusively over the browser's local Native Messaging channel (`com.switchinput.host`, or `com.switchinput.host.dev` when connecting to local development builds) to the SwitchInput desktop application running on the same computer.
- The extension does **not** connect to any remote server, does **not** include analytics, tracking, or advertising SDKs, and does **not** sell or share any user data with third parties.
- If you optionally enable cross-device sync inside the SwitchInput desktop application, your configured application and website input rules (together with conflict-resolution revision metadata such as timestamps and a random local device identifier — never URL paths, page content, or favicons) are synced directly to the storage backend you own and configure (such as your own GitHub repository, WebDAV, S3, or Azure Blob Storage).

## Contact & Source Code

SwitchInput is open source. You can inspect the full source code or report privacy questions at:

- Repository: https://github.com/faga295/switchinput
- Issues: https://github.com/faga295/switchinput/issues
