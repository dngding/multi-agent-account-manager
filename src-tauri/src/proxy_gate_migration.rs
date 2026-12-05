use crate::proxy_gate_adapter::ProxyGateAssignment;
use crate::storage::AccountRecord;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub const MIGRATION_SCHEMA_VERSION: u32 = 1;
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
pub struct ProxyGateMigrationAccount {
  pub account_id: String,
  pub provider_id: String,
  pub uuid: String,
  pub alias: String,
  pub current_mode: String,
  pub baseline_fingerprint: String,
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
  target_entry_id: &str,
  target_fingerprint: &str,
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
      let Some(assignment) = assignment else {
        return Err(issue(
          "ORPHAN_GATE_BINDING",
          "Gate 中存在账号绑定，但无法读取对应绑定详情。",
        ));
      };
      if !assignment.binding_valid {
        return Err(issue(
          "ORPHAN_GATE_BINDING_INVALID",
          "账号存在失效的孤立 Gate 绑定，需先人工核对。",
        ));
      }
      if assignment.entry_id != target_entry_id
        || assignment.fingerprint != target_fingerprint
      {
        return Err(issue(
          "ORPHAN_GATE_BINDING_OTHER_ENTRY",
          "账号已有其他入口的孤立 Gate 绑定，未自动改绑。",
        ));
      }
    }
    _ => {}
  }

  if target_entry_id.trim().is_empty() || target_fingerprint.trim().is_empty() {
    return Err(issue(
      "TARGET_ENTRY_INVALID",
      "目标 Gate 入口或 fingerprint 为空。",
    ));
  }
  Ok(ProxyGateMigrationAccount {
    account_id: id,
    provider_id: account.provider_id.as_str().to_string(),
    uuid: account.uuid.clone(),
    alias: account.alias.clone(),
    current_mode: mode.to_string(),
    baseline_fingerprint: baseline_fingerprint(account),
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
      timezone: None,
      avatar_url: None,
      quota_text: None,
      quota_percent: None,
      quota_detail: None,
      auth_state: Default::default(),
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

  #[test]
  fn unassigned_manual_and_pool_accounts_are_candidates() {
    for (proxy, pool) in [
      (None, None),
      (Some("http://127.0.0.1:7890"), None),
      (None, Some("pool")),
    ] {
      let candidate =
        classify_account(&account(proxy, pool), &[], false, "entry", "fingerprint").unwrap();
      assert_ne!(candidate.current_mode, "gate");
    }
  }

  #[test]
  fn gate_missing_is_ineligible_and_same_target_orphan_can_be_repaired() {
    let missing = classify_account(
      &account(Some("http://127.0.0.1:19100"), None),
      &[],
      true,
      "entry",
      "fingerprint",
    )
    .unwrap_err();
    assert_eq!(missing.code, "GATE_BINDING_MISSING");

    let orphan = classify_account(
      &account(Some("http://127.0.0.1:7890"), None),
      &[assignment()],
      false,
      "entry",
      "fingerprint",
    )
    .unwrap();
    assert_eq!(orphan.current_mode, "orphan_binding");
  }

  #[test]
  fn orphan_binding_for_another_entry_is_ineligible() {
    let issue = classify_account(
      &account(Some("http://127.0.0.1:7890"), None),
      &[assignment()],
      false,
      "other-entry",
      "fingerprint",
    )
    .unwrap_err();
    assert_eq!(issue.code, "ORPHAN_GATE_BINDING_OTHER_ENTRY");
  }

  #[test]
  fn valid_gate_account_is_reported_instead_of_remigrated() {
    let issue = classify_account(
      &account(Some("http://127.0.0.1:19100"), None),
      &[assignment()],
      true,
      "entry",
      "fingerprint",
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
}
