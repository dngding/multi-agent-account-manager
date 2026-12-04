import type { ProxyPoolRevisionDiff } from "./types";

export const PROXY_POOL_WATCH_INTERVAL_MS = 6 * 60 * 60 * 1000;
export const PROXY_POOL_WATCH_FOCUS_MIN_INTERVAL_MS = 60 * 1000;
export const PROXY_POOL_WATCH_DISMISSED_STORAGE_KEY =
  "maam.proxyPoolWatch.dismissed.v1";

export type ProxyPoolWatchNotice = {
  key: string;
  severity: "warning" | "error";
  title: string;
  message: string;
  actionAccountId: string | null;
  actionLabel: string;
};

export function proxyPoolWatchIsDue(
  lastCheckedAtMs: number,
  nowMs: number,
  minimumIntervalMs = PROXY_POOL_WATCH_FOCUS_MIN_INTERVAL_MS
): boolean {
  if (lastCheckedAtMs <= 0) return true;
  return nowMs - lastCheckedAtMs >= Math.max(0, minimumIntervalMs);
}

export function proxyPoolWatchNoticeKey(
  diff: ProxyPoolRevisionDiff | null,
  error: string | null | undefined
): string {
  const parts = [
    error?.trim() ?? "",
    diff?.status ?? "",
    diff?.sourcePath ?? "",
    diff?.currentRevision ?? "",
    ...(diff?.entriesAdded ?? []).flatMap((entry) => [
      "add",
      entry.entryId,
      ...entry.changeKinds,
    ]),
    ...(diff?.entriesRemoved ?? []).flatMap((entry) => [
      "remove",
      entry.entryId,
      ...entry.changeKinds,
    ]),
    ...(diff?.entriesChanged ?? []).flatMap((entry) => [
      "change",
      entry.entryId,
      ...entry.changeKinds,
      entry.oldFingerprint ?? "",
      entry.newFingerprint ?? "",
      entry.oldProxyUrl ?? "",
      entry.newProxyUrl ?? "",
    ]),
    ...(diff?.affectedAccountIds ?? []),
    diff?.error ?? "",
    diff?.cacheError ?? "",
  ];
  return fnv1a(parts.join("\u001f"));
}

export function buildProxyPoolWatchNotice(
  diff: ProxyPoolRevisionDiff | null,
  error: string | null | undefined,
  gateAccountIds: string[]
): ProxyPoolWatchNotice | null {
  if (gateAccountIds.length === 0) return null;

  const key = proxyPoolWatchNoticeKey(diff, error);
  const firstGateAccountId = gateAccountIds[0] ?? null;
  if (error) {
    return {
      key,
      severity: "error",
      title: "代理池周更检查失败",
      message: error,
      actionAccountId: firstGateAccountId,
      actionLabel: "查看账号设置",
    };
  }
  if (!diff) return null;

  const firstAffected =
    diff.affectedAccountIds.find((id) => gateAccountIds.includes(id)) ??
    firstGateAccountId;
  const counts = [
    `新增 ${diff.entriesAdded.length}`,
    `删除 ${diff.entriesRemoved.length}`,
    `入口变化 ${diff.entriesChanged.length}`,
    `受影响账号 ${diff.affectedAccountIds.length}`,
  ].join(" · ");

  if (diff.status === "unavailable") {
    return {
      key,
      severity: "error",
      title: "代理池当前不可检查",
      message: diff.error || diff.cacheError || "读取代理池周更差异失败",
      actionAccountId: firstGateAccountId,
      actionLabel: "查看账号设置",
    };
  }
  if (diff.status === "initial") {
    return {
      key,
      severity: "warning",
      title: "代理池需要建立周更基线",
      message: `${counts}。请核对入口和绑定后记录当前 revision。`,
      actionAccountId: firstAffected,
      actionLabel: "打开代理配置",
    };
  }
  if (diff.status === "source_changed") {
    return {
      key,
      severity: "warning",
      title: "代理池来源已更换",
      message: `${counts}。请确认新来源并逐号处理受影响账号。`,
      actionAccountId: firstAffected,
      actionLabel: diff.affectedAccountIds.length
        ? "处理首个账号"
        : "打开代理配置",
    };
  }
  if (
    diff.status === "changed" ||
    diff.hasChanges ||
    diff.affectedAccountIds.length > 0
  ) {
    return {
      key,
      severity: "warning",
      title: "检测到代理池周更变化",
      message: `${counts}。入口会保持 fail-closed，确认前不会静默切换。`,
      actionAccountId: firstAffected,
      actionLabel: diff.affectedAccountIds.length
        ? "处理首个账号"
        : "打开代理配置",
    };
  }
  return null;
}

function fnv1a(value: string): string {
  let hash = 0x811c9dc5;
  for (let index = 0; index < value.length; index += 1) {
    hash ^= value.charCodeAt(index);
    hash = Math.imul(hash, 0x01000193);
  }
  return (hash >>> 0).toString(16).padStart(8, "0");
}
