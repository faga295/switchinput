import { LayoutAnimation, Text, View, platform, reduceMotion, signal } from "nsh";
import { Input, ScrollArea, Separator } from "nsh-shadcn";
import {
  LiquidButton,
  LiquidPopIn,
  LiquidSegmentedControl,
  LiquidTransition,
  createInputShake,
} from "./liquidGlass";
import { resetSyncDraftState, type SyncDraftState } from "./popover";
import type {
  AppSnapshot,
  SaveSyncConfigRequest,
  SwitchInputController,
  SyncBackendKind,
  SyncSecretsPresence,
  SyncSettings,
} from "./types";

export interface SyncPageProps {
  controller: SwitchInputController;
  snapshot: () => AppSnapshot;
  onSnapshotChange: (next: AppSnapshot) => void;
  onClose?: () => void;
  draftState?: SyncDraftState;
}

const BACKEND_ORDER: SyncBackendKind[] = ["webdav", "s3", "github", "azure"];

const BACKEND_META: Record<
  SyncBackendKind,
  { label: string; title: string }
> = {
  webdav: { label: "WebDAV", title: "WebDAV 同步" },
  s3: { label: "S3", title: "S3 同步" },
  github: { label: "GitHub", title: "GitHub 同步" },
  azure: { label: "Azure Blob", title: "Azure Blob 同步" },
};

const MONO_FONT = platform.os === "windows" ? "Consolas" : "Menlo";

function pad2(value: number): string {
  return String(value).padStart(2, "0");
}

function formatClock(timestamp: number | null): string {
  const date = timestamp ? new Date(timestamp) : new Date();
  return `${pad2(date.getHours())}:${pad2(date.getMinutes())}`;
}

function normalizePreviewFolder(folder: string): string {
  return folder.trim().replace(/^\/+|\/+$/g, "");
}

function stripGithubSuffix(value: string): string {
  return value
    .replace(/\/+$/, "")
    .replace(/\.git$/i, "");
}

