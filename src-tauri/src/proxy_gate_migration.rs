use crate::proxy_gate_adapter::ProxyGateAssignment;
use crate::storage::AccountRecord;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub const MIGRATION_SCHEMA_VERSION: u32 = 2;
pub const MIGRATION_STATE_FILE: &str = "proxy-gate-batch-migration.json";
static MIGRATION_OPERATION_ACTIVE: AtomicBool = AtomicBool::new(false);

struct MigrationOperationGuard {
  #[cfg(windows)]
  mutex_handle: usize,
}

impl Drop for MigrationOperationGuard {
  fn drop(&mut self) {
    #[cfg(windows)]
    {
      use windows::Win32::Foundation::{CloseHandle, HANDLE};
      use windows::Win32::System::Threading::ReleaseMutex;

      let handle = HANDLE(self.mutex_handle as *mut core::ffi::c_void);
      unsafe {
        let _ = ReleaseMutex(handle);
        let _ = CloseHandle(handle);
      }
    }
    MIGRATION_OPERATION_ACTIVE.store(false, Ordering::SeqCst);
  }
}

pub fn try_acquire_operation(data_dir: &Path) -> Result<impl Drop, String> {
  MIGRATION_OPERATION_ACTIVE
    .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
    .map_err(|_| "MIGRATION_BUSY: 已有批量迁移任务在运行".to_string())?;
  #[cfg(windows)]
  let mutex_handle = match acquire_named_mutex(data_dir) {
    Ok(handle) => handle,
    Err(error) => {
      MIGRATION_OPERATION_ACTIVE.store(false, Ordering::SeqCst);
      return Err(error);
    }
  };
  Ok(MigrationOperationGuard {
    #[cfg(windows)]
    mutex_handle,
  })
}

