import { readFile } from "node:fs/promises";
import assert from "node:assert/strict";
import ts from "typescript";

const sourcePath = new URL("../src/proxy-pool-watch.ts", import.meta.url);
const source = await readFile(sourcePath, "utf8");
const compiled = ts.transpileModule(source, {
  compilerOptions: {
    module: ts.ModuleKind.ES2022,
    target: ts.ScriptTarget.ES2022,
  },
  fileName: "proxy-pool-watch.ts",
}).outputText;
const moduleUrl = `data:text/javascript;base64,${Buffer.from(compiled).toString("base64")}`;
const watch = await import(moduleUrl);

const baseDiff = {
  checkedAtMs: 1,
  status: "unchanged",
  currentRevision: "revision-a",
  confirmedRevision: "revision-a",
  lastObservedRevision: "revision-a",
  sourcePath: "C:/pool/sidecar.yaml",
  confirmedSourcePath: "C:/pool/sidecar.yaml",
  confirmedAtMs: 1,
  lastObservedAtMs: 1,
  entriesAdded: [],
  entriesRemoved: [],
  entriesChanged: [],
  affectedAccountIds: [],
  hasChanges: false,
  canConfirmRevision: false,
  error: null,
  cacheError: null,
};

assert.equal(
  watch.buildProxyPoolWatchNotice(baseDiff, null, ["muse:a"]),
  null,
  "unchanged pool must not create a notification"
);
assert.equal(
  watch.buildProxyPoolWatchNotice(
    { ...baseDiff, status: "changed", hasChanges: true },
    null,
    []
  ),
  null,
  "automation must stay disabled when no Gate account exists"
);

const changed = watch.buildProxyPoolWatchNotice(
  {
    ...baseDiff,
    status: "changed",
    currentRevision: "revision-b",
    entriesAdded: [
      {
        entryId: "socks5:8001",
        displayName: "new node",
        changeKinds: ["added"],
      },
    ],
    affectedAccountIds: ["muse:affected"],
    hasChanges: true,
    canConfirmRevision: false,
  },
  null,
  ["muse:other", "muse:affected"]
);
assert.equal(changed?.severity, "warning");
assert.equal(changed?.actionAccountId, "muse:affected");
assert.match(changed?.message ?? "", /新增 1/);
assert.match(changed?.message ?? "", /受影响账号 1/);

const affectedOnly = watch.buildProxyPoolWatchNotice(
  {
    ...baseDiff,
    status: "changed",
    currentRevision: "revision-b",
    affectedAccountIds: ["muse:affected"],
    hasChanges: true,
  },
  null,
  ["muse:affected"]
);
assert.equal(affectedOnly?.severity, "warning");
assert.equal(affectedOnly?.actionAccountId, "muse:affected");

const changedLater = watch.buildProxyPoolWatchNotice(
  {
    ...baseDiff,
    checkedAtMs: 99,
    status: "changed",
    currentRevision: "revision-b",
    entriesAdded: [
      {
        entryId: "socks5:8001",
        displayName: "new node",
        changeKinds: ["added"],
      },
    ],
    affectedAccountIds: ["muse:affected"],
    hasChanges: true,
    canConfirmRevision: false,
  },
  null,
  ["muse:other", "muse:affected"]
);
assert.equal(
  changedLater?.key,
  changed?.key,
  "notice identity must not change only because the check timestamp changed"
);
const changedRevision = watch.buildProxyPoolWatchNotice(
  {
    ...baseDiff,
    status: "changed",
    currentRevision: "revision-c",
    entriesAdded: [
      {
        entryId: "socks5:8002",
        displayName: "another node",
        changeKinds: ["added"],
      },
    ],
    affectedAccountIds: ["muse:affected"],
    hasChanges: true,
  },
  null,
  ["muse:other", "muse:affected"]
);
assert.notEqual(
  changedRevision?.key,
  changed?.key,
  "a new revision must re-enable a dismissed notification"
);

const initial = watch.buildProxyPoolWatchNotice(
  { ...baseDiff, status: "initial", confirmedRevision: null },
  null,
  ["muse:first"]
);
assert.equal(initial?.severity, "warning");
assert.match(initial?.title ?? "", /建立周更基线/);

const sourceChanged = watch.buildProxyPoolWatchNotice(
  {
    ...baseDiff,
    status: "source_changed",
    sourcePath: "C:/pool/new.yaml",
  },
  null,
  ["muse:first"]
);
assert.equal(sourceChanged?.severity, "warning");
assert.match(sourceChanged?.title ?? "", /来源已更换/);

const unavailable = watch.buildProxyPoolWatchNotice(
  {
    ...baseDiff,
    status: "unavailable",
    currentRevision: null,
    error: "proxy pool file is missing",
  },
  null,
  ["muse:first"]
);
assert.equal(unavailable?.severity, "error");
assert.equal(unavailable?.actionAccountId, "muse:first");

assert.equal(watch.proxyPoolWatchIsDue(0, 1000, 500), true);
assert.equal(watch.proxyPoolWatchIsDue(750, 1000, 500), false);
assert.equal(watch.proxyPoolWatchIsDue(500, 1000, 500), true);
assert.equal(
  watch.proxyPoolWatchIsDue(
    1000,
    1000 + watch.PROXY_POOL_WATCH_INTERVAL_MS - 1,
    watch.PROXY_POOL_WATCH_INTERVAL_MS
  ),
  false
);
assert.equal(
  watch.proxyPoolWatchIsDue(
    1000,
    1000 + watch.PROXY_POOL_WATCH_INTERVAL_MS,
    watch.PROXY_POOL_WATCH_INTERVAL_MS
  ),
  true
);

console.log(
  "PASS proxy-pool-watch states, revision dismissal, and 6h scheduling"
);
