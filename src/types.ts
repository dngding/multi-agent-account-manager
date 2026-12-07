export type ProviderId = string;
export type AuthState = "unknown" | "authenticated" | "logged_out";
export type ThemeMode = "system" | "light" | "dark";

export interface AccountKey {
  providerId: ProviderId;
  uuid: string;
}

export interface ProviderInfo {
  id: ProviderId;
  name: string;
  shortName: string;
  enabled: boolean;
  statusText: string;
  entryUrl: string;
  homepageUrl: string;
  callbackOrigins: string[];
  verifiedMethods: string[];
  isCustom?: boolean;
}

export interface WebDavConfig {
  url: string;
  username: string;
  password: string;
  filename: string;
  autoSyncEnabled?: boolean;
  autoPullOnStartup?: boolean;
  autoPushIntervalMins?: number;
  autoIncludeProxy?: boolean;
  syncPassphrase?: string;
  lastSyncAtMs?: number;
  lastRemoteExportedAtMs?: number;
  lastSyncStatus?: string;
}

export interface DirectChatTopic {
  id: string;
  title: string;
  threadUrl?: string | null;
  lastRemoteEventId?: string | null;
  updatedAtMs: number;
  messages: GroupChatMessage[];
}

export interface PromptTemplate {
  id: string;
  shortcut: string;
  title: string;
  content: string;
}

export interface CustomProviderRecord {
  id: string;
  name: string;
  shortName: string;
  entryUrl: string;
  allowedHosts: string[];
  createdAtMs: number;
}

export interface NotificationClickTarget {
  kind: "direct" | "group" | "test" | string;
  providerId: string | null;
  accountUuid: string | null;
  groupId: string | null;
}

export interface RelayProxyConfig {
  enabled: boolean;
  poolId?: string | null;
  nodeId?: string | null;
  manualUrl?: string | null;
  bypassTun?: boolean;
}

export interface AppSettings {
  minimizeToTray: boolean;
  globalShortcut: string;
  autoApprove: boolean;
  isolateSameProxyKeepAlive: boolean;
  silentSyncIntervalMins: number;
  enableProtocolTransport?: boolean;
  uiZoomPercent?: number;
  replyNotificationEnabled?: boolean;
  replySoundEnabled?: boolean;
  replySoundPreset?: string;
  replySoundVolume?: number;
  replySoundCustomName?: string | null;
  replySoundCustomDataUrl?: string | null;
  notifyOnlyWhenBackground?: boolean;
  relayProxy?: RelayProxyConfig;
  webdav?: WebDavConfig;
}

export interface AiReplyNotificationPayload {
  kind: "direct" | "group" | "test";
  title: string;
  body: string;
  providerId: string | null;
  accountUuid: string | null;
  groupId: string | null;
  playSound: boolean;
  showPopup: boolean;
  onlyWhenBackground: boolean;
}

export interface ProxyTestResult {
  ok: boolean;
  latencyMs: number;
  statusCode: number | null;
  targetHost: string;
  usedProxy: boolean;
  message: string;
  exitIp?: string;
  exitLocation?: string;
  routeLabel?: string;
}

export interface ProxyGateEntry {
  entryId: string;
  displayName: string;
  type: string;
  fingerprint: string;
  duplicateCount?: number | null;
  chainDepth?: number | null;
  health?: string | null;
  latencyMs?: number | null;
  message?: string | null;
}

export interface ProxyGateAssignment {
  accountId: string;
  providerId: ProviderId;
  uuid: string;
  accountAlias?: string | null;
  entryId: string;
  displayName: string;
  fingerprint: string;
  port: number;
  endpoint: string;
  bindingValid: boolean;
  allowed?: boolean | null;
  health?: string | null;
  latencyMs?: number | null;
  error?: string | null;
}

export interface ProxyGateRuntimeAssignment {
  accountId: string;
  entryId: string;
  fingerprint: string;
  label: string;
  endpoint: string;
  upstreamProxyUrl?: string | null;
  allowed: boolean;
  bindingValid: boolean;
  health?: string | null;
  latencyMs?: number | null;
  error?: string | null;
}

export interface ProxyGateStatus {
  updatedAtMs: number;
  poolPath?: string | null;
  poolRevision?: string | null;
  error?: string | null;
  assignments: ProxyGateRuntimeAssignment[];
}

export interface ProxyGateSnapshot {
  available: boolean;
  running: boolean;
  error?: string | null;
  exePath?: string | null;
  configPath?: string | null;
  poolPath?: string | null;
  entries: ProxyGateEntry[];
  assignments: ProxyGateAssignment[];
  status?: ProxyGateStatus | null;
}

export interface ProxyGateExecutableCandidate {
  path: string;
  source: string;
  version?: string | null;
  protocolVersion?: number | null;
  compatible: boolean;
  current: boolean;
  modifiedAtMs?: number | null;
}