function normalizeGithubRepo(raw: string): string {
  const trimmed = raw.trim();
  if (/^(?:https?:\/\/)?(?:www\.)?github\.com\//i.test(trimmed)) {
    return stripGithubSuffix(
      trimmed
        .replace(/^(?:https?:\/\/)?(?:www\.)?github\.com\//i, "")
        .replace(/[?#].*$/, ""),
    );
  }
  if (/^(?:ssh:\/\/)?git@github\.com[:/]/i.test(trimmed)) {
    return stripGithubSuffix(
      trimmed.replace(/^(?:ssh:\/\/)?git@github\.com[:/]/i, ""),
    );
  }
  return stripGithubSuffix(trimmed);
}

function isValidGithubRepoSlug(value: string): boolean {
  if (!/^[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+$/.test(value)) return false;
  const [owner, repo] = value.split("/");
  return Boolean(
    owner &&
      repo &&
      owner !== "." &&
      owner !== ".." &&
      repo !== "." &&
      repo !== "..",
  );
}

function hasSavedBackendConfig(
  backend: SyncBackendKind,
  settings: SyncSettings,
  secrets: SyncSecretsPresence,
): boolean {
  if (secrets[backend]) return true;
  if (backend === "webdav") {
    return Boolean(settings.webdav.url.trim() || settings.webdav.username.trim());
  }
  if (backend === "s3") {
    return Boolean(
      settings.s3.endpoint.trim() ||
        settings.s3.bucket.trim() ||
        settings.s3.access_key_id.trim(),
    );
  }
  if (backend === "github") {
    return Boolean(settings.github.repo.trim() || settings.github.branch.trim());
  }
  return Boolean(settings.azure.container_url.trim());
}

function defaultBackendFor(
  active: SyncBackendKind | null,
  settings: SyncSettings,
  secrets: SyncSecretsPresence,
): SyncBackendKind {
  if (active) return active;
  if (settings.last_active_backend) return settings.last_active_backend;
  const saved = BACKEND_ORDER.find((backend) =>
    hasSavedBackendConfig(backend, settings, secrets),
  );
  return saved ?? "github";
}

export function SyncPage(props: SyncPageProps) {
  const initialSync = props.snapshot().sync;
  const initialSettings = initialSync.settings;
  const draft = props.draftState;
  const initialBackend = defaultBackendFor(
    initialSync.active_backend,
    initialSettings,
    initialSync.secrets_present,
  );

  if (draft && !draft.initialized) {
    draft.formOpen.set(initialSync.active_backend === null);
    draft.openedFromSummary.set(false);
    draft.selectedBackend.set(initialBackend);
    draft.localError.set(null);
    draft.webdavUrl.set(initialSettings.webdav.url);
    draft.webdavUsername.set(initialSettings.webdav.username);
    draft.webdavFolder.set(initialSettings.webdav.folder);
    draft.webdavSecret.set("");
    draft.s3Endpoint.set(initialSettings.s3.endpoint);
    draft.s3Bucket.set(initialSettings.s3.bucket);
    draft.s3Region.set(initialSettings.s3.region);
    draft.s3AccessKey.set(initialSettings.s3.access_key_id);
    draft.s3Folder.set(initialSettings.s3.folder);
    draft.s3Secret.set("");
    draft.githubRepo.set(initialSettings.github.repo);
    draft.githubBranch.set(initialSettings.github.branch);
    draft.githubFolder.set(initialSettings.github.folder);
    draft.githubSecret.set("");
    draft.azureUrl.set(initialSettings.azure.container_url);
    draft.azureFolder.set(initialSettings.azure.folder);
    draft.azureSecret.set("");
    draft.initialized = true;
  }

  const formOpen = draft?.formOpen ?? signal(initialSync.active_backend === null);
  const openedFromSummary = draft?.openedFromSummary ?? signal(false);
  const selectedBackend =
    draft?.selectedBackend ?? signal<SyncBackendKind>(initialBackend);
  const localError = draft?.localError ?? signal<string | null>(null);

  const webdavUrl = draft?.webdavUrl ?? signal(initialSettings.webdav.url);
  const webdavUsername =
    draft?.webdavUsername ?? signal(initialSettings.webdav.username);
  const webdavFolder =
    draft?.webdavFolder ?? signal(initialSettings.webdav.folder);
  const webdavSecret = draft?.webdavSecret ?? signal("");

  const s3Endpoint = draft?.s3Endpoint ?? signal(initialSettings.s3.endpoint);
  const s3Bucket = draft?.s3Bucket ?? signal(initialSettings.s3.bucket);
  const s3Region = draft?.s3Region ?? signal(initialSettings.s3.region);
  const s3AccessKey =
    draft?.s3AccessKey ?? signal(initialSettings.s3.access_key_id);
  const s3Folder = draft?.s3Folder ?? signal(initialSettings.s3.folder);
  const s3Secret = draft?.s3Secret ?? signal("");

  const githubRepo = draft?.githubRepo ?? signal(initialSettings.github.repo);
  const githubBranch =
    draft?.githubBranch ?? signal(initialSettings.github.branch);
  const githubFolder =
    draft?.githubFolder ?? signal(initialSettings.github.folder);
  const githubSecret = draft?.githubSecret ?? signal("");

  const azureUrl =
    draft?.azureUrl ?? signal(initialSettings.azure.container_url);
  const azureFolder = draft?.azureFolder ?? signal(initialSettings.azure.folder);
  const azureSecret = draft?.azureSecret ?? signal("");
  const formShake = createInputShake();

  const sync = () => props.snapshot().sync;

  const platformName = () => {
    const value = sync().platform;
    return value && value !== "unknown" ? value : "macos";
  };

  const platformLabel = () => {
    const value = platformName();
    if (value === "macos") return "macOS";
    if (value === "windows") return "Windows";
    return value;
  };

  const isEnabled = () => sync().active_backend !== null;

  const activeBackend = () => sync().active_backend;

  const isCurrentBackend = (backend: SyncBackendKind) =>
    sync().active_backend === backend;

  const headerTitle = () => {
    const active = activeBackend();
    return active ? BACKEND_META[active].title : "跨设备同步";
  };

  const statusDotColor = () => {
    const state = sync().state;
    if (!isEnabled()) return "#a1a1aa";
    if (state === "error") return "#dc2626";
    if (state === "idle") return "#a1a1aa";
    return "#171717";
  };

  const statusSubtitle = () => {
    const snapshot = sync();
    if (!snapshot.active_backend) {
      return "未开启 · 绑定后按当前系统自动同步";
    }
    if (snapshot.state === "syncing") return "自动同步中…";
    if (snapshot.state === "error") return "同步异常";
    const target = snapshot.target_summary
      ? ` · ${snapshot.target_summary}`
      : "";
    return `${formatClock(snapshot.last_synced_ms)} 已自动同步${target}`;
  };

  const remotePathFor = (backend: SyncBackendKind, useSaved: boolean) => {
    const savedSettings = sync().settings;
    const raw =
      backend === "github"
        ? useSaved
          ? savedSettings.github.folder
          : githubFolder()
        : backend === "webdav"
          ? useSaved
            ? savedSettings.webdav.folder
            : webdavFolder()
          : backend === "s3"
            ? useSaved
              ? savedSettings.s3.folder
              : s3Folder()
            : useSaved
              ? savedSettings.azure.folder
              : azureFolder();
    const folder = normalizePreviewFolder(raw);
    const suffix = `switchinput/${platformName()}.json`;
    return folder ? `${folder}/${suffix}` : suffix;
  };

  const secretPlaceholder = (
    backend: SyncBackendKind,
    fallback: string,
  ) => {
    return sync().secrets_present[backend]
      ? "已保存 · 输入新的即可替换"
      : fallback;
  };

  const clearAllSecrets = () => {
    webdavSecret.set("");
    s3Secret.set("");
    githubSecret.set("");
    azureSecret.set("");
  };

  const hydrateFormFromSnapshot = () => {
    const snapshot = sync();
    const settings = snapshot.settings;
    selectedBackend.set(
      defaultBackendFor(
        snapshot.active_backend,
        settings,
        snapshot.secrets_present,
      ),
    );
    webdavUrl.set(settings.webdav.url);
    webdavUsername.set(settings.webdav.username);
    webdavFolder.set(settings.webdav.folder);
    s3Endpoint.set(settings.s3.endpoint);
    s3Bucket.set(settings.s3.bucket);
    s3Region.set(settings.s3.region);
    s3AccessKey.set(settings.s3.access_key_id);
    s3Folder.set(settings.s3.folder);
    githubRepo.set(settings.github.repo);
    githubBranch.set(settings.github.branch);
    githubFolder.set(settings.github.folder);
    azureUrl.set(settings.azure.container_url);
    azureFolder.set(settings.azure.folder);
    clearAllSecrets();
    localError.set(null);
  };

  const openForm = () => {
    hydrateFormFromSnapshot();
    openedFromSummary.set(true);
    formOpen.set(true);
  };

  const handleCancel = () => {
    localError.set(null);
    if (isEnabled() || openedFromSummary()) {
      hydrateFormFromSnapshot();
      formOpen.set(false);
      return;
    }
    hydrateFormFromSnapshot();
    if (draft) {
      resetSyncDraftState(draft);
    }
    props.onClose?.();
  };

  const keptOtherBackends = (exclude: SyncBackendKind | null) => {
    const snapshot = sync();
    return BACKEND_ORDER.filter(
      (backend) =>
        backend !== exclude &&
        hasSavedBackendConfig(
          backend,
          snapshot.settings,
          snapshot.secrets_present,
        ),
    );
  };

  const switchHint = () => {
    const active = activeBackend();
    if (!active) return null;
    const selected = selectedBackend();
    if (selected === active) {
      const others = keptOtherBackends(active)
        .map((backend) => BACKEND_META[backend].label)
        .join(" / ");
      return others
        ? `当前正同步到这里。${others} 的配置已保留，切换即可查看。`
        : "当前正同步到这里。";
    }
    const activeName = BACKEND_META[active].label;
    return `当前同步到 ${activeName}。保存后将改为同步到这里，${activeName} 的配置仍会保留。`;
  };

  const selectBackend = (backend: SyncBackendKind) => {
    if (selectedBackend() !== backend) {
      if (!reduceMotion()) {
        LayoutAnimation.configureNext(LayoutAnimation.Presets.spring);
      }
      selectedBackend.set(backend);
      localError.set(null);
    }
  };

  const validate = (backend: SyncBackendKind): string | null => {
    if (backend === "github") {
      if (!isValidGithubRepoSlug(normalizeGithubRepo(githubRepo()))) {
        return "仓库格式应为 owner/repo。";
      }
      if (!sync().secrets_present.github && !githubSecret().trim()) {
        return "请填入具备 Contents 读写权限的细粒度 GitHub 令牌。";
      }
    }
    if (backend === "webdav") {
      const url = webdavUrl().trim();
      if (!/^https?:\/\/.+/.test(url)) {
        return "请输入有效的 WebDAV 地址（https://...）。";
      }
      if (url.includes("?") || url.includes("#")) {
        return "WebDAV 地址不要包含 ? 或 # 参数。";
      }
      if (!sync().secrets_present.webdav && !webdavSecret().trim()) {
        return "请输入 WebDAV 密码或应用专用密码。";
      }
    }
    if (backend === "s3") {
      const endpoint = s3Endpoint().trim();
      if (endpoint && !/^https?:\/\/.+/.test(endpoint)) {
        return "Endpoint 需以 https:// 或 http:// 开头。";
      }
      if (endpoint && (endpoint.includes("?") || endpoint.includes("#"))) {
        return "Endpoint 不要包含 ? 或 # 参数。";
      }
      if (!s3Bucket().trim() || !s3AccessKey().trim()) {
        return "请填写存储桶与 Access Key。";
      }
      if (!sync().secrets_present.s3 && !s3Secret().trim()) {
        return "请填写 Secret Key。";
      }
    }
    if (backend === "azure") {
      const url = azureUrl().trim();
      if (!/^https?:\/\/.+/.test(url)) {
        return "请输入 Azure Blob 容器地址（https://...）。";
      }
      if (url.includes("?") || url.includes("#")) {
        return "容器地址不要包含 ? 或 SAS 参数，请将 SAS 令牌填在下方输入框。";
      }
      const normalizedSas = azureSecret().trim().replace(/^\?+/, "");
      if (/\s/.test(normalizedSas)) {
        return "SAS 令牌不能包含空白字符。";
      }
      if (azureSecret().trim() && !normalizedSas) {
        return "请填写有效的 SAS 令牌。";
      }
      if (!sync().secrets_present.azure && !normalizedSas) {
        return "请填写带读写权限的 SAS 令牌。";
      }
    }
    return null;
  };

  const handleSave = () => {
    const backend = selectedBackend();
    const issue = validate(backend);
    if (issue) {
      localError.set(issue);
      formShake.trigger();
      return;
    }

    let request: SaveSyncConfigRequest;
    if (backend === "github") {
      const normalizedRepo = normalizeGithubRepo(githubRepo());
      githubRepo.set(normalizedRepo);
      request = {
        backend,
        github: {
          repo: normalizedRepo,
          branch: githubBranch().trim(),
          folder: githubFolder().trim(),
        },
        secret: githubSecret().trim() || null,
      };
    } else if (backend === "webdav") {
      request = {
        backend,
        webdav: {
          url: webdavUrl().trim(),
          username: webdavUsername().trim(),
          folder: webdavFolder().trim(),
        },
        secret: webdavSecret().trim() || null,
      };
    } else if (backend === "s3") {
      request = {
        backend,
        s3: {
          endpoint: s3Endpoint().trim(),
          bucket: s3Bucket().trim(),
          region: s3Region().trim(),
          access_key_id: s3AccessKey().trim(),
          folder: s3Folder().trim(),
        },
        secret: s3Secret().trim() || null,
      };
    } else {
      request = {
        backend,
        azure: {
          container_url: azureUrl().trim(),
          folder: azureFolder().trim(),
        },
        secret: azureSecret().trim() || null,
      };
    }

    const result = props.controller.saveSyncConfig(request);
    props.onSnapshotChange(result.snapshot);
    if (!result.ok) {
      localError.set(result.error ?? "保存配置失败。");
      formShake.trigger();
      return;
    }
    localError.set(null);
    clearAllSecrets();
    openedFromSummary.set(true);
    formOpen.set(false);
  };

  const handleDisable = () => {
    const next = props.controller.disableSync();
    localError.set(null);
    props.onSnapshotChange(next);
    clearAllSecrets();
    openedFromSummary.set(true);
    formOpen.set(false);
  };

  const errorMessage = () => localError();

  const submitLabel = () => {
    const active = activeBackend();
    const backend = selectedBackend();
    if (!active) return "开启同步";
    if (active === backend) return "保存";
    return `改为同步到 ${BACKEND_META[backend].label}`;
  };

  const inputClass =
    "h-[30px] px-2 py-0 text-[12px] rounded-md border-neutral-200 bg-white shadow-none focus-visible:border-neutral-900 focus-visible:ring-0";

  const inputStyle = {
    height: 30,
    fontSize: 12,
    fontFamily: MONO_FONT,
    color: "#171717",
  };

  const formRow = (label: string, control: any, help?: any) => (
    <View
      style={{
        flexDirection: "row",
        alignItems: "flex-start",
        gap: 11,
      }}
    >
      <View
        style={{
          width: 74,
          alignItems: "flex-end",
          paddingTop: 6,
        }}
      >
        <Text
          style={{
            fontSize: 12,
            color: "#52525b",
            numberOfLines: 1,
          }}
        >
          {label}
        </Text>
      </View>
      <View style={{ flex: 1, minWidth: 0, gap: 4 }}>
        {control}
        {help}
      </View>
    </View>
  );

  const helpText = (text: string) => (
    <Text style={{ fontSize: 11, color: "#8a8a91", lineHeight: 16 }}>
      {text}
    </Text>
  );

  const pathHelp = (suffix: string) => (
    <View style={{ gap: 2 }}>
      <Text style={{ fontSize: 11, color: "#8a8a91", lineHeight: 16 }}>
        {`保存在下方路径，仅同步 ${platformLabel()} 规则${suffix}`}
      </Text>
      <Text
        testID="sync-remote-path"
        style={{
          fontSize: 11,
          color: "#52525b",
          fontFamily: MONO_FONT,
          lineHeight: 16,
        }}
      >
        {remotePathFor(selectedBackend(), false)}
      </Text>
    </View>
  );

  const renderGithubFields = () => (
    <View style={{ gap: 12 }}>
      {formRow(
        "仓库",
        <Input
          testID="sync-github-repo"
          value={githubRepo()}
          placeholder="owner/repo"
          class={inputClass}
          style={inputStyle}
          onChange={({ value }) => githubRepo.set(value)}
        />,
        helpText("已有的私有 GitHub 仓库，格式为 owner/repo。"),
      )}
      {formRow(
        "分支",
        <Input
          testID="sync-github-branch"
          value={githubBranch()}
          placeholder="main"
          class={inputClass}
          style={inputStyle}
          onChange={({ value }) => githubBranch.set(value)}
        />,
        helpText("留空使用默认分支；空仓库首次同步自动初始化。"),
      )}
      {formRow(
        "文件夹",
        <Input
          testID="sync-github-folder"
          value={githubFolder()}
          placeholder="可不填"
          class={inputClass}
          style={inputStyle}
          onChange={({ value }) => githubFolder.set(value)}
        />,
        pathHelp("。"),
      )}
      {formRow(
        "GitHub 令牌",
        <Input
          testID="sync-github-secret"
          type="password"
          value={githubSecret()}
          placeholder={secretPlaceholder("github", "github_pat_...")}
          class={inputClass}
          style={inputStyle}
          onChange={({ value }) => githubSecret.set(value)}
        />,
        helpText("细粒度 Token，授予 Contents 读写权限。仅存本机系统密钥链。"),
      )}
    </View>
  );

  const renderWebdavFields = () => (
    <View style={{ gap: 12 }}>
      {formRow(
        "服务地址",
        <Input
          testID="sync-webdav-url"
          value={webdavUrl()}
          placeholder="https://dav.example.com/dav/"
          class={inputClass}
          style={inputStyle}
          onChange={({ value }) => webdavUrl.set(value)}
        />,
        helpText("支持坚果云、Nextcloud、群晖等标准 WebDAV，首次自动建目录。"),
      )}
      {formRow(
        "账号",
        <Input
          testID="sync-webdav-username"
          value={webdavUsername()}
          placeholder="user@example.com"
          class={inputClass}
          style={inputStyle}
          onChange={({ value }) => webdavUsername.set(value)}
        />,
      )}
      {formRow(
        "密码",
        <Input
          testID="sync-webdav-secret"
          type="password"
          value={webdavSecret()}
          placeholder={secretPlaceholder("webdav", "应用专用密码")}
          class={inputClass}
          style={inputStyle}
          onChange={({ value }) => webdavSecret.set(value)}
        />,
        helpText("仅保存在本机系统密钥链；基于 ETag 条件写入防多设备覆盖。"),
      )}
      {formRow(
        "文件夹",
        <Input
          testID="sync-webdav-folder"
          value={webdavFolder()}
          placeholder="可不填"
          class={inputClass}
          style={inputStyle}
          onChange={({ value }) => webdavFolder.set(value)}
        />,
        pathHelp("，不与另一系统混用。"),
      )}
    </View>
  );

  const renderS3Fields = () => (
    <View style={{ gap: 12 }}>
      {formRow(
        "Endpoint",
        <Input
          testID="sync-s3-endpoint"
          value={s3Endpoint()}
          placeholder="https://s3.amazonaws.com 或 R2/MinIO 地址"
          class={inputClass}
          style={inputStyle}
          onChange={({ value }) => s3Endpoint.set(value)}
        />,
        helpText("兼容 AWS S3、Cloudflare R2、MinIO、阿里云 OSS（SigV4 签名）。"),
      )}
      {formRow(
        "存储桶",
        <View style={{ flexDirection: "row", gap: 8 }}>
          <Input
            testID="sync-s3-bucket"
            value={s3Bucket()}
            placeholder="Bucket 名称"
            class={`flex-1 ${inputClass}`}
            style={{ ...inputStyle, flex: 1 }}
            onChange={({ value }) => s3Bucket.set(value)}
          />
          <Input
            testID="sync-s3-region"
            value={s3Region()}
            placeholder="Region (如 auto)"
            class={`flex-1 ${inputClass}`}
            style={{ ...inputStyle, flex: 1 }}
            onChange={({ value }) => s3Region.set(value)}
          />
        </View>,
      )}
      {formRow(
        "Access Key",
        <Input
          testID="sync-s3-access-key"
          value={s3AccessKey()}
          placeholder="Access Key ID"
          class={inputClass}
          style={inputStyle}
          onChange={({ value }) => s3AccessKey.set(value)}
        />,
      )}
      {formRow(
        "Secret Key",
        <Input
          testID="sync-s3-secret"
          type="password"
          value={s3Secret()}
          placeholder={secretPlaceholder("s3", "Secret Access Key")}
          class={inputClass}
          style={inputStyle}
          onChange={({ value }) => s3Secret.set(value)}
        />,
        helpText("仅保存在本机系统密钥链。"),
      )}
      {formRow(
        "前缀目录",
        <Input
          testID="sync-s3-folder"
          value={s3Folder()}
          placeholder="可不填"
          class={inputClass}
          style={inputStyle}
          onChange={({ value }) => s3Folder.set(value)}
        />,
        pathHelp("，按当前系统隔离。"),
      )}
    </View>
  );

  const renderAzureFields = () => (
    <View style={{ gap: 12 }}>
      {formRow(
        "容器地址",
        <Input
          testID="sync-azure-url"
          value={azureUrl()}
          placeholder="https://<account>.blob.core.windows.net/<container>"
          class={inputClass}
          style={inputStyle}
          onChange={({ value }) => azureUrl.set(value)}
        />,
        helpText("已有的私有 Azure Blob Container URL。"),
      )}
      {formRow(
        "SAS 令牌",
        <Input
          testID="sync-azure-secret"
          type="password"
          value={azureSecret()}
          placeholder={secretPlaceholder("azure", "sp=racwd&st=...")}
          class={inputClass}
          style={inputStyle}
          onChange={({ value }) => azureSecret.set(value)}
        />,
        helpText("授予 Read/Add/Create/Write 权限的 SAS Token，仅存本机系统密钥链。"),
      )}
      {formRow(
        "文件夹",
        <Input
          testID="sync-azure-folder"
          value={azureFolder()}
          placeholder="可不填"
          class={inputClass}
          style={inputStyle}
          onChange={({ value }) => azureFolder.set(value)}
        />,
        pathHelp("，基于 ETag 自动合并。"),
      )}
    </View>
  );

  const summaryRow = (label: string, value: any, help?: string) => (
    <View
      style={{
        flexDirection: "row",
        alignItems: "flex-start",
        gap: 11,
      }}
    >
      <View
        style={{
          width: 74,
          alignItems: "flex-end",
          paddingTop: 1,
        }}
      >
        <Text
          style={{
            fontSize: 12,
            color: "#737373",
            numberOfLines: 1,
          }}
        >
          {label}
        </Text>
      </View>
      <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
        {value}
        {help ? helpText(help) : null}
      </View>
    </View>
  );

  const renderSummary = () => {
    const snapshot = sync();
    const active = activeBackend();
    const keptOthers = keptOtherBackends(active).map(
      (backend) => BACKEND_META[backend].label,
    );
    return (
      <ScrollArea class="flex-1">
        <View
          testID="sync-summary"
          style={{
            paddingHorizontal: 18,
            paddingTop: 14,
            paddingBottom: 16,
            gap: 12,
          }}
        >
          {isEnabled() && snapshot.last_error ? (
            <LiquidPopIn fromY={8} fromScale={0.97}>
              <View
                testID="sync-error-banner"
                style={{
                  flexDirection: "row",
                  alignItems: "flex-start",
                  gap: 7,
                  paddingHorizontal: 10,
                  paddingVertical: 8,
                  borderRadius: 8,
                  backgroundColor: "#fef2f2",
                  borderWidth: 1,
                  borderColor: "#fecaca",
                }}
              >
                <Text
                  style={{
                    flex: 1,
                    fontSize: 11.5,
                    lineHeight: 16,
                    color: "#991b1b",
                  }}
                >
                  {snapshot.last_error}
                </Text>
              </View>
            </LiquidPopIn>
          ) : null}

          {active ? (
            <View style={{ gap: 12 }}>
              {summaryRow(
                "同步文件",
                <Text
                  testID="sync-remote-path"
                  style={{
                    fontSize: 12,
                    color: "#171717",
                    fontFamily: MONO_FONT,
                    lineHeight: 17,
                  }}
                >
                  {remotePathFor(active, true)}
                </Text>,
                `仅同步 ${platformLabel()} 规则，不与另一系统混用。`,
              )}
              {summaryRow(
                "同步方式",
                <Text style={{ fontSize: 12, color: "#171717", lineHeight: 17 }}>
                  改规则自动推送 · 启动与聚焦静默拉取
                </Text>,
              )}
              {keptOthers.length > 0
                ? summaryRow(
                    "已保留配置",
                    <Text style={{ fontSize: 12, color: "#171717", lineHeight: 17 }}>
                      {keptOthers.join(" / ")}
                    </Text>,
                    "点击右上角「编辑」可切换回去。",
                  )
                : null}
            </View>
          ) : (
            <View style={{ gap: 12 }}>
              {summaryRow(
                "同步方式",
                <Text style={{ fontSize: 12, color: "#171717", lineHeight: 17 }}>
                  改规则自动推送 · 启动与聚焦静默拉取
                </Text>,
                `支持 WebDAV、S3、GitHub、Azure Blob，按 ${platformLabel()} 分文件隔离。`,
              )}
              {keptOthers.length > 0
                ? summaryRow(
                    "已保留配置",
                    <Text style={{ fontSize: 12, color: "#171717", lineHeight: 17 }}>
                      {keptOthers.join(" / ")}
                    </Text>,
                    "点击右上角「设置」可直接恢复并开启。",
                  )
                : null}
            </View>
          )}
        </View>
      </ScrollArea>
    );
  };

  return (
    <View
      testID="sync-page"
      style={{
        flex: 1,
        flexDirection: "column",
        backgroundColor: "#ffffff",
      }}
    >
      <View
        testID="sync-header"
        style={{
          flexDirection: "row",
          alignItems: "flex-start",
          justifyContent: "space-between",
          gap: 10,
          paddingHorizontal: 18,
          paddingTop: 13,
          paddingBottom: 11,
        }}
      >
        <View style={{ flex: 1, minWidth: 0, gap: 3 }}>
          <Text
            testID="sync-status-title"
            style={{
              fontSize: 14,
              fontWeight: "600",
              color: "#171717",
              lineHeight: 18,
              numberOfLines: 1,
            }}
          >
            {headerTitle()}
          </Text>
          <View
            style={{
              flexDirection: "row",
              alignItems: "center",
              gap: 6,
              minWidth: 0,
            }}
          >
            <View
              testID="sync-status-dot"
              style={{
                width: 6,
                height: 6,
                borderRadius: 3,
                backgroundColor: statusDotColor(),
                flexShrink: 0,
              }}
            />
            <Text
              testID="sync-status-subtitle"
              style={{
                fontSize: 11,
                color:
                  isEnabled() && sync().state === "error"
                    ? "#b91c1c"
                    : "#737373",
                numberOfLines: 1,
                flex: 1,
              }}
            >
              {statusSubtitle()}
            </Text>
          </View>
        </View>
        {!formOpen() ? (
          <LiquidButton
            testID={isEnabled() ? "sync-edit-btn" : "sync-setup-btn"}
            variant={isEnabled() ? "outline" : "default"}
            size="xs"
            class="h-7 px-2.5 text-xs font-medium cursor-default"
            style={{ cursor: "default" }}
            label={isEnabled() ? "编辑" : "设置"}
            onPress={openForm}
          />
        ) : null}
      </View>
      <Separator />

      <LiquidTransition
        value={formOpen() ? "form" : "summary"}
        order={formOpen() ? 1 : 0}
        duration={210}
        style={{ flex: 1 }}
      >
        {!formOpen() ? (
          renderSummary()
        ) : (
          <View testID="sync-form" style={[{ flex: 1 }, formShake.style]}>
            <ScrollArea class="flex-1">
              <View
                style={{
                  paddingHorizontal: 18,
                  paddingTop: 14,
                  paddingBottom: 16,
                  gap: 12,
                }}
              >
                {formRow(
                  "同步到",
                  <View style={{ gap: 4 }}>
                    <LiquidSegmentedControl<SyncBackendKind>
                      testID="sync-backend-segmented"
                      items={BACKEND_ORDER.map((backend) => ({
                        value: backend,
                        testID: `sync-backend-${backend}`,
                        label: `${BACKEND_META[backend].label}${isCurrentBackend(backend) ? " · 使用中" : ""}`,
                      }))}
                      value={() => selectedBackend()}
                      onSelect={selectBackend}
                    />
                    {switchHint() ? (
                      <Text
                        testID="sync-switch-hint"
                        style={{ fontSize: 11, color: "#8a8a91", lineHeight: 16 }}
                      >
                        {switchHint()}
                      </Text>
                    ) : null}
                  </View>,
                )}

                {selectedBackend() === "github"
                  ? renderGithubFields()
                  : selectedBackend() === "webdav"
                    ? renderWebdavFields()
                    : selectedBackend() === "s3"
                      ? renderS3Fields()
                      : renderAzureFields()}

                {formRow(
                  "",
                  <Text style={{ fontSize: 11, color: "#8a8a91", lineHeight: 16 }}>
                    改规则自动推送 · 启动与聚焦静默拉取
                  </Text>,
                )}
              </View>
            </ScrollArea>

            <Separator />
            {errorMessage() ? (
              <LiquidPopIn fromY={8} fromScale={0.97}>
                <View
                  testID="sync-error-banner"
                  style={{
                    flexDirection: "row",
                    alignItems: "flex-start",
                    gap: 7,
                    paddingHorizontal: 18,
                    paddingVertical: 8,
                    backgroundColor: "#fef2f2",
                    borderBottomWidth: 1,
                    borderBottomColor: "#fecaca",
                  }}
                >
                  <Text
                    style={{
                      flex: 1,
                      fontSize: 11.5,
                      lineHeight: 16,
                      color: "#991b1b",
                    }}
                  >
                    {errorMessage()}
                  </Text>
                </View>
              </LiquidPopIn>
            ) : null}
            <View
              testID="sync-footer"
              style={{
                flexDirection: "row",
                alignItems: "center",
                justifyContent: "space-between",
                gap: 8,
                paddingHorizontal: 18,
                paddingVertical: 10,
                backgroundColor: "#fafafa",
              }}
            >
              {isEnabled() ? (
                <LiquidButton
                  testID="sync-disable-btn"
                  variant="ghost"
                  size="xs"
                  class="h-7 px-2 text-xs font-medium text-red-600 hover:bg-red-50 hover:text-red-700 cursor-default"
                  style={{ cursor: "default" }}
                  label="关闭同步"
                  onPress={handleDisable}
                />
              ) : (
                <View />
              )}
              <View
                style={{
                  flexDirection: "row",
                  alignItems: "center",
                  gap: 8,
                }}
              >
                <LiquidButton
                  testID="sync-cancel-btn"
                  variant="ghost"
                  size="xs"
                  class="h-7 px-2.5 text-xs font-medium text-neutral-600 hover:bg-neutral-100 hover:text-neutral-900 cursor-default"
                  style={{ cursor: "default" }}
                  label="取消"
                  onPress={handleCancel}
                />
                <LiquidButton
                  testID="sync-save-btn"
                  variant="default"
                  size="xs"
                  class="h-7 px-3 text-xs font-medium rounded-md cursor-default"
                  style={{ cursor: "default" }}
                  label={submitLabel()}
                  onPress={handleSave}
                />
              </View>
            </View>
          </View>
        )}
      </LiquidTransition>
    </View>
  );
}