#[cfg(windows)]
fn acquire_named_mutex(data_dir: &Path) -> Result<usize, String> {
  use windows::core::PCWSTR;
  use windows::Win32::Foundation::{CloseHandle, WAIT_ABANDONED, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT};
  use windows::Win32::System::Threading::{CreateMutexW, WaitForSingleObject};

  let mut hasher = Sha256::new();
  let normalized_dir = data_dir
    .canonicalize()
    .unwrap_or_else(|_| data_dir.to_path_buf());
  hasher.update(
    normalized_dir
      .to_string_lossy()
      .to_ascii_lowercase()
      .as_bytes(),
  );
  let digest = format!("{:x}", hasher.finalize());
  let mut name = format!("Local\\maam-proxy-gate-migration-{}", &digest[..24])
    .encode_utf16()
    .collect::<Vec<_>>();
  name.push(0);
  let mutex = unsafe { CreateMutexW(None, false, PCWSTR(name.as_ptr())) }
    .map_err(|error| format!("创建批量迁移跨进程锁失败：{error}"))?;
  let wait = unsafe { WaitForSingleObject(mutex, 0) };
  if wait == WAIT_OBJECT_0 || wait == WAIT_ABANDONED {
    return Ok(mutex.0 as usize);
  }
  unsafe {
    let _ = CloseHandle(mutex);
  }
  if wait == WAIT_TIMEOUT {
    Err("MIGRATION_BUSY: 另一个叠号进程正在执行批量迁移".to_string())
  } else if wait == WAIT_FAILED {
    Err("等待批量迁移跨进程锁失败".to_string())
  } else {
    Err(format!("批量迁移跨进程锁返回未知状态：{}", wait.0))
  }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyGateMigrationEntry {
  pub entry_id: String,
  pub fingerprint: String,
  pub display_name: String,
  pub health: Option<String>,
  pub latency_ms: Option<u64>,
  #[serde(default = "default_duplicate_count")]
  pub duplicate_count: usize,
}

fn default_duplicate_count() -> usize {
  1
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyGateMigrationAllocation {
  pub account_id: String,
  pub entry: ProxyGateMigrationEntry,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyGateMigrationAllocationResult {
  pub allocations: Vec<ProxyGateMigrationAllocation>,
  pub exhausted_account_ids: Vec<String>,
  pub preferred_entry_available: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyGateMigrationAccount {
  pub account_id: String,
  pub provider_id: String,
  pub uuid: String,
  pub alias: String,
  pub current_mode: String,
  pub baseline_fingerprint: String,
  #[serde(default)]
  pub allocated_entry: Option<ProxyGateMigrationEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyGateMigrationIssue {
  pub account_id: String,
  pub provider_id: String,
  pub uuid: String,
  pub alias: String,
  pub code: String,
  pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyGateMigrationResult {
  pub account_id: String,
  pub provider_id: String,
  pub uuid: String,
  pub alias: String,
  pub status: String,
  pub endpoint: Option<String>,
  #[serde(default)]
  pub allocated_entry: Option<ProxyGateMigrationEntry>,
  pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyGateMigrationReport {
  pub schema_version: u32,
  pub plan_id: String,
  pub created_at_ms: u64,
  pub updated_at_ms: u64,
  pub status: String,
  pub pool_source_path: String,
  pub pool_revision: String,
  pub entry_id: String,
  pub entry_fingerprint: String,
  pub entry_display_name: String,
  pub entry_health: Option<String>,
  pub eligible_accounts: Vec<ProxyGateMigrationAccount>,
  pub ineligible_accounts: Vec<ProxyGateMigrationIssue>,
  pub results: Vec<ProxyGateMigrationResult>,
  pub affected_account_ids: Vec<String>,
  pub baseline_confirmation_blocked: bool,
  pub error: Option<String>,
}

impl ProxyGateMigrationReport {
  pub fn pending_account_ids(&self) -> Vec<String> {
    self
      .results
      .iter()
      .filter(|result| matches!(result.status.as_str(), "pending" | "running" | "failed"))
      .map(|result| result.account_id.clone())
      .collect()
  }
}

pub fn account_id(provider_id: &str, uuid: &str) -> String {
  format!("{provider_id}:{uuid}")
}

pub fn baseline_fingerprint(account: &AccountRecord) -> String {
  let mut hasher = Sha256::new();
  for value in [
    account.proxy_url.as_deref().unwrap_or(""),
    account.proxy_pool_id.as_deref().unwrap_or(""),
    account.proxy_pool_node_id.as_deref().unwrap_or(""),
    if account.proxy_via_relay {
      "relay"
    } else {
      "direct"
    },
  ] {
    hasher.update(value.as_bytes());
    hasher.update([0]);
  }
  format!("sha256:{:x}", hasher.finalize())
}

pub fn allocate_unique_entries(
  account_ids: &[String],
  candidates: &[ProxyGateMigrationEntry],
  occupied_entry_ids: &[String],
  occupied_fingerprints: &[String],
  preferred_entry_id: &str,
) -> ProxyGateMigrationAllocationResult {
  let occupied_entry_ids = occupied_entry_ids
    .iter()
    .map(String::as_str)
    .collect::<std::collections::HashSet<_>>();
  let mut occupied_fingerprints = occupied_fingerprints
    .iter()
    .cloned()
    .collect::<std::collections::HashSet<_>>();
  let preferred_entry_id = preferred_entry_id.trim();

  let mut candidates = candidates
    .iter()
    .filter(|entry| {
      !entry.entry_id.trim().is_empty()
        && !entry.fingerprint.trim().is_empty()
        && matches!(entry.health.as_deref(), Some("available" | "handshake_only"))
        && !occupied_entry_ids.contains(entry.entry_id.as_str())
        && !occupied_fingerprints.contains(entry.fingerprint.as_str())
    })
    .cloned()
    .collect::<Vec<_>>();
  candidates.sort_by(|left, right| {
    let preferred =
      (left.entry_id != preferred_entry_id).cmp(&(right.entry_id != preferred_entry_id));
    preferred
      .then(
        health_rank(left.health.as_deref())
          .cmp(&health_rank(right.health.as_deref())),
      )
      .then(left.duplicate_count.cmp(&right.duplicate_count))
      .then_with(|| {
        left
          .latency_ms
          .unwrap_or(u64::MAX)
          .cmp(&right.latency_ms.unwrap_or(u64::MAX))
      })
      .then_with(|| left.entry_id.cmp(&right.entry_id))
  });

  let mut used_entry_ids = std::collections::HashSet::new();
  let mut unique_candidates = Vec::new();
  for entry in candidates {
    if occupied_fingerprints.insert(entry.fingerprint.clone())
      && used_entry_ids.insert(entry.entry_id.clone())
    {
      unique_candidates.push(entry);
    }
  }
  let preferred_entry_available = unique_candidates
    .iter()
    .any(|entry| entry.entry_id == preferred_entry_id);

  let mut allocations = Vec::new();
  let mut exhausted_account_ids = Vec::new();
  for (index, account_id) in account_ids.iter().enumerate() {
    match unique_candidates.get(index) {
      Some(entry) => allocations.push(ProxyGateMigrationAllocation {
        account_id: account_id.clone(),
        entry: entry.clone(),
      }),
      None => exhausted_account_ids.push(account_id.clone()),
    }
  }

  ProxyGateMigrationAllocationResult {
    allocations,
    exhausted_account_ids,
    preferred_entry_available,
  }
}

fn health_rank(health: Option<&str>) -> u8 {
  match health {
    Some("available") => 0,
    Some("handshake_only") => 1,
    Some("unavailable") => 3,
    _ => 2,
  }
}

pub fn account_mode(
  account: &AccountRecord,
  assignment: Option<&ProxyGateAssignment>,
  is_gate_endpoint: bool,
) -> &'static str {
  if is_gate_endpoint && account.proxy_pool_id.is_some() {
    "conflict"
  } else if is_gate_endpoint {
    "gate"
  } else if assignment.is_some() {
    "orphan_binding"
  } else if account.proxy_pool_id.is_some() {
    "pool"
  } else if account
    .proxy_url
    .as_deref()
    .is_some_and(|value| !value.trim().is_empty())
  {
    "manual"
  } else {
    "unassigned"
  }
}

pub fn classify_account(
  account: &AccountRecord,
  assignments: &[ProxyGateAssignment],
  is_gate_endpoint: bool,
) -> Result<ProxyGateMigrationAccount, ProxyGateMigrationIssue> {
  let id = account_id(account.provider_id.as_str(), &account.uuid);
  let assignment = assignments
    .iter()
    .find(|item| item.provider_id == account.provider_id.as_str() && item.uuid == account.uuid);
  let mode = account_mode(account, assignment, is_gate_endpoint);
  let issue = |code: &str, detail: &str| ProxyGateMigrationIssue {
    account_id: id.clone(),
    provider_id: account.provider_id.as_str().to_string(),
    uuid: account.uuid.clone(),
    alias: account.alias.clone(),
    code: code.to_string(),
    detail: detail.to_string(),
  };

  match mode {
    "conflict" => {
      return Err(issue(
        "GATE_POOL_CONFLICT",
        "账号同时包含 Gate 端点与订阅代理池字段，需先人工修复。",
      ));
    }
    "gate" => {
      let Some(assignment) = assignment else {
        return Err(issue(
          "GATE_BINDING_MISSING",
          "账号使用 Gate 端点，但找不到对应绑定；为避免切换模式已跳过。",
        ));
      };
      if !assignment.binding_valid {
        return Err(issue(
          "GATE_BINDING_INVALID",
          "现有 Gate 绑定已失效，需先在账号设置中恢复绑定。",
        ));
      }
      return Err(issue(
        "ALREADY_GATE",
        "账号已由 Proxy Gate 管理，无需批量迁移。",
      ));
    }
    "orphan_binding" => {
      return Err(issue(
        "ORPHAN_GATE_BINDING",
        "Gate 中存在账号绑定，但账号当前未使用 Gate 端点；请先人工核对或清理，批量迁移不会自动复用。",
      ));
    }
    _ => {}
  }

  Ok(ProxyGateMigrationAccount {
    account_id: id,
    provider_id: account.provider_id.as_str().to_string(),
    uuid: account.uuid.clone(),
    alias: account.alias.clone(),
    current_mode: mode.to_string(),
    baseline_fingerprint: baseline_fingerprint(account),
    allocated_entry: None,
  })
}

pub fn validate_requested_account_ids(
  report: &ProxyGateMigrationReport,
  requested: &[String],
) -> Result<Vec<String>, String> {
  if requested.is_empty() {
    return Ok(report.pending_account_ids());
  }
  let eligible = report
    .eligible_accounts
    .iter()
    .map(|account| account.account_id.as_str())
    .collect::<std::collections::HashSet<_>>();
  let mut unique = std::collections::HashSet::new();
  let mut validated = Vec::new();
  for raw in requested {
    let id = raw.trim();
    if id.is_empty() || !eligible.contains(id) {
      return Err(format!(
        "MIGRATION_PLAN_INVALID: accountId 不在当前可迁移计划中：{id}"
      ));
    }
    if unique.insert(id.to_string()) {
      validated.push(id.to_string());
    }
  }
  Ok(validated)
}

pub fn save_report(data_dir: &Path, report: &ProxyGateMigrationReport) -> Result<(), String> {
  fs::create_dir_all(data_dir).map_err(|error| format!("无法创建批量迁移状态目录：{error}"))?;
  let path = data_dir.join(MIGRATION_STATE_FILE);
  let temp_path = data_dir.join(format!(
    ".{MIGRATION_STATE_FILE}.{}.tmp",
    std::process::id()
  ));
  let bytes = serde_json::to_vec_pretty(report)
    .map_err(|error| format!("无法序列化批量迁移状态：{error}"))?;
  let result = (|| {
    let mut file = OpenOptions::new()
      .create(true)
      .truncate(true)
      .write(true)
      .open(&temp_path)
      .map_err(|error| format!("无法创建批量迁移临时状态：{error}"))?;
    file
      .write_all(&bytes)
      .and_then(|_| file.sync_all())
      .map_err(|error| format!("无法写入批量迁移状态：{error}"))?;
    fs::rename(&temp_path, &path).map_err(|error| format!("无法提交批量迁移状态：{error}"))
  })();
  if result.is_err() {
    let _ = fs::remove_file(temp_path);
  }
  result
}

pub fn load_report(
  data_dir: &Path,
  plan_id: Option<&str>,
) -> Result<Option<ProxyGateMigrationReport>, String> {
  let path = data_dir.join(MIGRATION_STATE_FILE);
  if !path.is_file() {
    return Ok(None);
  }
  let bytes = fs::read(&path).map_err(|error| format!("无法读取批量迁移状态：{error}"))?;
  let report = serde_json::from_slice::<ProxyGateMigrationReport>(&bytes)
    .map_err(|error| format!("批量迁移状态格式无效：{error}"))?;
  if report.schema_version == 1 {
    return Err("MIGRATION_PLAN_OUTDATED: 批量迁移计划格式已升级，请重新生成预检计划".to_string());
  }
  if report.schema_version != MIGRATION_SCHEMA_VERSION {
    return Err(format!(
      "不支持的批量迁移状态版本：{}",
      report.schema_version
    ));
  }
  if plan_id.is_some_and(|expected| expected != report.plan_id) {
    return Ok(None);
  }
  Ok(Some(report))
}

pub fn refreshed_status(report: &ProxyGateMigrationReport) -> String {
  if report.results.iter().any(|item| item.status == "running") {
    return "running".to_string();
  }
  if report.results.iter().any(|item| item.status == "pending") {
    return if report.results.iter().any(|item| item.status == "failed") {
      "partial".to_string()
    } else {
      "ready".to_string()
    };
  }
  if report.results.iter().any(|item| item.status == "failed") {
    return "partial".to_string();
  }
  "completed".to_string()
}

pub fn now_ms() -> u64 {
  SystemTime::now()
    .duration_since(UNIX_EPOCH)
    .unwrap_or_default()
    .as_millis() as u64
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::providers::ProviderId;
  use crate::proxy_gate_adapter::ProxyGateAssignment;

  fn account(proxy: Option<&str>, pool: Option<&str>) -> AccountRecord {
    AccountRecord {
      provider_id: ProviderId::parse("muse").unwrap(),
      uuid: "account-uuid".to_string(),
      alias: "account".to_string(),
      created_at_ms: 1,
      auto_alias: false,
      proxy_url: proxy.map(str::to_string),
      proxy_via_relay: false,
      proxy_pool_id: pool.map(str::to_string),
      proxy_pool_node_id: None,
      proxy_session_nonce: None,
      timezone: None,
      avatar_url: None,
      quota_text: None,
      quota_percent: None,
      quota_detail: None,
      auth_state: Default::default(),
      auth_updated_at_ms: 0,
      cookie_expires_at_ms: None,
      cookie_session_only: false,
      lightweight_chat: false,
      cue_agents: Vec::new(),
      active_cue_agent_uid: None,
    }
  }

  fn assignment() -> ProxyGateAssignment {
    ProxyGateAssignment {
      account_id: "muse:account-uuid".to_string(),
      provider_id: "muse".to_string(),
      uuid: "account-uuid".to_string(),
      account_alias: Some("account".to_string()),
      entry_id: "entry".to_string(),
      display_name: "entry".to_string(),
      fingerprint: "fingerprint".to_string(),
      port: 19100,
      endpoint: "http://127.0.0.1:19100".to_string(),
      binding_valid: true,
      allowed: Some(true),
      health: Some("available".to_string()),
      latency_ms: Some(1),
      error: None,
    }
  }

  fn entry(
    entry_id: &str,
    fingerprint: &str,
    health: &str,
    latency_ms: u64,
  ) -> ProxyGateMigrationEntry {
    ProxyGateMigrationEntry {
      entry_id: entry_id.to_string(),
      fingerprint: fingerprint.to_string(),
      display_name: entry_id.to_string(),
      health: Some(health.to_string()),
      latency_ms: Some(latency_ms),
      duplicate_count: 1,
    }
  }

  #[test]
  fn unassigned_manual_and_pool_accounts_are_candidates() {
    for (proxy, pool) in [
      (None, None),
      (Some("http://127.0.0.1:7890"), None),
      (None, Some("pool")),
    ] {
      let candidate = classify_account(&account(proxy, pool), &[], false).unwrap();
      assert_ne!(candidate.current_mode, "gate");
      assert!(candidate.allocated_entry.is_none());
    }
  }

  #[test]
  fn gate_missing_and_orphan_bindings_are_ineligible() {
    let missing =
      classify_account(&account(Some("http://127.0.0.1:19100"), None), &[], true).unwrap_err();
    assert_eq!(missing.code, "GATE_BINDING_MISSING");

    let orphan = classify_account(
      &account(Some("http://127.0.0.1:7890"), None),
      &[assignment()],
      false,
    )
    .unwrap_err();
    assert_eq!(orphan.code, "ORPHAN_GATE_BINDING");
  }

  #[test]
  fn valid_gate_account_is_reported_instead_of_remigrated() {
    let issue = classify_account(
      &account(Some("http://127.0.0.1:19100"), None),
      &[assignment()],
      true,
    )
    .unwrap_err();
    assert_eq!(issue.code, "ALREADY_GATE");
  }

  #[test]
  fn baseline_changes_are_detected_without_storing_proxy_credentials() {
    let first = account(Some("http://user:secret@127.0.0.1:7890"), None);
    let second = account(Some("http://user:other@127.0.0.1:7890"), None);
    assert_ne!(baseline_fingerprint(&first), baseline_fingerprint(&second));
    assert!(!baseline_fingerprint(&first).contains("secret"));
  }

  #[test]
  fn migration_operations_are_single_flight() {
    let data_dir = std::env::temp_dir().join("maam-proxy-gate-migration-lock-test");
    let first = try_acquire_operation(&data_dir).unwrap();
    assert!(try_acquire_operation(&data_dir).is_err());
    drop(first);
    assert!(try_acquire_operation(&data_dir).is_ok());
  }

  #[test]
  fn allocation_prefers_free_entries_and_skips_occupied_exits() {
    let accounts = vec!["muse:a".to_string(), "muse:b".to_string()];
    let candidates = vec![
      entry("socks5:7901", "fp-used", "available", 10),
      entry("socks5:7902", "fp-fast", "available", 50),
      entry("socks5:7903", "fp-slow", "available", 100),
    ];
    let result = allocate_unique_entries(
      &accounts,
      &candidates,
      &["socks5:7901".to_string()],
      &[],
      "socks5:7903",
    );

    assert!(result.preferred_entry_available);
    assert_eq!(result.allocations.len(), 2);
    assert_eq!(result.allocations[0].entry.entry_id, "socks5:7903");
    assert_eq!(result.allocations[1].entry.entry_id, "socks5:7902");
    assert!(result.exhausted_account_ids.is_empty());
  }

  #[test]
  fn allocation_treats_same_fingerprint_as_one_exit() {
    let accounts = vec!["muse:a".to_string(), "muse:b".to_string()];
    let mut first = entry("socks5:7901", "same-chain", "available", 20);
    first.duplicate_count = 2;
    let mut second = entry("socks5:7902", "same-chain", "available", 10);
    second.duplicate_count = 2;
    let candidates = vec![
      first,
      second,
      entry("socks5:7903", "other-chain", "available", 100),
    ];

    let result = allocate_unique_entries(&accounts, &candidates, &[], &[], "socks5:7901");

    assert_eq!(result.allocations.len(), 2);
    assert_eq!(result.allocations[0].entry.entry_id, "socks5:7901");
    assert_eq!(result.allocations[1].entry.entry_id, "socks5:7903");
    assert!(result.exhausted_account_ids.is_empty());
  }

  #[test]
  fn allocation_honors_preferred_entry_before_health_rank() {
    let accounts = vec!["muse:a".to_string(), "muse:b".to_string()];
    let candidates = vec![
      entry("socks5:7901", "preferred-chain", "handshake_only", 20),
      entry("socks5:7902", "faster-chain", "available", 10),
    ];

    let result = allocate_unique_entries(
      &accounts,
      &candidates,
      &[],
      &[],
      "socks5:7901",
    );

    assert!(result.preferred_entry_available);
    assert_eq!(result.allocations[0].entry.entry_id, "socks5:7901");
    assert_eq!(result.allocations[1].entry.entry_id, "socks5:7902");
  }

  #[test]
  fn allocation_reports_accounts_when_unique_exits_run_out() {
    let accounts = vec![
      "muse:a".to_string(),
      "muse:b".to_string(),
      "muse:c".to_string(),
    ];
    let candidates = vec![entry("socks5:7901", "only-chain", "handshake_only", 10)];

    let result = allocate_unique_entries(&accounts, &candidates, &[], &[], "socks5:7901");

    assert_eq!(result.allocations.len(), 1);
    assert_eq!(
      result.exhausted_account_ids,
      vec!["muse:b".to_string(), "muse:c".to_string()]
    );
  }

  #[test]
  fn allocation_marks_occupied_preferred_entry_unavailable() {
    let accounts = vec!["muse:a".to_string()];
    let candidates = vec![entry("socks5:7901", "preferred", "available", 10)];

    let result = allocate_unique_entries(
      &accounts,
      &candidates,
      &[],
      &["preferred".to_string()],
      "socks5:7901",
    );

    assert!(!result.preferred_entry_available);
    assert!(result.allocations.is_empty());
    assert_eq!(result.exhausted_account_ids, accounts);
  }

  #[test]
  fn allocation_skips_unavailable_preferred_entry() {
    let accounts = vec!["muse:a".to_string()];
    let candidates = vec![
      entry("socks5:7901", "preferred", "unavailable", 10),
      entry("socks5:7902", "fallback", "available", 100),
    ];

    let result = allocate_unique_entries(
      &accounts,
      &candidates,
      &[],
      &[],
      "socks5:7901",
    );

    assert!(!result.preferred_entry_available);
    assert_eq!(result.allocations.len(), 1);
    assert_eq!(result.allocations[0].entry.entry_id, "socks5:7902");
  }

  #[test]
  fn migration_entry_serializes_reserved_probe_fields() {
    let mut value = entry("socks5:7901", "chain", "available", 20);
    value.duplicate_count = 3;

    let json = serde_json::to_value(value).unwrap();

    assert_eq!(json["entryId"], "socks5:7901");
    assert_eq!(json["fingerprint"], "chain");
    assert_eq!(json["duplicateCount"], 3);
  }
}