export interface ProxyPoolCandidate {
  path: string;
  source: string;
  selected: boolean;
  entryCount?: number | null;
  revision?: string | null;
  modifiedAtMs?: number | null;
  error?: string | null;
}

export interface ProxyGateSetupSnapshot {
  checkedAtMs: number;
  required: boolean;
  dataDir: string;
  currentExePath: string;
  configPath: string;
  configExists: boolean;
  selectedPoolPath?: string | null;
  gateRunning: boolean;
  controlAvailable: boolean;
  gateCandidates: ProxyGateExecutableCandidate[];
  poolCandidates: ProxyPoolCandidate[];
  lastProbeAtMs?: number | null;
  lastPoolRevision?: string | null;
  environmentOverrides: string[];
  applyAllowed: boolean;
  error?: string | null;
}

export interface ProxyGateProbeEntry {
  entryId: string;
  displayName: string;
  type: string;
  proxyUrl: string;
  fingerprint: string;
  duplicateCount?: number | null;
  chainDepth?: number | null;
  health: string;
  latencyMs: number;
  message?: string | null;
}

export interface ProxyGateProbeSnapshot {
  available: boolean;
  error?: string | null;
  revision: string;
  entries: ProxyGateProbeEntry[];
}

export interface ProxyPoolDiffEntry {
  entryId: string;
  displayName: string;
  changeKinds: string[];
  oldFingerprint?: string | null;
  newFingerprint?: string | null;
  oldProxyUrl?: string | null;
  newProxyUrl?: string | null;
}

export interface ProxyPoolRevisionDiff {
  checkedAtMs: number;
  status:
    | "initial"
    | "unchanged"
    | "changed"
    | "source_changed"
    | "unavailable";
  currentRevision?: string | null;
  confirmedRevision?: string | null;
  lastObservedRevision?: string | null;
  sourcePath?: string | null;
  confirmedSourcePath?: string | null;
  confirmedAtMs?: number | null;
  lastObservedAtMs?: number | null;
  entriesAdded: ProxyPoolDiffEntry[];
  entriesRemoved: ProxyPoolDiffEntry[];
  entriesChanged: ProxyPoolDiffEntry[];
  affectedAccountIds: string[];
  hasChanges: boolean;
  canConfirmRevision: boolean;
  error?: string | null;
  cacheError?: string | null;
}

export interface ProxyGateDiagnosticItem {
  code: string;
  severity: "ok" | "warning" | "error";
  title: string;
  detail?: string | null;
  repairHint?: string | null;
}

export interface ProxyGateDiagnostics {
  checkedAtMs: number;
  healthy: boolean;
  running: boolean;
  controlAvailable: boolean;
  controlInstanceId?: string | null;
  exePath: string;
  exeExists: boolean;
  configPath: string;
  configExists: boolean;
  poolPath?: string | null;
  poolExists: boolean;
  poolRevision?: string | null;
  entryCount: number;
  availableEntryCount: number;
  assignmentCount: number;
  orphanAssignmentCount: number;
  missingBindingCount: number;
  orphanAccountIds: string[];
  orphanAssignments: ProxyGateAssignment[];
  missingBindingAccountIds: string[];
  items: ProxyGateDiagnosticItem[];
}

export interface ProxyGateOrphanCleanupResult {
  status: "cleaned" | "already_absent";
  accountId: string;
  removed: boolean;
  controlInstanceId: string;
  message: string;
}

export interface ProxyGateMigrationEntry {
  entryId: string;
  fingerprint: string;
  displayName: string;
  health?: string | null;
  latencyMs?: number | null;
  duplicateCount: number;
}

export interface ProxyGateMigrationAccount {
  accountId: string;
  providerId: ProviderId;
  uuid: string;
  alias: string;
  currentMode: "gate" | "pool" | "manual" | "unassigned" | "conflict" | "orphan_binding";
  baselineFingerprint: string;
  allocatedEntry?: ProxyGateMigrationEntry | null;
}

export interface ProxyGateMigrationIssue {
  accountId: string;
  providerId: ProviderId;
  uuid: string;
  alias: string;
  code: string;
  detail: string;
}

export interface ProxyGateMigrationResult {
  accountId: string;
  providerId: ProviderId;
  uuid: string;
  alias: string;
  status: "pending" | "running" | "migrated" | "failed";
  endpoint?: string | null;
  allocatedEntry?: ProxyGateMigrationEntry | null;
  error?: string | null;
}

export interface ProxyGateMigrationReport {
  schemaVersion: number;
  planId: string;
  createdAtMs: number;
  updatedAtMs: number;
  status: "ready" | "running" | "partial" | "completed" | "blocked" | "invalid";
  poolSourcePath: string;
  poolRevision: string;
  entryId: string;
  entryFingerprint: string;
  entryDisplayName: string;
  entryHealth?: string | null;
  eligibleAccounts: ProxyGateMigrationAccount[];
  ineligibleAccounts: ProxyGateMigrationIssue[];
  results: ProxyGateMigrationResult[];
  affectedAccountIds: string[];
  baselineConfirmationBlocked: boolean;
  error?: string | null;
}

export interface QuotaDetail {
  planLabel: string;
  planValue: string;
  planSubtext: string | null;
  planUsedPercent: number | null;
  extraLabel: string | null;
  extraValue: string | null;
  extraSubtext: string | null;
  extraUsedPercent: number | null;
}

export interface SubscriptionNode {
  id: string;
  name: string;
  protocol: string;
  server: string;
  port: number;
  outbound: unknown;
  enabled: boolean;
}

export interface ProxyPool {
  id: string;
  name: string;
  proxies: string[];
  timezone: string | null;
  subscriptionUrl?: string | null;
  nodeFilter?: string | null;
  subscriptionNodes?: SubscriptionNode[];
  subscriptionUpdatedAtMs?: number | null;
  bypassTun?: boolean;
}

export interface CueAgentProfile {
  agentUid: string;
  sessionUid: string;
  name: string;
  description?: string | null;
  avatarUrl?: string | null;
  isManus: boolean;
  isCustom?: boolean;
  rolePrompt?: string | null;
}

export interface AccountRecord {
  providerId: ProviderId;
  uuid: string;
  alias: string;
  createdAtMs: number;
  autoAlias: boolean;
  proxyUrl: string | null;
  proxyViaRelay?: boolean;
  proxyPoolId?: string | null;
  proxyPoolNodeId?: string | null;
  timezone: string | null;
  avatarUrl: string | null;
  quotaText: string | null;
  quotaPercent: number | null;
  quotaDetail: QuotaDetail | null;
  authState: AuthState;
  cookieExpiresAtMs: number | null;
  cookieSessionOnly: boolean;
  lightweightChat?: boolean;
  cueAgents?: CueAgentProfile[];
  activeCueAgentUid?: string | null;
}

export interface ConflictItem {
  uuid: string;
  providers: ProviderId[];
}

export type GroupReplyStatus =
  | "queued"
  | "sending"
  | "streaming"
  | "waiting_approval"
  | "done"
  | "needs_auth"
  | "error";

export interface GroupSharedSkill {
  id: string;
  name: string;
  description: string;
  content: string;
  enabled: boolean;
}

export interface GroupMemberRole {
  member: AccountKey;
  role: string;
  cueAgentUid?: string | null;
}

export type GroupWorkflowMode = "parallel" | "review" | "a2a_relay";

export interface GroupThreadBinding {
  member: AccountKey;
  threadUrl: string;
  updatedAtMs: number;
}

export type ExternalAgentKind = "openai_api" | "local_cli";

export interface ExternalAgentRecord {
  id: string;
  kind: ExternalAgentKind;
  name: string;
  baseUrl: string;
  apiKey: string;
  model: string;
  command: string;
  args: string[];
  workdir: string | null;
  createdAtMs: number;
}

export interface SiteAdapterConfig {
  id: string;
  name: string;
  hostPatterns: string[];
  composerSelectors: string[];
  sendButtonSelectors: string[];
  stopButtonSelectors: string[];
  messageListSelectors: string[];
  assistantMessageSelectors: string[];
  newChatSelectors: string[];
  newChatUrl: string | null;
  threadUrlPatterns: string[];
  transientStatusWords: string[];
  chatApiPatterns: string[];
  preferEnterSubmit: boolean;
  asyncAgent?: boolean;
}

export interface SiteAdaptersSnapshot {
  adapters: SiteAdapterConfig[];
  overridePath: string;
  hasOverrides: boolean;
  overrideJson: string;
}

export interface GroupMediaAttachment {
  kind: "image" | "video" | "file" | string;
  url: string;
  mimeType?: string | null;
  name?: string | null;
}

export interface DirectApprovalOption {
  label: string;
  decision: string;
  destructive: boolean;
}

export interface DirectApprovalRequest {
  provider: string;
  approvalId: string;
  conversationId?: string | null;
  dispatchId?: string | null;
  displayHint?: string | null;
  messageRevision?: number | null;
  summary: string;
  options: DirectApprovalOption[];
}

export interface DirectUploadAttachment {
  name: string;
  mimeType: string;
  dataBase64: string;
  size: number;
}

export interface GroupChatMessage {
  id: string;
  role: "user" | "assistant" | string;
  sender: AccountKey | null;
  senderName: string;
  content: string;
  createdAtMs: number;
  status: GroupReplyStatus;
  targets: AccountKey[];
  error: string | null;
  stageLabel?: string | null;
  hopDepth?: number;
  autoRoutedChannel?: string | null;
  media?: GroupMediaAttachment[];
  pendingApproval?: DirectApprovalRequest | null;
}

export interface GroupChatRecord {
  id: string;
  name: string;
  members: AccountKey[];
  createdAtMs: number;
  messages: GroupChatMessage[];
  sharedContext: string;
  sharedSkills: GroupSharedSkill[];
  memberRoles: GroupMemberRole[];
  workflowMode?: GroupWorkflowMode;
  maxRelayHops?: number;
  threadBindings?: GroupThreadBinding[];
}

export interface CueDirectChatRecord {
  providerId?: ProviderId | null;
  accountUuid: string;
  threadUrl?: string | null;
  activeTopicId?: string | null;
  activeTopicTitle?: string | null;
  archivedTopics?: DirectChatTopic[];
  messages: GroupChatMessage[];
}

export interface AccountPageError {
  providerId: ProviderId;
  uuid: string;
  message: string;
}

export interface ManagerSnapshot {
  platform: string;
  providers: ProviderInfo[];
  accounts: AccountRecord[];
  selectedProviderId: ProviderId;
  activeAccount: AccountKey | null;
  switchingAccount: AccountKey | null;
  warmAccounts: AccountKey[];
  lastCommitted: AccountKey | null;
  pendingCleanup: AccountKey[];
  conflicts: ConflictItem[];
  notice: string | null;
  modalActive: boolean;
  settings: AppSettings;
  globalShortcutActive: boolean;
  globalShortcutError: string | null;
  groupChats: GroupChatRecord[];
  activeGroupId: string | null;
  externalAgents: ExternalAgentRecord[];
  cueDirectChats?: CueDirectChatRecord[];
  proxyPools?: ProxyPool[];
  accountErrors?: AccountPageError[];
  cueBrowserWaitingUuid?: string | null;
  harkBrowserWaitingUuid?: string | null;
  dotBrowserWaitingUuid?: string | null;
  dotOauthAuthorizeUrl?: string | null;
  officialRelayUrl?: string | null;
  protocolCaptureEnabled?: boolean;
  customProviders?: CustomProviderRecord[];
  promptTemplates?: PromptTemplate[];
}

export interface UpdateCheckResult {
  currentVersion: string;
  latestVersion: string;
  hasUpdate: boolean;
  releaseNotes: string;
  pubDate: string | null;
  downloadUrl: string | null;
  sha256: string | null;
  filename: string | null;
  size: number | null;
  releasePageUrl: string;
  signedManifest: string | null;
}

export interface UpdateProgressEvent {
  stage: string;
  downloaded: number;
  total: number | null;
  percent: number | null;
  message: string;
}

export interface InstallUpdateOutcome {
  status: string;
  message: string;
}

export interface UpdateBackupFile {
  kind: string;
  fileName: string;
  sha256: string;
  size: number;
  restorable: boolean;
}

export interface UpdateBackupInfo {
  backupId: string;
  backupPath: string;
  createdAtMs: number;
  currentVersion: string;
  targetVersion: string;
  files: UpdateBackupFile[];
  restorableFileCount: number;
  verified: boolean;
}

export interface DownloadNoticeEvent {
  id: number;
  filename: string;
  status: "started" | "completed" | "failed";
  error?: string | null;
}

export interface ExportSyncBundleResponse {
  filename: string;
  savedPath: string | null;
  downloadId: number | null;
  bundleJson: string;
  accountCount: number;
  cookieAccountCount: number;
}

export interface SyncImportSummary {
  addedAccounts: number;
  updatedAccounts: number;
  importedCookieAccounts: number;
  skippedCookieAccounts: number;
  mergedGroups: number;
  mergedExternalAgents: number;
}

export interface ImportSyncBundleResponse {
  snapshot: ManagerSnapshot;
  summary: SyncImportSummary;
}

export interface LanSyncShareInfo {
  mode?: "lan" | "relay";
  relayUrl?: string | null;
  address: string;
  passphrase: string;
  syncUri: string;
  qrSvg: string;
  expiresAtMs: number;
  maxDownloads: number;
  accountCount: number;
  cookieAccountCount: number;
}

export interface ScanQrResult {
  content: string;
  cancelled: boolean;
}

export interface WebDavTestResult {
  ok: boolean;
  remoteUrl: string;
  fileExists: boolean;
  message: string;
}

export interface WebDavPushResult {
  remoteUrl: string;
  accountCount: number;
  cookieAccountCount: number;
  sizeBytes: number;
}

export interface CommunityQrInfo {
  title: string;
  subtitle: string;
  qrDataUrl: string | null;
  wechatQrDataUrl: string | null;
  wechatId: string;
  telegramUrl: string;
  groupTip: string;
  githubUrl: string;
  updatedAt: string | null;
  source: string;
}
