use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const EXE_OVERRIDE: &str = "PROXY_GATE_EXE";
const CONFIG_OVERRIDE: &str = "PROXY_GATE_CONFIG";
const POOL_OVERRIDE: &str = "DIEHAO_PROXY_POOL_FILE";
const EXE_FILE: &str = "proxy-gate.exe";
const CONFIG_FILE: &str = "proxy-gate.json";
const CONTROL_FILE: &str = "proxy-gate-control.json";
const STATUS_FILE: &str = "proxy-gate-status.json";
const PROXY_POOL_SOURCE_FILE: &str = "proxy-pool-source.json";
const PROXY_POOL_REVISION_FILE: &str = "proxy-pool-revision.json";
const SETUP_TRANSACTION_FILE: &str = "proxy-gate-setup-transaction.json";
const SETUP_TRANSACTION_DIR: &str = "proxy-gate-setup-transaction";
const SETUP_TRANSACTION_SCHEMA_VERSION: u64 = 2;
const PROXY_POOL_REVISION_SCHEMA_VERSION: u64 = 1;
const CONTROL_PROTOCOL_VERSION: u64 = 1;
const CONTROL_SCHEMA_VERSION: u64 = 1;
const ASSIGNMENT_PRECONDITION_V1: &str = "assignment.assign.precondition.v1";
const ASSIGNMENT_UNASSIGN_PRECONDITION_V1: &str = "assignment.unassign.precondition.v1";
const ASSIGNMENT_UNIQUE_V1: &str = "assignment.unique.v1";
const MAX_CONTROL_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
const MAX_PROXY_POOL_REVISION_BYTES: u64 = 4 * 1024 * 1024;
const MAX_PROXY_POOL_DIFF_ENTRIES: usize = 4096;
const CONTROL_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const CONTROL_READ_TIMEOUT: Duration = Duration::from_secs(15);
const CONTROL_PROBE_TIMEOUT: Duration = Duration::from_secs(45);
const CONTROL_RETRY_DELAY: Duration = Duration::from_millis(75);
const PROCESS_START_TIMEOUT: Duration = Duration::from_secs(30);
const PROCESS_STOP_TIMEOUT: Duration = Duration::from_secs(5);
const SETUP_COMMAND_TIMEOUT: Duration = Duration::from_secs(15);
const SETUP_PROBE_TIMEOUT: Duration = Duration::from_secs(45);
const MAX_SETUP_COMMAND_OUTPUT_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
struct ControlCallError {
  message: String,
  retryable_transport: bool,
}

impl ControlCallError {
  fn transport(message: impl Into<String>) -> Self {
    Self {
      message: message.into(),
      retryable_transport: true,
    }
  }

  fn protocol(message: impl Into<String>) -> Self {
    Self {
      message: message.into(),
      retryable_transport: false,
    }
  }
}

fn is_read_only_control_method(method: &str) -> bool {
  matches!(
    method,
    "system.snapshot" | "status.get" | "pool.inspect" | "pool.probe"
  )
}

fn control_hello_capabilities(response: &Value) -> HashSet<String> {
  response
    .get("capabilities")
    .and_then(Value::as_array)
    .into_iter()
    .flatten()
    .filter_map(Value::as_str)
    .map(str::to_string)
    .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyGateEntry {
  pub entry_id: String,
  pub display_name: String,
  pub r#type: String,
  pub fingerprint: String,
  pub duplicate_count: usize,
  pub chain_depth: Option<u8>,
  pub health: Option<String>,
  pub latency_ms: Option<u64>,
  pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyGateAssignment {
  pub account_id: String,
  pub provider_id: String,
  pub uuid: String,
  pub account_alias: Option<String>,
  pub entry_id: String,
  pub display_name: String,
  pub fingerprint: String,
  pub port: u16,
  pub endpoint: String,
  pub binding_valid: bool,
  pub allowed: Option<bool>,
  pub health: Option<String>,
  pub latency_ms: Option<u64>,
  pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyGateReassignPrecondition {
  pub pool_source_path: String,
  pub pool_revision: String,
  pub entry_id: String,
  pub fingerprint: String,
  pub port: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyGateSnapshot {
  pub available: bool,
  pub running: bool,
  pub error: Option<String>,
  pub exe_path: String,
  pub config_path: String,
  pub pool_path: Option<String>,
  pub entries: Vec<ProxyGateEntry>,
  pub assignments: Vec<ProxyGateAssignment>,
  pub status: Option<ProxyGateStatus>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyGateExecutableCandidate {
  pub path: String,
  pub source: String,
  pub version: Option<String>,
  pub protocol_version: Option<u64>,
  pub compatible: bool,
  pub current: bool,
  pub modified_at_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyPoolCandidate {
  pub path: String,
  pub source: String,
  pub selected: bool,
  pub entry_count: Option<usize>,
  pub revision: Option<String>,
  pub modified_at_ms: Option<u64>,
  pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyGateSetupSnapshot {
  pub checked_at_ms: u64,
  pub required: bool,
  pub data_dir: String,
  pub current_exe_path: String,
  pub config_path: String,
  pub config_exists: bool,
  pub selected_pool_path: Option<String>,
  pub gate_running: bool,
  pub control_available: bool,
  pub gate_candidates: Vec<ProxyGateExecutableCandidate>,
  pub pool_candidates: Vec<ProxyPoolCandidate>,
  pub last_probe_at_ms: Option<u64>,
  pub last_pool_revision: Option<String>,
  pub environment_overrides: Vec<String>,
  pub apply_allowed: bool,
  pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyGateProbeSnapshot {
  pub available: bool,
  pub error: Option<String>,
  pub revision: String,
  pub entries: Vec<ProxyGateProbeEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyPoolDiffEntry {
  pub entry_id: String,
  pub display_name: String,
  pub change_kinds: Vec<String>,
  pub old_fingerprint: Option<String>,
  pub new_fingerprint: Option<String>,
  pub old_proxy_url: Option<String>,
  pub new_proxy_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyPoolRevisionDiff {
  pub checked_at_ms: u64,
  pub status: String,
  pub current_revision: Option<String>,
  pub confirmed_revision: Option<String>,
  pub last_observed_revision: Option<String>,
  pub source_path: Option<String>,
  pub confirmed_source_path: Option<String>,
  pub confirmed_at_ms: Option<u64>,
  pub last_observed_at_ms: Option<u64>,
  pub entries_added: Vec<ProxyPoolDiffEntry>,
  pub entries_removed: Vec<ProxyPoolDiffEntry>,
  pub entries_changed: Vec<ProxyPoolDiffEntry>,
  pub affected_account_ids: Vec<String>,
  pub has_changes: bool,
  pub can_confirm_revision: bool,
  pub error: Option<String>,
  pub cache_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyGateAccountRef {
  pub account_id: String,
  pub proxy_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyGateDiagnosticItem {
  pub code: String,
  pub severity: String,
  pub title: String,
  pub detail: Option<String>,
  pub repair_hint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyGateDiagnostics {
  pub checked_at_ms: u64,
  pub healthy: bool,
  pub running: bool,
  pub control_available: bool,
  pub control_instance_id: Option<String>,
  pub exe_path: String,
  pub exe_exists: bool,
  pub config_path: String,
  pub config_exists: bool,
  pub pool_path: Option<String>,
  pub pool_exists: bool,
  pub pool_revision: Option<String>,
  pub entry_count: usize,
  pub available_entry_count: usize,
  pub assignment_count: usize,
  pub orphan_assignment_count: usize,
  pub missing_binding_count: usize,
  pub orphan_account_ids: Vec<String>,
  pub orphan_assignments: Vec<ProxyGateAssignment>,
  pub missing_binding_account_ids: Vec<String>,
  pub items: Vec<ProxyGateDiagnosticItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyGateOrphanCleanupResult {
  pub status: String,
  pub account_id: String,
  pub removed: bool,
  pub control_instance_id: String,
  pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyGateOrphanCleanupExpectation {
  pub account_id: String,
  pub entry_id: String,
  pub fingerprint: String,
  pub port: u16,
  pub endpoint: String,
  pub control_instance_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct ProxyGateAccountDiagnostics {
  orphan_account_ids: Vec<String>,
  orphan_assignments: Vec<ProxyGateAssignment>,
  missing_binding_account_ids: Vec<String>,
  endpoint_mismatch_account_ids: Vec<String>,
  invalid_binding_account_ids: Vec<String>,
  unavailable_account_ids: Vec<String>,
  duplicate_port_account_ids: Vec<String>,
  out_of_range_port_account_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyGateProbeEntry {
  pub entry_id: String,
  pub display_name: String,
  pub r#type: String,
  pub proxy_url: String,
  pub fingerprint: String,
  pub duplicate_count: usize,
  pub chain_depth: Option<u8>,
  pub health: String,
  pub latency_ms: u64,
  pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyGateStatus {
  #[serde(default)]
  pub updated_at_ms: u64,
  #[serde(default)]
  pub pool_path: Option<String>,
  #[serde(default)]
  pub pool_revision: Option<String>,
  #[serde(default)]
  pub error: Option<String>,
  #[serde(default)]
  pub assignments: Vec<ProxyGateRuntimeAssignment>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyGateRuntimeAssignment {
  pub account_id: String,
  pub entry_id: String,
  pub fingerprint: String,
  pub label: String,
  #[serde(default)]
  pub endpoint: String,
  #[serde(default)]
  pub upstream_proxy_url: Option<String>,
  #[serde(default)]
  pub allowed: bool,
  #[serde(default)]
  pub binding_valid: bool,
  #[serde(default)]
  pub health: Option<String>,
  #[serde(default)]
  pub latency_ms: Option<u64>,
  #[serde(default)]
  pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProxyGateSetupTransaction {
  schema_version: u64,
  transaction_id: String,
  phase: String,
  gate_was_running: bool,
  desired_running: bool,
  exe_backup: Option<ProxyGateBackupFingerprint>,
  config_backup: Option<ProxyGateBackupFingerprint>,
  pool_source_backup: Option<ProxyGateBackupFingerprint>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProxyGateBackupFingerprint {
  byte_len: u64,
  sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProxyPoolRevisionStore {
  #[serde(default)]
  schema_version: u64,
  #[serde(default)]
  last_observed: Option<ProxyPoolRevisionRecord>,
  #[serde(default)]
  confirmed: Option<ProxyPoolRevisionRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProxyPoolRevisionRecord {
  source_path: String,
  revision: String,
  captured_at_ms: u64,
  #[serde(default)]
  entries: Vec<ProxyPoolRevisionEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProxyPoolRevisionEntry {
  entry_id: String,
  display_name: String,
  proxy_type: String,
  proxy_url: String,
  fingerprint: String,
}

struct OperationGuard<'a> {
  _local: std::sync::MutexGuard<'a, ()>,
  _cross_process: CrossProcessOperationGuard,
}

#[cfg(windows)]
struct CrossProcessOperationGuard {
  handle: windows::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
impl Drop for CrossProcessOperationGuard {
  fn drop(&mut self) {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::ReleaseMutex;

    unsafe {
      let _ = ReleaseMutex(self.handle);
      let _ = CloseHandle(self.handle);
    }
  }
}

#[cfg(not(windows))]
struct CrossProcessOperationGuard;

#[derive(Clone)]
pub struct ProxyGateAdapter {
  data_dir: PathBuf,
  managed_child: Arc<Mutex<Option<Child>>>,
  operation: Arc<Mutex<()>>,
}

impl ProxyGateAdapter {
  pub fn new(data_dir: PathBuf) -> Self {
    Self {
      data_dir,
      managed_child: Arc::new(Mutex::new(None)),
      operation: Arc::new(Mutex::new(())),
    }
  }

  pub fn setup_snapshot(&self) -> ProxyGateSetupSnapshot {
    let checked_at_ms = unix_time_ms();
    let exe_path = self.exe_path();
    let config_path = self.config_path();
    let config_exists = config_path.is_file();
    let config = config_exists.then(|| read_config(&config_path));
    let config_error = config
      .as_ref()
      .and_then(|result| result.as_ref().err().cloned());
    let configured_pool_path = config
      .as_ref()
      .and_then(|result| result.as_ref().ok())
      .and_then(|config| config.pool_path.clone());
    let selected_pool_path = configured_pool_path
      .clone()
      .or_else(|| self.selected_pool_path())
      .map(|path| path.display().to_string());
    let status = self.read_status();
    let control = self.live_descriptor();
    let control_available = control.is_ok();
    let control_error = control.err();
    let gate_candidates = self.discover_gate_candidates();
    let inspection_exe = gate_candidates
      .iter()
      .find(|candidate| candidate.compatible)
      .or_else(|| gate_candidates.first())
      .map(|candidate| PathBuf::from(&candidate.path));
    let pool_candidates = self.discover_pool_candidates(inspection_exe.as_deref());
    let configured_pool_usable = configured_pool_path
      .as_deref()
      .is_some_and(|path| Path::new(path).is_file());
    let current_gate_compatible = gate_candidates
      .iter()
      .any(|candidate| candidate.current && candidate.compatible);
    let environment_overrides = active_environment_overrides();

    ProxyGateSetupSnapshot {
      checked_at_ms,
      required: !exe_path.is_file()
        || !config_exists
        || config_error.is_some()
        || !configured_pool_usable
        || !current_gate_compatible,
      data_dir: self.data_dir.display().to_string(),
      current_exe_path: exe_path.display().to_string(),
      config_path: config_path.display().to_string(),
      config_exists,
      selected_pool_path,
      gate_running: control_available,
      control_available,
      gate_candidates,
      pool_candidates,
      last_probe_at_ms: status.as_ref().map(|status| status.updated_at_ms),
      last_pool_revision: status.and_then(|status| status.pool_revision),
      apply_allowed: environment_overrides.is_empty(),
      environment_overrides,
      error: config_error.or_else(|| {
        if control_available {
          None
        } else {
          control_error.filter(|_| self.control_descriptor_path().exists())
        }
      }),
    }
  }

  pub fn apply_setup(
    &self,
    exe_path: &str,
    pool_path: &str,
    keep_running: bool,
  ) -> Result<ProxyGateSetupSnapshot, String> {
    let _operation = self.lock_operation()?;
    self.recover_pending_setup_locked()?;
    let overrides = active_environment_overrides();
    if !overrides.is_empty() {
      return Err(format!(
                "检测到代理环境变量覆盖，向导不会在显示成功但实际未生效时写入：{}。请关闭叠号、移除这些环境变量后重新打开向导。",
                overrides.join(" | ")
            ));
    }
    let candidate = self
      .discover_gate_candidates()
      .into_iter()
      .find(|candidate| same_path(&candidate.path, exe_path))
      .ok_or_else(|| "请从自动发现的 Gate 程序候选中选择，不接受未发现的可执行文件".to_string())?;
    if !candidate.compatible {
      return Err(format!(
        "Proxy Gate 版本不兼容：{}。当前适配基础为 Gate 0.2.x + PGCP/1",
        candidate.version.as_deref().unwrap_or("未知版本")
      ));
    }
    let source = normalized_file(pool_path)?;
    let inspected = inspect_pool_with_exe(Path::new(&candidate.path), &source)?;
    if inspected.entries.is_empty() {
      return Err("所选代理池没有可用的本机入口".to_string());
    }

    let destination = self.exe_path();
    if !same_path(
      &destination.display().to_string(),
      &self.data_dir.join(EXE_FILE).display().to_string(),
    ) {
      return Err(format!(
        "当前 Gate 路径被环境变量重定向到 {}，请移除覆盖后再使用向导",
        destination.display()
      ));
    }
    let gate_was_running = self.is_running();
    let desired_running = keep_running || gate_was_running;
    let transaction = self.prepare_setup_transaction(
      &candidate,
      &source,
      &destination,
      gate_was_running,
      desired_running,
    )?;
    let apply_result = (|| {
      if gate_was_running {
        self.stop_locked()?;
      }
      self.commit_setup_transaction(&transaction)?;
      if desired_running {
        self.start_locked()?;
      } else {
        self.stop_locked()?;
      }
      self.mark_setup_transaction_committed(&transaction)?;
      self.cleanup_setup_transaction(&transaction)?;
      Ok(())
    })();
    if let Err(error) = apply_result {
      let recovery = self.recover_pending_setup_locked();
      if let Err(recovery_error) = recovery {
        return Err(format!(
          "{error}。自动恢复也失败，已保留事务日志并在下次启动继续恢复：{recovery_error}"
        ));
      }
      return Err(error);
    }
    Ok(self.setup_snapshot())
  }

  pub fn recover_pending_setup(&self) -> Result<bool, String> {
    let _operation = self.lock_operation()?;
    self.recover_pending_setup_locked()
  }

  fn lock_operation(&self) -> Result<OperationGuard<'_>, String> {
    let local = self
      .operation
      .lock()
      .map_err(|_| "Proxy Gate 进程内操作锁不可用".to_string())?;
    let cross_process = self.acquire_cross_process_operation()?;
    Ok(OperationGuard {
      _local: local,
      _cross_process: cross_process,
    })
  }

  #[cfg(windows)]
  fn acquire_cross_process_operation(&self) -> Result<CrossProcessOperationGuard, String> {
    use sha2::{Digest, Sha256};
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, WAIT_ABANDONED, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{CreateMutexW, WaitForSingleObject};

    let digest = Sha256::digest(path_key(&self.data_dir).as_bytes());
    let suffix = digest
      .iter()
      .take(12)
      .map(|byte| format!("{byte:02x}"))
      .collect::<String>();
    let name = format!("Local\\MultiAgentAccountManager-ProxyGate-{suffix}");
    let wide_name = name
      .encode_utf16()
      .chain(std::iter::once(0))
      .collect::<Vec<_>>();
    let handle = unsafe { CreateMutexW(None, false, PCWSTR(wide_name.as_ptr())) }
      .map_err(|error| format!("无法创建 Proxy Gate 跨进程操作锁：{error}"))?;
    let wait_timeout_ms = PROCESS_START_TIMEOUT.as_millis().min(u32::MAX as u128) as u32;
    let wait = unsafe { WaitForSingleObject(handle, wait_timeout_ms) };
    if wait == WAIT_OBJECT_0 || wait == WAIT_ABANDONED {
      Ok(CrossProcessOperationGuard { handle })
    } else {
      unsafe {
        let _ = CloseHandle(handle);
      }
      Err(format!(
        "等待 Proxy Gate 跨进程操作锁超时（{} 秒），可能有另一个叠号实例正在安装或恢复",
        PROCESS_START_TIMEOUT.as_secs()
      ))
    }
  }

  #[cfg(not(windows))]
  fn acquire_cross_process_operation(&self) -> Result<CrossProcessOperationGuard, String> {
    Ok(CrossProcessOperationGuard)
  }

  fn prepare_setup_transaction(
    &self,
    candidate: &ProxyGateExecutableCandidate,
    source: &Path,
    destination: &Path,
    gate_was_running: bool,
    desired_running: bool,
  ) -> Result<ProxyGateSetupTransaction, String> {
    let transaction_root = self.data_dir.join(SETUP_TRANSACTION_DIR);
    fs::create_dir_all(&transaction_root).map_err(|error| {
      format!(
        "无法创建 Proxy Gate 安装事务目录 {}：{error}",
        transaction_root.display()
      )
    })?;
    let nonce = SystemTime::now()
      .duration_since(UNIX_EPOCH)
      .unwrap_or_default()
      .as_nanos();
    let transaction_id = format!("{}-{nonce}", std::process::id());
    let root = transaction_root.join(&transaction_id);
    fs::create_dir(&root).map_err(|error| format!("无法创建本次 Proxy Gate 安装事务：{error}"))?;
    let result = (|| {
      let backup = root.join("backup");
      let staged = root.join("staged");
      fs::create_dir_all(&backup)
        .and_then(|_| fs::create_dir_all(&staged))
        .map_err(|error| format!("无法创建 Proxy Gate 安装事务子目录：{error}"))?;

      let exe_backup =
        backup_optional_file(destination, &backup.join(EXE_FILE), "Proxy Gate 可执行文件")?;
      let config_backup = backup_optional_file(
        &self.config_path(),
        &backup.join(CONFIG_FILE),
        "Proxy Gate 配置",
      )?;
      let pool_source_backup = backup_optional_file(
        &self.data_dir.join(PROXY_POOL_SOURCE_FILE),
        &backup.join(PROXY_POOL_SOURCE_FILE),
        "代理池来源配置",
      )?;

      fs::copy(Path::new(&candidate.path), staged.join(EXE_FILE))
        .map_err(|error| format!("无法暂存 Proxy Gate 可执行文件：{error}"))?;
      sync_file(&staged.join(EXE_FILE))
        .map_err(|error| format!("无法同步 Proxy Gate 可执行文件事务暂存：{error}"))?;

      let mut config = if self.config_path().is_file() {
        read_config(&self.config_path()).unwrap_or_else(|_| default_gate_config())
      } else {
        default_gate_config()
      };
      config.pool_path = Some(source.to_path_buf());
      write_json_file_from_value(&staged.join(CONFIG_FILE), &config)?;
      write_json_file_from_value(
        &staged.join(PROXY_POOL_SOURCE_FILE),
        &ProxyPoolSource {
          version: 1,
          source_path: source.display().to_string(),
        },
      )?;

      let transaction = ProxyGateSetupTransaction {
        schema_version: SETUP_TRANSACTION_SCHEMA_VERSION,
        transaction_id: transaction_id.clone(),
        phase: "prepared".to_string(),
        gate_was_running,
        desired_running,
        exe_backup,
        config_backup,
        pool_source_backup,
      };
      save_json_file(&self.setup_transaction_journal_path(), &transaction)?;
      Ok(transaction)
    })();
    if result.is_err() {
      let _ = fs::remove_dir_all(&root);
    }
    result
  }

  fn commit_setup_transaction(
    &self,
    transaction: &ProxyGateSetupTransaction,
  ) -> Result<(), String> {
    self.validate_setup_transaction(transaction)?;
    let root = self.setup_transaction_root(&transaction.transaction_id);
    let staged = root.join("staged");
    for (file_name, target) in self.setup_transaction_targets() {
      crate::safe_updater::replace_file_atomic(&staged.join(file_name), &target)
        .map_err(|error| format!("无法提交 Proxy Gate 安装文件 {}：{error}", target.display()))?;
    }
    Ok(())
  }

  fn mark_setup_transaction_committed(
    &self,
    transaction: &ProxyGateSetupTransaction,
  ) -> Result<(), String> {
    let mut committed = transaction.clone();
    committed.phase = "committed".to_string();
    save_json_file(&self.setup_transaction_journal_path(), &committed)
  }

  fn recover_pending_setup_locked(&self) -> Result<bool, String> {
    let journal_path = self.setup_transaction_journal_path();
    if !journal_path.exists() {
      return Ok(false);
    }
    let overrides = active_environment_overrides();
    if !overrides.is_empty() {
      return Err(format!(
                "存在待恢复的 Proxy Gate 安装事务，但代理路径环境变量已覆盖目标位置：{}。请移除覆盖后重新启动",
                overrides.join(" | ")
            ));
    }
    let bytes = fs::read(&journal_path).map_err(|error| {
      format!(
        "无法读取待恢复的 Proxy Gate 安装事务 {}：{error}",
        journal_path.display()
      )
    })?;
    let transaction: ProxyGateSetupTransaction = serde_json::from_slice(&bytes)
      .map_err(|error| format!("Proxy Gate 安装事务格式无效：{error}"))?;
    self.validate_setup_transaction(&transaction)?;

    match transaction.phase.as_str() {
      "prepared" => {
        self.validate_setup_backups(&transaction)?;
        self
          .stop_locked()
          .map_err(|error| format!("恢复 Proxy Gate 安装事务前无法停止 Gate：{error}"))?;
        self.rollback_setup_transaction(&transaction)?;
        if transaction.gate_was_running {
          self
            .start_locked()
            .map_err(|error| format!("安装事务已回滚，但无法恢复原 Gate：{error}"))?;
        }
      }
      "committed" => {
        if transaction.desired_running {
          self
            .start_locked()
            .map_err(|error| format!("已完成安装事务，但无法启动 Gate：{error}"))?;
        } else {
          self
            .stop_locked()
            .map_err(|error| format!("已完成安装事务，但无法保持 Gate 停止：{error}"))?;
        }
      }
      other => {
        return Err(format!("未知的 Proxy Gate 安装事务阶段：{other}"));
      }
    }
    self.cleanup_setup_transaction(&transaction)?;
    Ok(true)
  }

  fn rollback_setup_transaction(
    &self,
    transaction: &ProxyGateSetupTransaction,
  ) -> Result<(), String> {
    self.validate_setup_transaction(transaction)?;
    let root = self.setup_transaction_root(&transaction.transaction_id);
    let backup = root.join("backup");
    let mut errors = Vec::new();
    for (file_name, target, existed) in [
      (EXE_FILE, self.exe_path(), transaction.exe_backup.as_ref()),
      (
        CONFIG_FILE,
        self.config_path(),
        transaction.config_backup.as_ref(),
      ),
      (
        PROXY_POOL_SOURCE_FILE,
        self.data_dir.join(PROXY_POOL_SOURCE_FILE),
        transaction.pool_source_backup.as_ref(),
      ),
    ] {
      if let Err(error) = restore_optional_file(&target, &backup.join(file_name), existed) {
        errors.push(error);
      }
    }
    if errors.is_empty() {
      Ok(())
    } else {
      Err(format!(
        "Proxy Gate 安装事务回滚未完成：{}",
        errors.join(" | ")
      ))
    }
  }

  fn validate_setup_backups(&self, transaction: &ProxyGateSetupTransaction) -> Result<(), String> {
    let root = self.setup_transaction_root(&transaction.transaction_id);
    let backup = root.join("backup");
    for (file_name, fingerprint) in [
      (EXE_FILE, transaction.exe_backup.as_ref()),
      (CONFIG_FILE, transaction.config_backup.as_ref()),
      (
        PROXY_POOL_SOURCE_FILE,
        transaction.pool_source_backup.as_ref(),
      ),
    ] {
      if let Some(fingerprint) = fingerprint {
        verify_file_fingerprint(&backup.join(file_name), fingerprint)?;
      }
    }
    Ok(())
  }

  fn cleanup_setup_transaction(
    &self,
    transaction: &ProxyGateSetupTransaction,
  ) -> Result<(), String> {
    let journal_path = self.setup_transaction_journal_path();
    match fs::remove_file(&journal_path) {
      Ok(()) => {}
      Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
      Err(error) => {
        return Err(format!(
          "无法清理 Proxy Gate 安装事务日志 {}，已保留完整事务目录供下次恢复：{error}",
          journal_path.display()
        ));
      }
    }
    let _ = fs::remove_dir_all(self.setup_transaction_root(&transaction.transaction_id));
    Ok(())
  }

  fn validate_setup_transaction(
    &self,
    transaction: &ProxyGateSetupTransaction,
  ) -> Result<(), String> {
    if transaction.schema_version != SETUP_TRANSACTION_SCHEMA_VERSION {
      return Err(format!(
        "不支持的 Proxy Gate 安装事务版本 {}",
        transaction.schema_version
      ));
    }
    if transaction.transaction_id.is_empty()
      || !transaction
        .transaction_id
        .chars()
        .all(|character| character.is_ascii_alphanumeric() || character == '-')
    {
      return Err("Proxy Gate 安装事务标识无效".to_string());
    }
    if transaction.phase != "prepared" && transaction.phase != "committed" {
      return Err(format!(
        "未知的 Proxy Gate 安装事务阶段：{}",
        transaction.phase
      ));
    }
    Ok(())
  }

  fn setup_transaction_journal_path(&self) -> PathBuf {
    self.data_dir.join(SETUP_TRANSACTION_FILE)
  }

  fn setup_transaction_root(&self, transaction_id: &str) -> PathBuf {
    self
      .data_dir
      .join(SETUP_TRANSACTION_DIR)
      .join(transaction_id)
  }

  fn setup_transaction_targets(&self) -> [(String, PathBuf); 3] {
    [
      (EXE_FILE.to_string(), self.exe_path()),
      (CONFIG_FILE.to_string(), self.config_path()),
      (
        PROXY_POOL_SOURCE_FILE.to_string(),
        self.data_dir.join(PROXY_POOL_SOURCE_FILE),
      ),
    ]
  }

  pub fn probe_setup(&self, exe_path: &str, pool_path: &str) -> ProxyGateProbeSnapshot {
    let mut snapshot = ProxyGateProbeSnapshot {
      available: false,
      error: None,
      revision: String::new(),
      entries: Vec::new(),
    };
    let candidate = self
      .discover_gate_candidates()
      .into_iter()
      .find(|candidate| same_path(&candidate.path, exe_path));
    let Some(candidate) = candidate else {
      snapshot.error =
        Some("请从自动发现的 Gate 程序候选中选择，不接受未发现的可执行文件".to_string());
      return snapshot;
    };
    if !candidate.compatible {
      snapshot.error = Some(format!(
        "Proxy Gate 版本不兼容：{}。当前适配基础为 Gate 0.2.x + PGCP/1",
        candidate.version.as_deref().unwrap_or("未知版本")
      ));
      return snapshot;
    }
    let source = match normalized_file(pool_path) {
      Ok(source) => source,
      Err(error) => {
        snapshot.error = Some(error);
        return snapshot;
      }
    };
    match probe_pool_with_exe(Path::new(&candidate.path), &source, &self.data_dir) {
      Ok(parsed) => {
        apply_probe_output(&mut snapshot, parsed);
      }
      Err(error) => {
        snapshot.error = Some(error);
      }
    }
    snapshot
  }

  pub fn probe_selected_pool_source(
    &self,
    raw_source_path: &str,
  ) -> Result<ProxyGateProbeSnapshot, String> {
    let source = normalized_file(raw_source_path)?;
    let snapshot = self.snapshot();
    if !snapshot.available {
      return Err(snapshot
        .error
        .unwrap_or_else(|| "Proxy Gate 当前不可用".to_string()));
    }
    let selected = snapshot
      .pool_path
      .as_deref()
      .ok_or_else(|| "PROXY_GATE_SOURCE_NOT_SELECTED: 请先在配置向导中明确选择代理池来源".to_string())?;
    if !same_path(selected, source.to_string_lossy().as_ref()) {
      return Err(
        "PROXY_GATE_SOURCE_NOT_ACTIVE: 批量迁移来源必须与 Gate 当前已生效的 sidecar.yaml 一致；请先应用配置向导"
          .to_string(),
      );
    }
    let parsed = probe_pool_with_exe(&self.exe_path(), &source, &self.data_dir)?;
    let mut probe = ProxyGateProbeSnapshot {
      available: false,
      error: None,
      revision: String::new(),
      entries: Vec::new(),
    };
    apply_probe_output(&mut probe, parsed);
    Ok(probe)
  }

  pub fn is_running(&self) -> bool {
    self.live_descriptor().is_ok()
  }

  pub fn snapshot(&self) -> ProxyGateSnapshot {
    let Ok(_operation) = self.lock_operation() else {
      let exe_path = self.exe_path();
      let config_path = self.config_path();
      return ProxyGateSnapshot {
        available: false,
        running: false,
        error: Some("Proxy Gate 操作锁不可用".to_string()),
        exe_path: exe_path.display().to_string(),
        config_path: config_path.display().to_string(),
        pool_path: None,
        entries: Vec::new(),
        assignments: Vec::new(),
        status: None,
      };
    };
    let exe_path = self.exe_path();
    let config_path = self.config_path();
    let mut snapshot = ProxyGateSnapshot {
      available: exe_path.is_file(),
      running: false,
      error: None,
      exe_path: exe_path.display().to_string(),
      config_path: config_path.display().to_string(),
      pool_path: None,
      entries: Vec::new(),
      assignments: Vec::new(),
      status: None,
    };

    if !exe_path.is_file() {
      snapshot.error = Some(format!(
        "未找到 Proxy Gate 可执行文件：{}。可通过 PROXY_GATE_EXE 指定路径。",
        exe_path.display()
      ));
      return snapshot;
    }

    let config = match self.ensure_config() {
      Ok(config) => config,
      Err(error) => {
        snapshot.available = false;
        snapshot.error = Some(error);
        return snapshot;
      }
    };
    snapshot.pool_path = config
      .pool_path
      .as_ref()
      .map(|path| path.display().to_string());

    let live_descriptor = match self.live_descriptor() {
      Ok(descriptor) => {
        snapshot.running = true;
        Some(descriptor)
      }
      Err(error) => {
        if self.control_descriptor_path().exists() {
          snapshot.error = Some(error);
        }
        None
      }
    };

    let mut protocol_status = None;
    let mut inspected = None;
    if let Some(descriptor) = live_descriptor.as_ref() {
      match self.rpc_call(
        descriptor,
        "system.snapshot",
        Map::new(),
        CONTROL_READ_TIMEOUT,
      ) {
        Ok(value) => match serde_json::from_value::<SystemSnapshotOutput>(value) {
          Ok(output) => protocol_status = Some(output.status),
          Err(error) => {
            snapshot.error = Some(format!("Proxy Gate 系统快照格式无效：{error}"));
          }
        },
        Err(error) => {
          snapshot.error = Some(error);
        }
      }
      match self.rpc_call(descriptor, "pool.inspect", Map::new(), CONTROL_READ_TIMEOUT) {
        Ok(value) => match serde_json::from_value::<PoolSnapshotOutput>(value) {
          Ok(output) => inspected = Some(output),
          Err(error) => {
            snapshot.error = Some(format!("Proxy Gate 代理池快照格式无效：{error}"));
          }
        },
        Err(error) => {
          snapshot.error = Some(error);
        }
      }
    }

    if inspected.is_none() {
      match self.inspect_pool_via_cli() {
        Ok(output) => inspected = Some(output),
        Err(error) => {
          snapshot.available = false;
          snapshot.error.get_or_insert(error);
          snapshot.assignments = assignments_without_pool(&config);
          return snapshot;
        }
      }
    }

    let inspected = inspected.expect("inspection is populated above");
    if snapshot.pool_path.is_none() {
      snapshot.pool_path = inspected.source_path.clone();
    }
    let status = protocol_status.or_else(|| self.read_status());
    snapshot.entries = entries_from_pool(&inspected, status.as_ref());
    snapshot.assignments =
      assignments_from_config_and_status(&config, &inspected.entries, status.as_ref());
    snapshot.status = status;
    snapshot
  }

  pub fn diagnose(&self, accounts: &[ProxyGateAccountRef]) -> ProxyGateDiagnostics {
    let exe_path = self.exe_path();
    let config_path = self.config_path();
    let exe_exists = exe_path.is_file();
    let config_exists = config_path.is_file();
    let mut report = ProxyGateDiagnostics {
      checked_at_ms: unix_time_ms(),
      healthy: false,
      running: false,
      control_available: false,
      control_instance_id: None,
      exe_path: exe_path.display().to_string(),
      exe_exists,
      config_path: config_path.display().to_string(),
      config_exists,
      pool_path: None,
      pool_exists: false,
      pool_revision: None,
      entry_count: 0,
      available_entry_count: 0,
      assignment_count: 0,
      orphan_assignment_count: 0,
      missing_binding_count: 0,
      orphan_account_ids: Vec::new(),
      orphan_assignments: Vec::new(),
      missing_binding_account_ids: Vec::new(),
      items: Vec::new(),
    };

    if !exe_exists {
      push_diagnostic(
        &mut report,
        "GATE_EXE_MISSING",
        "error",
        "未找到 Proxy Gate",
        Some(format!("检查路径：{}", exe_path.display())),
        Some("重新运行安装脚本，或通过 PROXY_GATE_EXE 指定程序路径。"),
      );
      return report;
    }
    if !config_exists {
      push_diagnostic(
        &mut report,
        "GATE_CONFIG_MISSING",
        "error",
        "未找到 Proxy Gate 配置",
        Some(format!("检查路径：{}", config_path.display())),
        Some("重新运行安装脚本并选择代理池。"),
      );
      return report;
    }

    let config = match read_config(&config_path) {
      Ok(config) => config,
      Err(error) => {
        push_diagnostic(
          &mut report,
          "GATE_CONFIG_INVALID",
          "error",
          "Proxy Gate 配置无效",
          Some(error),
          Some("修复或重新生成 proxy-gate.json。"),
        );
        return report;
      }
    };
    report.pool_path = config
      .pool_path
      .clone()
      .or_else(|| self.selected_pool_path())
      .map(|path| path.display().to_string());
    report.pool_exists = report
      .pool_path
      .as_deref()
      .is_some_and(|path| Path::new(path).is_file());
    if report.pool_path.is_none() {
      push_diagnostic(
        &mut report,
        "POOL_PATH_MISSING",
        "error",
        "尚未选择代理池",
        Some("Proxy Gate 配置中没有 sidecar.yaml 路径。".to_string()),
        Some("在账号代理设置中选择现有代理池文件。"),
      );
    } else if !report.pool_exists {
      let pool_path_detail = report.pool_path.clone();
      push_diagnostic(
        &mut report,
        "POOL_FILE_MISSING",
        "error",
        "代理池文件不存在",
        pool_path_detail,
        Some("确认机场订阅同步任务仍在写入原路径，或重新选择代理池。"),
      );
    }

    let descriptor = match self.live_descriptor() {
      Ok(descriptor) => {
        report.running = true;
        report.control_available = true;
        report.control_instance_id = Some(descriptor.instance_id.clone());
        Some(descriptor)
      }
      Err(error) => {
        push_diagnostic(
          &mut report,
          "CONTROL_UNREACHABLE",
          "error",
          "Proxy Gate 控制面不可用",
          Some(error),
          Some("启动 Proxy Gate 后重新运行诊断。"),
        );
        None
      }
    };

    let disk_status = self.read_status();
    let (status, status_error) = match descriptor.as_ref() {
      Some(descriptor) => {
        match self.rpc_call(descriptor, "status.get", Map::new(), CONTROL_READ_TIMEOUT) {
          Ok(value) => match serde_json::from_value::<ProxyGateStatus>(value) {
            Ok(status) => (Some(status), None),
            Err(error) => (disk_status, Some(format!("实时状态回包格式无效：{error}"))),
          },
          Err(error) => (disk_status, Some(format!("实时状态读取失败：{error}"))),
        }
      }
      None => (disk_status, None),
    };
    if let Some(error) = status_error.as_ref() {
      let (severity, detail, hint) = if status.is_some() {
        (
          "warning",
          format!("{error}，已回退读取磁盘状态，结果可能不是实时值。"),
          "控制面恢复了状态接口后重新诊断。",
        )
      } else {
        (
          "error",
          format!("{error}，并且没有可用的磁盘状态。"),
          "重启 Proxy Gate 后重新诊断。",
        )
      };
      push_diagnostic(
        &mut report,
        "STATUS_SOURCE_FALLBACK",
        severity,
        "无法读取实时 Gate 状态",
        Some(detail),
        Some(hint),
      );
    }

    let (inspected, inspect_error) = match descriptor.as_ref() {
      Some(descriptor) => {
        match self.rpc_call(descriptor, "pool.inspect", Map::new(), CONTROL_READ_TIMEOUT) {
          Ok(value) => match serde_json::from_value::<PoolSnapshotOutput>(value) {
            Ok(inspected) => (Some(inspected), None),
            Err(error) => {
              let fallback = self.inspect_pool_via_cli();
              let detail = match fallback.as_ref() {
                Ok(_) => {
                  format!("实时代理池回包格式无效：{error}，已回退 CLI 检查。")
                }
                Err(cli_error) => {
                  format!("实时代理池回包格式无效：{error}；CLI 回退也失败：{cli_error}")
                }
              };
              (fallback.ok(), Some(detail))
            }
          },
          Err(error) => {
            let fallback = self.inspect_pool_via_cli();
            let detail = match fallback.as_ref() {
              Ok(_) => format!("实时代理池检查失败：{error}，已回退 CLI 检查。"),
              Err(cli_error) => {
                format!("实时代理池检查失败：{error}；CLI 回退也失败：{cli_error}")
              }
            };
            (fallback.ok(), Some(detail))
          }
        }
      }
      None => (self.inspect_pool_via_cli().ok(), None),
    };

    if inspected.is_some() {
      if let Some(error) = inspect_error.as_ref() {
        push_diagnostic(
          &mut report,
          "POOL_INSPECT_FALLBACK",
          "warning",
          "代理池实时检查已降级",
          Some(error.clone()),
          Some("重新启动 Proxy Gate，并重新运行诊断确认实时控制面恢复。"),
        );
      }
    }
    if let Some(inspected) = inspected.as_ref() {
      report.pool_revision = Some(inspected.revision.clone());
      report.entry_count = inspected.entries.len();
      let entries = entries_from_pool(inspected, status.as_ref());
      report.available_entry_count = entries
        .iter()
        .filter(|entry| entry.health.as_deref() == Some("available"))
        .count();
      if inspected.entries.is_empty() {
        push_diagnostic(
          &mut report,
          "POOL_EMPTY",
          "error",
          "代理池没有可用入口",
          Some(format!("revision={}", inspected.revision)),
          Some("等待订阅更新完成，再重新检测代理池。"),
        );
      }
    } else if report.pool_exists {
      let pool_path_detail = report.pool_path.clone();
      push_diagnostic(
        &mut report,
        "POOL_INSPECT_FAILED",
        "error",
        "无法读取代理池内容",
        inspect_error.clone().or(pool_path_detail),
        Some("检查 sidecar.yaml 格式，并重新启动 Proxy Gate。"),
      );
    }

    let assignments = if let Some(inspected) = inspected.as_ref() {
      assignments_from_config_and_status(&config, &inspected.entries, status.as_ref())
    } else {
      assignments_without_pool(&config)
    };
    report.assignment_count = assignments.len();
    let account_report =
      analyze_gate_accounts(accounts, &assignments, config.port_start, config.port_end);
    report.orphan_assignment_count = account_report.orphan_account_ids.len();
    report.missing_binding_count = account_report.missing_binding_account_ids.len();
    report.orphan_account_ids = account_report.orphan_account_ids.clone();
    report.orphan_assignments = account_report.orphan_assignments.clone();
    report.missing_binding_account_ids = account_report.missing_binding_account_ids.clone();

    if !account_report.orphan_account_ids.is_empty() {
      push_diagnostic(
        &mut report,
        "ASSIGNMENT_ORPHANED",
        "warning",
        "发现孤立 Proxy Gate 绑定",
        Some(join_account_ids(&account_report.orphan_account_ids)),
        Some("这些账号已不存在，确认后可在后续修复流程中解绑。"),
      );
    }
    if !account_report.missing_binding_account_ids.is_empty() {
      push_diagnostic(
        &mut report,
        "BINDING_MISSING",
        "error",
        "账号使用 Gate 端点但没有绑定",
        Some(join_account_ids(
          &account_report.missing_binding_account_ids,
        )),
        Some("打开对应账号的代理设置并重新选择 Proxy Gate 入口。"),
      );
    }
    if !account_report.endpoint_mismatch_account_ids.is_empty() {
      push_diagnostic(
        &mut report,
        "BINDING_ENDPOINT_MISMATCH",
        "error",
        "账号端点与 Gate 绑定不一致",
        Some(join_account_ids(
          &account_report.endpoint_mismatch_account_ids,
        )),
        Some("重新绑定账号，使 accounts.json 与 Gate 使用同一本地端点。"),
      );
    }
    if !account_report.invalid_binding_account_ids.is_empty() {
      push_diagnostic(
        &mut report,
        "BINDING_FINGERPRINT_DRIFT",
        "error",
        "代理入口定义已变化",
        Some(join_account_ids(
          &account_report.invalid_binding_account_ids,
        )),
        Some("重新选择入口并确认绑定，旧隧道会保持阻断。"),
      );
    }
    if !account_report.unavailable_account_ids.is_empty() {
      push_diagnostic(
        &mut report,
        "UPSTREAM_UNAVAILABLE",
        "warning",
        "部分绑定当前不可用",
        Some(join_account_ids(&account_report.unavailable_account_ids)),
        Some("等待代理上游恢复后重新检测，账号会保持 fail-closed。"),
      );
    }
    if !account_report.duplicate_port_account_ids.is_empty() {
      push_diagnostic(
        &mut report,
        "ASSIGNMENT_PORT_DUPLICATE",
        "error",
        "多个账号占用了同一 Gate 端口",
        Some(join_account_ids(&account_report.duplicate_port_account_ids)),
        Some("解除冲突绑定后重新分配入口。"),
      );
    }
    if !account_report.out_of_range_port_account_ids.is_empty() {
      push_diagnostic(
        &mut report,
        "ASSIGNMENT_PORT_OUT_OF_RANGE",
        "error",
        "Gate 绑定端口超出配置范围",
        Some(join_account_ids(
          &account_report.out_of_range_port_account_ids,
        )),
        Some("重新绑定账号以分配配置范围内的端口。"),
      );
    }

    if report.running {
      if let Ok(descriptor) = self.read_control_descriptor() {
        report.control_instance_id = Some(descriptor.instance_id);
      }
    }
    report.healthy = !report.items.iter().any(|item| item.severity == "error");
    report
  }

  pub fn proxy_pool_diff(&self, accounts: &[ProxyGateAccountRef]) -> ProxyPoolRevisionDiff {
    let checked_at_ms = unix_time_ms();
    let _operation = match self.lock_operation() {
      Ok(operation) => operation,
      Err(error) => {
        return unavailable_pool_diff(checked_at_ms, None, error, None);
      }
    };
    let (store, cache_error) = match self.read_proxy_pool_revision_store() {
      Ok(store) => (store, None),
      Err(error) => (
        ProxyPoolRevisionStore {
          schema_version: PROXY_POOL_REVISION_SCHEMA_VERSION,
          last_observed: None,
          confirmed: None,
        },
        Some(error),
      ),
    };
    let (config, inspected) = match self.inspect_pool_for_revision_locked() {
      Ok(result) => result,
      Err(error) => {
        return unavailable_pool_diff(checked_at_ms, Some(store), error, cache_error);
      }
    };
    let current = proxy_pool_revision_record(&inspected, checked_at_ms);
    let confirmed = store.confirmed.clone();
    let source_changed = confirmed
      .as_ref()
      .is_some_and(|baseline| !same_path(&baseline.source_path, &current.source_path));
    let (mut added, mut removed, mut changed) = if let Some(baseline) = confirmed.as_ref() {
      compute_proxy_pool_diff(&baseline.entries, &current.entries)
    } else {
      (Vec::new(), Vec::new(), Vec::new())
    };
    if source_changed {
      let mut unknown = (Vec::new(), Vec::new(), Vec::new());
      if let Some(baseline) = confirmed.as_ref() {
        unknown = compute_proxy_pool_diff(&baseline.entries, &current.entries);
      }
      added = unknown.0;
      removed = unknown.1;
      changed = unknown.2;
    }
    let mut affected_account_ids = proxy_pool_affected_account_ids(
      &config,
      &current.entries,
      accounts,
      confirmed.as_ref(),
      &current.source_path,
    );
    sort_strings(&mut affected_account_ids);
    let has_changes =
      source_changed || !added.is_empty() || !removed.is_empty() || !changed.is_empty();
    let status = if confirmed.is_none() {
      "initial"
    } else if source_changed {
      "source_changed"
    } else if has_changes || !affected_account_ids.is_empty() {
      "changed"
    } else {
      "unchanged"
    };

    let mut store = store;
    store.schema_version = PROXY_POOL_REVISION_SCHEMA_VERSION;
    store.last_observed = Some(current.clone());
    let cache_error = cache_error.or_else(|| {
      self
        .save_proxy_pool_revision_store(&store)
        .err()
        .map(|error| format!("无法保存代理池观察快照：{error}"))
    });
    let can_confirm_revision = affected_account_ids.is_empty() && cache_error.is_none();
    ProxyPoolRevisionDiff {
      checked_at_ms,
      status: status.to_string(),
      current_revision: Some(current.revision.clone()),
      confirmed_revision: confirmed.as_ref().map(|item| item.revision.clone()),
      last_observed_revision: Some(current.revision),
      source_path: Some(current.source_path),
      confirmed_source_path: confirmed.as_ref().map(|item| item.source_path.clone()),
      confirmed_at_ms: confirmed.as_ref().map(|item| item.captured_at_ms),
      last_observed_at_ms: Some(checked_at_ms),
      entries_added: added,
      entries_removed: removed,
      entries_changed: changed,
      can_confirm_revision,
      affected_account_ids,
      has_changes,
      error: None,
      cache_error,
    }
  }

  pub fn confirm_proxy_pool_revision(
    &self,
    revision: &str,
    accounts: &[ProxyGateAccountRef],
  ) -> Result<ProxyPoolRevisionDiff, String> {
    let checked_at_ms = unix_time_ms();
    let _operation = self.lock_operation()?;
    let (config, inspected) = self.inspect_pool_for_revision_locked()?;
    if revision.trim() != inspected.revision {
      return Err(
        "PROXY_POOL_REVISION_CHANGED: 代理池在确认期间已更新，请重新检测后再确认".to_string(),
      );
    }
    let current = proxy_pool_revision_record(&inspected, checked_at_ms);
    let mut store = self.read_proxy_pool_revision_store()?;
    let mut affected_account_ids = proxy_pool_affected_account_ids(
      &config,
      &current.entries,
      accounts,
      store.confirmed.as_ref(),
      &current.source_path,
    );
    sort_strings(&mut affected_account_ids);
    if !affected_account_ids.is_empty() {
      return Err(format!(
        "PROXY_POOL_ACCOUNTS_PENDING: 仍有 {} 个账号绑定需要逐账号重新选择或确认：{}",
        affected_account_ids.len(),
        join_account_ids(&affected_account_ids)
      ));
    }
    store.schema_version = PROXY_POOL_REVISION_SCHEMA_VERSION;
    store.last_observed = Some(current.clone());
    store.confirmed = Some(current.clone());
    self.save_proxy_pool_revision_store(&store)?;
    Ok(ProxyPoolRevisionDiff {
      checked_at_ms,
      status: "unchanged".to_string(),
      current_revision: Some(current.revision.clone()),
      confirmed_revision: Some(current.revision.clone()),
      last_observed_revision: Some(current.revision),
      source_path: Some(current.source_path.clone()),
      confirmed_source_path: Some(current.source_path),
      confirmed_at_ms: Some(checked_at_ms),
      last_observed_at_ms: Some(checked_at_ms),
      entries_added: Vec::new(),
      entries_removed: Vec::new(),
      entries_changed: Vec::new(),
      affected_account_ids: Vec::new(),
      has_changes: false,
      can_confirm_revision: false,
      error: None,
      cache_error: None,
    })
  }

  pub fn preflight(&self, provider_id: &str, uuid: &str) -> Result<(), String> {
    let snapshot = self.snapshot();
    if !snapshot.available {
      return Err(
        snapshot
          .error
          .unwrap_or_else(|| "Proxy Gate 当前不可用".to_string()),
      );
    }
    if !snapshot.running {
      return Err("Proxy Gate 未运行，已阻止打开账号".to_string());
    }
    let account_id = gate_account_id(provider_id, uuid);
    let assignment = snapshot
      .assignments
      .iter()
      .find(|item| item.account_id == account_id)
      .ok_or_else(|| "账号没有有效的 Proxy Gate 绑定，已阻止打开".to_string())?;
    if !assignment.binding_valid {
      return Err("Proxy Gate 入口定义已变化，请重新确认绑定".to_string());
    }
    if assignment.allowed != Some(true) {
      return Err(
        assignment
          .error
          .clone()
          .unwrap_or_else(|| "Proxy Gate 上游不可用，已阻止打开账号".to_string()),
      );
    }
    Ok(())
  }

  pub fn status(&self) -> Result<Option<ProxyGateStatus>, String> {
    if let Ok(descriptor) = self.live_descriptor() {
      let value = self.rpc_call(&descriptor, "status.get", Map::new(), CONTROL_READ_TIMEOUT)?;
      return serde_json::from_value(value)
        .map(Some)
        .map_err(|error| format!("Proxy Gate 状态格式无效：{error}"));
    }
    Ok(self.read_status())
  }

  pub fn probe_pool(&self) -> ProxyGateProbeSnapshot {
    let _operation = match self.lock_operation() {
      Ok(operation) => operation,
      Err(error) => {
        return ProxyGateProbeSnapshot {
          available: false,
          error: Some(error),
          revision: String::new(),
          entries: Vec::new(),
        };
      }
    };
    let mut snapshot = ProxyGateProbeSnapshot {
      available: false,
      error: None,
      revision: String::new(),
      entries: Vec::new(),
    };
    if !self.exe_path().is_file() {
      snapshot.error = Some(format!(
        "未找到 Proxy Gate 可执行文件：{}。可通过 PROXY_GATE_EXE 指定路径。",
        self.exe_path().display()
      ));
      return snapshot;
    }
    if let Err(error) = self.start_locked() {
      snapshot.error = Some(error);
      return snapshot;
    }
    let descriptor = match self.live_descriptor() {
      Ok(descriptor) => descriptor,
      Err(error) => {
        snapshot.error = Some(error);
        return snapshot;
      }
    };
    let value = match self.rpc_call(&descriptor, "pool.probe", Map::new(), CONTROL_PROBE_TIMEOUT) {
      Ok(value) => value,
      Err(error) => {
        snapshot.error = Some(error);
        return snapshot;
      }
    };
    let parsed = match serde_json::from_value::<ProbeOutput>(value) {
      Ok(parsed) => parsed,
      Err(error) => {
        snapshot.error = Some(format!("Proxy Gate 健康检测结果格式无效：{error}"));
        return snapshot;
      }
    };
    let entries_by_id = parsed
      .entries
      .iter()
      .map(|entry| (entry.id.as_str(), entry))
      .collect::<HashMap<_, _>>();
    snapshot.entries = parsed
      .health
      .into_iter()
      .filter_map(|health| {
        let entry = entries_by_id.get(health.entry_id.as_str()).copied()?;
        Some(ProxyGateProbeEntry {
          entry_id: entry.id.clone(),
          display_name: entry.label.clone(),
          r#type: proxy_type(&entry.proxy_url),
          proxy_url: entry.proxy_url.clone(),
          fingerprint: entry.fingerprint.clone(),
          duplicate_count: entry.duplicate_count,
          chain_depth: None,
          health: health.status,
          latency_ms: health.latency_ms,
          message: health.message,
        })
      })
      .collect();
    snapshot.entries.sort_by(|left, right| {
      health_rank(Some(&left.health))
        .cmp(&health_rank(Some(&right.health)))
        .then_with(|| left.latency_ms.cmp(&right.latency_ms))
        .then_with(|| left.entry_id.cmp(&right.entry_id))
    });
    snapshot.revision = parsed.revision;
    snapshot.available = true;
    snapshot
  }

  pub fn start(&self) -> Result<(), String> {
    let _operation = self.lock_operation()?;
    self.start_locked()
  }

  fn start_locked(&self) -> Result<(), String> {
    if self.live_descriptor().is_ok() {
      self.reap_managed_child();
      return Ok(());
    }
    self.reap_managed_child();

    let exe_path = self.exe_path();
    if !exe_path.is_file() {
      return Err(format!(
        "未找到 Proxy Gate 可执行文件：{}。可通过 PROXY_GATE_EXE 指定路径。",
        exe_path.display()
      ));
    }
    self.ensure_config()?;
    let config_path = self.config_path();
    let mut command = Command::new(&exe_path);
    command
      .arg("--config")
      .arg(&config_path)
      .arg("run")
      .stdin(Stdio::null())
      .stdout(Stdio::null())
      .stderr(Stdio::null());
    if let Some(parent) = config_path.parent() {
      command.current_dir(parent);
    }
    configure_hidden_process(&mut command);
    let mut child = command
      .spawn()
      .map_err(|error| format!("无法启动 Proxy Gate：{}（{error}）", exe_path.display()))?;

    let deadline = Instant::now() + PROCESS_START_TIMEOUT;
    loop {
      if let Ok(Some(status)) = child.try_wait() {
        return Err(format!("Proxy Gate 启动后立即退出：{status}"));
      }
      if self.live_descriptor().is_ok() {
        let mut managed = self
          .managed_child
          .lock()
          .map_err(|_| "Proxy Gate 进程状态锁不可用".to_string())?;
        *managed = Some(child);
        return Ok(());
      }
      if Instant::now() >= deadline {
        let _ = child.kill();
        let _ = child.wait();
        return Err(format!(
          "Proxy Gate 未能在 {} 秒内建立 PGCP/1 控制面",
          PROCESS_START_TIMEOUT.as_secs()
        ));
      }
      std::thread::sleep(Duration::from_millis(100));
    }
  }

  pub fn stop(&self) -> Result<(), String> {
    let _operation = self.lock_operation()?;
    self.stop_locked()
  }

  fn stop_locked(&self) -> Result<(), String> {
    let live_descriptor = self.live_descriptor().ok();
    let shutdown_result = live_descriptor.as_ref().map(|descriptor| {
      self.rpc_call(
        descriptor,
        "system.shutdown",
        Map::new(),
        CONTROL_READ_TIMEOUT,
      )
    });
    let shutdown_error = shutdown_result
      .as_ref()
      .and_then(|result| result.as_ref().err().cloned());

    if live_descriptor.is_some() {
      let deadline = Instant::now() + PROCESS_STOP_TIMEOUT;
      while Instant::now() < deadline && self.live_descriptor().is_ok() {
        std::thread::sleep(Duration::from_millis(100));
      }
    }

    let controlled_process_stopped = self.live_descriptor().is_err();
    let managed_child_running = self.managed_child_is_running();
    if managed_child_running {
      self.kill_managed_child()?;
    } else if !controlled_process_stopped {
      let detail =
        shutdown_error.unwrap_or_else(|| "Proxy Gate 在 shutdown 后仍未退出".to_string());
      return Err(format!(
        "无法停止由其他进程运行的 Proxy Gate：{detail}。已避免强制结束外部进程"
      ));
    }
    self.reap_managed_child();
    Ok(())
  }

  pub fn assign(
    &self,
    provider_id: &str,
    uuid: &str,
    entry_id: &str,
  ) -> Result<ProxyGateAssignment, String> {
    let _operation = self.lock_operation()?;
    self.start_locked()?;
    let descriptor = self.require_live_descriptor()?;
    self.assign_with_descriptor(&descriptor, provider_id, uuid, entry_id, None)
  }

  pub fn assign_for_migration(
    &self,
    provider_id: &str,
    uuid: &str,
    entry_id: &str,
    expected_pool_source_path: &str,
    expected_pool_revision: &str,
    expected_target_fingerprint: &str,
  ) -> Result<ProxyGateAssignment, String> {
    let _operation = self.lock_operation()?;
    let source = normalized_file(expected_pool_source_path)?;
    let config = read_config(&self.config_path())?;
    let Some(configured_source) = config.pool_path.as_deref() else {
      return Err(
        "PROXY_GATE_SOURCE_NOT_SELECTED: 请先在配置向导中明确选择代理池来源".to_string(),
      );
    };
    if !same_path(
      configured_source.to_string_lossy().as_ref(),
      source.to_string_lossy().as_ref(),
    ) {
      return Err(
        "PROXY_GATE_SOURCE_CHANGED: Gate 当前生效的代理池来源已变化，请重新生成预检计划"
          .to_string(),
      );
    }
    let account_id = gate_account_id(provider_id, uuid);
    if config
      .assignments
      .iter()
      .any(|assignment| assignment.account_id == account_id)
    {
      return Err(
        "PROXY_GATE_BINDING_EXISTS: 账号在计划生成后已有 Gate 绑定，请重新诊断".to_string(),
      );
    }
    let inspected = inspect_pool_with_exe(&self.exe_path(), &source)?;
    if inspected.revision != expected_pool_revision {
      return Err(
        "PROXY_POOL_REVISION_CHANGED: 代理池 revision 已变化，请重新生成预检计划".to_string(),
      );
    }
    let target = inspected
      .entries
      .iter()
      .find(|entry| entry.id == entry_id)
      .ok_or_else(|| "PROXY_GATE_ENTRY_MISSING: 目标入口已不在当前代理池".to_string())?;
    if target.fingerprint != expected_target_fingerprint {
      return Err(
        "PROXY_GATE_ENTRY_CHANGED: 目标入口 fingerprint 已变化，请重新生成预检计划".to_string(),
      );
    }
    self.start_locked()?;
    let descriptor = self.require_live_descriptor()?;
    self.assign_with_descriptor(
      &descriptor,
      provider_id,
      uuid,
      entry_id,
      Some(json!({
        "pool": {
          "sourcePath": source.to_string_lossy(),
          "revision": expected_pool_revision,
        },
        "assignment": null
      })),
    )
  }

  pub fn reassign(
    &self,
    provider_id: &str,
    uuid: &str,
    entry_id: &str,
    precondition: &ProxyGateReassignPrecondition,
  ) -> Result<ProxyGateAssignment, String> {
    let _operation = self.lock_operation()?;
    self.start_locked()?;
    let descriptor = self.require_live_descriptor()?;
    self.assign_with_descriptor(
      &descriptor,
      provider_id,
      uuid,
      entry_id,
      Some(json!({
        "pool": {
          "sourcePath": precondition.pool_source_path,
          "revision": precondition.pool_revision,
        },
        "assignment": {
          "entryId": precondition.entry_id,
          "fingerprint": precondition.fingerprint,
          "port": precondition.port,
        }
      })),
    )
  }

  pub fn require_assignment_precondition_capability(&self) -> Result<(), String> {
    let _operation = self.lock_operation()?;
    self.start_locked()?;
    let descriptor = self.require_live_descriptor()?;
    let capabilities = self
      .probe_control_hello(&descriptor)
      .map_err(|error| error.message)?;
    if capabilities.contains(ASSIGNMENT_PRECONDITION_V1) {
      Ok(())
    } else {
      Err(
        "PROXY_GATE_PRECONDITION_UNSUPPORTED: 当前 Gate 不支持带旧绑定校验的原子重绑，请升级 Gate"
          .to_string(),
      )
    }
  }

  fn assign_with_descriptor(
    &self,
    descriptor: &ControlDescriptor,
    provider_id: &str,
    uuid: &str,
    entry_id: &str,
    precondition: Option<Value>,
  ) -> Result<ProxyGateAssignment, String> {
    if provider_id.trim().is_empty() || uuid.trim().is_empty() {
      return Err("providerId 和 uuid 不能为空".to_string());
    }
    if entry_id.trim().is_empty() {
      return Err("请选择一个代理池入口".to_string());
    }
    let account_id = gate_account_id(provider_id, uuid);
    let mut params = Map::new();
    params.insert("accountId".to_string(), Value::String(account_id.clone()));
    params.insert(
      "entryId".to_string(),
      Value::String(entry_id.trim().to_string()),
    );
    if let Some(precondition) = precondition.as_ref() {
      params.insert("precondition".to_string(), precondition.clone());
    }
    let required_capabilities = if precondition.is_some() {
      vec![ASSIGNMENT_UNIQUE_V1, ASSIGNMENT_PRECONDITION_V1]
    } else {
      vec![ASSIGNMENT_UNIQUE_V1]
    };
    let value = self.rpc_call_with_required_capabilities(
      descriptor,
      "assignment.assign",
      params,
      CONTROL_PROBE_TIMEOUT,
      &required_capabilities,
    )?;
    let output: AssignOutput = serde_json::from_value(value)
      .map_err(|error| format!("Proxy Gate 绑定结果格式无效：{error}"))?;
    assignment_from_runtime(&output.assignment).ok_or_else(|| {
      format!(
        "Proxy Gate 已执行绑定，但无法解析账号 {} 的结果",
        account_id
      )
    })
  }

  pub fn unassign(&self, provider_id: &str, uuid: &str) -> Result<(), String> {
    let _operation = self.lock_operation()?;
    if provider_id.trim().is_empty() || uuid.trim().is_empty() {
      return Err("providerId 和 uuid 不能为空".to_string());
    }
    self.start_locked()?;
    let descriptor = self.require_live_descriptor()?;
    let account_id = gate_account_id(provider_id, uuid);
    let mut params = Map::new();
    params.insert("accountId".to_string(), Value::String(account_id));
    self.rpc_call(
      &descriptor,
      "assignment.unassign",
      params,
      CONTROL_READ_TIMEOUT,
    )?;
    Ok(())
  }

  pub fn cleanup_orphan(
    &self,
    expected: &ProxyGateOrphanCleanupExpectation,
  ) -> Result<ProxyGateOrphanCleanupResult, String> {
    let _operation = self.lock_operation()?;
    if expected.account_id.trim().is_empty()
      || expected.entry_id.trim().is_empty()
      || expected.fingerprint.trim().is_empty()
      || expected.endpoint.trim().is_empty()
      || expected.control_instance_id.trim().is_empty()
    {
      return Err("孤儿绑定清理参数不完整，已拒绝写入".to_string());
    }
    let descriptor = self.require_live_descriptor()?;
    if descriptor.instance_id != expected.control_instance_id {
      return Err(
        "PROXY_GATE_ORPHAN_STALE: Gate 实例已变化，请重新诊断后再确认清理".to_string(),
      );
    }
    let mut params = Map::new();
    params.insert(
      "accountId".to_string(),
      Value::String(expected.account_id.clone()),
    );
    params.insert(
      "precondition".to_string(),
      json!({
        "entryId": expected.entry_id,
        "fingerprint": expected.fingerprint,
        "port": expected.port,
        "endpoint": expected.endpoint,
        "instanceId": expected.control_instance_id,
      }),
    );
    let value = self.rpc_call_with_required_capability(
      &descriptor,
      "assignment.unassign",
      params,
      CONTROL_READ_TIMEOUT,
      Some(ASSIGNMENT_UNASSIGN_PRECONDITION_V1),
    )?;
    let output: UnassignOutput = serde_json::from_value(value)
      .map_err(|error| format!("Proxy Gate 孤儿绑定清理结果格式无效：{error}"))?;
    if output.account_id != expected.account_id {
      return Err(
        "PROXY_GATE_ORPHAN_STALE: Gate 返回的 accountId 与确认目标不一致，已停止处理".to_string(),
      );
    }
    let status = match output.outcome.as_str() {
      "cleaned" if output.removed => "cleaned",
      "already_absent" if !output.removed => "already_absent",
      _ => {
        return Err(format!(
          "Proxy Gate 孤儿绑定清理结果不一致：outcome={}, removed={}",
          output.outcome, output.removed
        ))
      }
    };
    Ok(ProxyGateOrphanCleanupResult {
      status: status.to_string(),
      account_id: output.account_id,
      removed: output.removed,
      control_instance_id: descriptor.instance_id,
      message: if output.removed {
        "孤立绑定已清理；其他账号绑定保持不变。".to_string()
      } else {
        "目标孤立绑定已不存在；其他账号绑定未修改。".to_string()
      },
    })
  }

  pub fn set_pool_source(&self, source_path: &str) -> Result<(), String> {
    let _operation = self.lock_operation()?;
    let source = if source_path.trim().is_empty() {
      let discovered = self.discovered_pool_paths()?;
      match discovered.as_slice() {
        [] => return Err("Proxy Gate 未自动发现 sidecar.yaml，请手工选择代理池来源".to_string()),
        [source] => source.clone(),
        _ => {
          return Err(format!(
            "自动发现多个代理池，请手工选择一个：{}",
            discovered
              .iter()
              .map(|path| path.display().to_string())
              .collect::<Vec<_>>()
              .join(" | ")
          ))
        }
      }
    } else {
      normalized_file(source_path)?
    };
    self.configure_pool_source(&source)?;
    self.start_locked()?;
    let descriptor = self.require_live_descriptor()?;
    let mut params = Map::new();
    params.insert(
      "sourcePath".to_string(),
      Value::String(source.display().to_string()),
    );
    self.rpc_call(&descriptor, "pool.setSource", params, CONTROL_READ_TIMEOUT)?;
    self.save_pool_selection(&source)?;
    Ok(())
  }

  fn configure_pool_source(&self, source: &Path) -> Result<(), String> {
    let path = self.config_path();
    let mut config = if path.exists() {
      read_config(&path)?
    } else {
      default_gate_config()
    };
    config.pool_path = Some(source.to_path_buf());
    save_json_file(&path, &config)
  }

  fn require_live_descriptor(&self) -> Result<ControlDescriptor, String> {
    self
      .live_descriptor()
      .map_err(|error| format!("Proxy Gate PGCP/1 控制面不可用：{error}"))
  }

  fn live_descriptor(&self) -> Result<ControlDescriptor, String> {
    for attempt in 0..2 {
      let descriptor = self.read_control_descriptor()?;
      match self.probe_control_hello(&descriptor) {
        Ok(_) => return Ok(descriptor),
        Err(error) if attempt == 0 && error.retryable_transport => {
          std::thread::sleep(CONTROL_RETRY_DELAY);
          continue;
        }
        Err(error) => return Err(error.message),
      }
    }
    unreachable!("the descriptor retry loop always returns")
  }

  fn read_control_descriptor(&self) -> Result<ControlDescriptor, String> {
    let path = self.control_descriptor_path();
    let bytes = fs::read(&path)
      .map_err(|_| format!("无法读取 Proxy Gate 控制描述文件：{}", path.display()))?;
    let descriptor: ControlDescriptor = serde_json::from_slice(&bytes)
      .map_err(|_| format!("Proxy Gate 控制描述文件格式无效：{}", path.display()))?;
    descriptor.validate()?;
    Ok(descriptor)
  }

  fn probe_control_hello(
    &self,
    descriptor: &ControlDescriptor,
  ) -> Result<HashSet<String>, ControlCallError> {
    let mut stream = connect_control(descriptor)?;
    write_json_line(
      &mut stream,
      &json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "system.hello",
        "params": hello_params(descriptor),
      }),
    )?;
    let mut reader = BufReader::new(stream);
    let response = read_response(&mut reader, 1)?;
    let protocol = response
      .get("protocol")
      .and_then(Value::as_str)
      .unwrap_or_default();
    let instance_id = response
      .get("instanceId")
      .and_then(Value::as_str)
      .unwrap_or_default();
    if protocol != "PGCP/1" || instance_id != descriptor.instance_id {
      return Err(ControlCallError::protocol(
        "Proxy Gate 控制面 hello 身份不匹配",
      ));
    }
    Ok(control_hello_capabilities(&response))
  }

  fn rpc_call(
    &self,
    descriptor: &ControlDescriptor,
    method: &str,
    params: Map<String, Value>,
    timeout: Duration,
  ) -> Result<Value, String> {
    self.rpc_call_with_required_capability(descriptor, method, params, timeout, None)
  }

  fn rpc_call_with_required_capability(
    &self,
    descriptor: &ControlDescriptor,
    method: &str,
    params: Map<String, Value>,
    timeout: Duration,
    required_capability: Option<&str>,
  ) -> Result<Value, String> {
    let required_capabilities = required_capability.into_iter().collect::<Vec<_>>();
    self.rpc_call_with_required_capabilities(
      descriptor,
      method,
      params,
      timeout,
      &required_capabilities,
    )
  }

  fn rpc_call_with_required_capabilities(
    &self,
    descriptor: &ControlDescriptor,
    method: &str,
    params: Map<String, Value>,
    timeout: Duration,
    required_capabilities: &[&str],
  ) -> Result<Value, String> {
    let read_timeout = timeout.max(CONTROL_READ_TIMEOUT);
    self.rpc_call_with_timeout_and_retry(
      descriptor,
      method,
      params,
      read_timeout,
      required_capabilities,
    )
  }

  fn rpc_call_with_timeout_and_retry(
    &self,
    descriptor: &ControlDescriptor,
    method: &str,
    params: Map<String, Value>,
    read_timeout: Duration,
    required_capabilities: &[&str],
  ) -> Result<Value, String> {
    let mut current_descriptor = descriptor.clone();
    let mut retried = false;
    loop {
      match self.rpc_call_once(
        &current_descriptor,
        method,
        params.clone(),
        read_timeout,
        required_capabilities,
      ) {
        Ok(value) => return Ok(value),
        Err(error)
          if is_read_only_control_method(method)
            && !retried
            && error.retryable_transport =>
        {
          retried = true;
          std::thread::sleep(CONTROL_RETRY_DELAY);
          current_descriptor = self.read_control_descriptor().map_err(|refresh_error| {
            format!(
              "{}；重连前刷新 Proxy Gate 控制描述失败：{refresh_error}",
              error.message
            )
          })?;
        }
        Err(error) => return Err(error.message),
      }
    }
  }

  fn rpc_call_once(
    &self,
    descriptor: &ControlDescriptor,
    method: &str,
    params: Map<String, Value>,
    read_timeout: Duration,
    required_capabilities: &[&str],
  ) -> Result<Value, ControlCallError> {
    descriptor
      .validate()
      .map_err(ControlCallError::protocol)?;
    if !matches!(
      method,
      "system.snapshot"
        | "status.get"
        | "pool.inspect"
        | "pool.probe"
        | "pool.setSource"
        | "assignment.assign"
        | "assignment.unassign"
        | "system.shutdown"
    ) {
      return Err(ControlCallError::protocol(format!(
        "PGCP/1 客户端不接受未知方法：{method}"
      )));
    }
    let mut stream = connect_control(descriptor)?;
    write_json_line(
      &mut stream,
      &json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "system.hello",
        "params": hello_params(descriptor),
      }),
    )?;
    let mut reader = BufReader::new(stream);
    let hello = read_response(&mut reader, 1)?;
    let protocol = hello
      .get("protocol")
      .and_then(Value::as_str)
      .unwrap_or_default();
    let instance_id = hello
      .get("instanceId")
      .and_then(Value::as_str)
      .unwrap_or_default();
    if protocol != "PGCP/1" || instance_id != descriptor.instance_id {
      return Err(ControlCallError::protocol(
        "Proxy Gate 控制面 hello 身份不匹配",
      ));
    }
    let capabilities = control_hello_capabilities(&hello);
    if let Some(required) = required_capabilities
      .iter()
      .find(|required| !capabilities.contains(**required))
    {
      return Err(ControlCallError::protocol(if *required == ASSIGNMENT_PRECONDITION_V1 {
        "PROXY_GATE_PRECONDITION_UNSUPPORTED: 当前 Gate 不支持带旧绑定校验的原子重绑，请升级 Gate"
          .to_string()
      } else if *required == ASSIGNMENT_UNASSIGN_PRECONDITION_V1 {
        "PROXY_GATE_PRECONDITION_UNSUPPORTED: 当前 Gate 不支持带旧绑定校验的原子解绑，请升级 Gate"
          .to_string()
      } else {
        format!(
          "PROXY_GATE_UNIQUE_ASSIGNMENT_UNSUPPORTED: 当前 Gate 不支持代理出口硬去重（缺少 {required}），请升级 Gate"
        )
      }));
    }

    reader
      .get_mut()
      .set_read_timeout(Some(read_timeout))
      .map_err(|error| {
        ControlCallError::protocol(format!("无法设置 Proxy Gate 控制面读取超时：{error}"))
      })?;
    write_json_line(
      reader.get_mut(),
      &json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": method,
        "params": params,
      }),
    )?;
    read_response(&mut reader, 2)
  }

  fn inspect_pool_for_revision_locked(&self) -> Result<(GateConfig, PoolSnapshotOutput), String> {
    let config_path = self.config_path();
    if !config_path.is_file() {
      return Err(format!(
        "无法检查代理池周更：Proxy Gate 配置不存在：{}",
        config_path.display()
      ));
    }
    let config = read_config(&config_path)?;
    if config
      .pool_path
      .as_ref()
      .map_or(true, |path| !path.is_file())
    {
      return Err("无法检查代理池周更：当前代理池来源不存在".to_string());
    }
    let live_error = self.live_descriptor().ok().map(|descriptor| {
      self
        .rpc_call(
          &descriptor,
          "pool.inspect",
          Map::new(),
          CONTROL_READ_TIMEOUT,
        )
        .and_then(|value| {
          serde_json::from_value::<PoolSnapshotOutput>(value)
            .map_err(|error| format!("Proxy Gate 代理池快照格式无效：{error}"))
        })
    });
    let inspected = match live_error {
      Some(Ok(inspected)) => inspected,
      Some(Err(error)) => self
        .inspect_pool_via_cli()
        .map_err(|fallback_error| format!("{error}；CLI 回退检查代理池也失败：{fallback_error}"))?,
      None => self.inspect_pool_via_cli()?,
    };
    if inspected.entries.len() > MAX_PROXY_POOL_DIFF_ENTRIES {
      return Err(format!(
        "代理池入口数量 {} 超过周更检测上限 {}",
        inspected.entries.len(),
        MAX_PROXY_POOL_DIFF_ENTRIES
      ));
    }
    if inspected.entries.is_empty() {
      return Err("代理池当前没有入口，已保留上次成功观察和确认基线".to_string());
    }
    if inspected
      .source_path
      .as_deref()
      .map_or(true, |path| path.trim().is_empty())
    {
      return Err("Proxy Gate 代理池快照缺少来源路径，已保留上次成功观察".to_string());
    }
    Ok((config, inspected))
  }

  fn read_proxy_pool_revision_store(&self) -> Result<ProxyPoolRevisionStore, String> {
    let path = self.data_dir.join(PROXY_POOL_REVISION_FILE);
    if !path.exists() {
      return Ok(ProxyPoolRevisionStore {
        schema_version: PROXY_POOL_REVISION_SCHEMA_VERSION,
        last_observed: None,
        confirmed: None,
      });
    }
    let metadata =
      fs::metadata(&path).map_err(|error| format!("无法读取代理池 revision 文件信息：{error}"))?;
    if metadata.len() > MAX_PROXY_POOL_REVISION_BYTES {
      return Err(format!(
        "代理池 revision 文件超过 {} MiB，已拒绝读取",
        MAX_PROXY_POOL_REVISION_BYTES / 1024 / 1024
      ));
    }
    let bytes =
      fs::read(&path).map_err(|error| format!("无法读取代理池 revision 文件：{error}"))?;
    let store: ProxyPoolRevisionStore = serde_json::from_slice(&bytes)
      .map_err(|error| format!("代理池 revision 文件格式无效：{error}"))?;
    if store.schema_version != PROXY_POOL_REVISION_SCHEMA_VERSION {
      return Err(format!(
        "不支持的代理池 revision 文件版本 {}",
        store.schema_version
      ));
    }
    for record in [store.last_observed.as_ref(), store.confirmed.as_ref()]
      .into_iter()
      .flatten()
    {
      if record.entries.len() > MAX_PROXY_POOL_DIFF_ENTRIES {
        return Err(format!(
          "代理池 revision 快照入口数超过上限 {}",
          MAX_PROXY_POOL_DIFF_ENTRIES
        ));
      }
    }
    Ok(store)
  }

  fn save_proxy_pool_revision_store(&self, store: &ProxyPoolRevisionStore) -> Result<(), String> {
    let encoded = serde_json::to_vec_pretty(store)
      .map_err(|error| format!("无法序列化代理池 revision 文件：{error}"))?;
    if encoded.len() as u64 > MAX_PROXY_POOL_REVISION_BYTES {
      return Err(format!(
        "代理池 revision 文件将超过 {} MiB，已拒绝写入",
        MAX_PROXY_POOL_REVISION_BYTES / 1024 / 1024
      ));
    }
    save_json_file(&self.data_dir.join(PROXY_POOL_REVISION_FILE), store)
  }

  fn inspect_pool_via_cli(&self) -> Result<PoolSnapshotOutput, String> {
    let output = self.run_gate(&["inspect", "--json"])?;
    serde_json::from_str(&output)
      .map_err(|error| format!("Proxy Gate 返回的代理池 JSON 无效：{error}"))
  }

  fn run_gate(&self, args: &[&str]) -> Result<String, String> {
    let exe_path = self.exe_path();
    if !exe_path.is_file() {
      return Err(format!(
        "未找到 Proxy Gate 可执行文件：{}",
        exe_path.display()
      ));
    }
    let config_path = self.config_path();
    let mut command = Command::new(&exe_path);
    command.arg("--config").arg(&config_path).args(args);
    if let Some(parent) = config_path.parent() {
      command.current_dir(parent);
    }
    configure_hidden_process(&mut command);
    let output = command
      .output()
      .map_err(|error| format!("无法运行 Proxy Gate：{error}"))?;
    if !output.status.success() {
      let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
      let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
      let detail = if !stderr.is_empty() { stderr } else { stdout };
      return Err(if detail.is_empty() {
        format!("Proxy Gate 命令失败：{}", output.status)
      } else {
        format!("Proxy Gate 命令失败：{detail}")
      });
    }
    String::from_utf8(output.stdout).map_err(|_| "Proxy Gate 输出不是有效 UTF-8".to_string())
  }

  fn discover_gate_candidates(&self) -> Vec<ProxyGateExecutableCandidate> {
    let current = self.exe_path();
    let mut candidates = Vec::<(PathBuf, String)>::new();
    if let Some(raw) = std::env::var_os(EXE_OVERRIDE) {
      candidates.push((PathBuf::from(raw), "环境变量 PROXY_GATE_EXE".to_string()));
    }
    candidates.push((self.data_dir.join(EXE_FILE), "叠号应用数据目录".to_string()));
    for root in discovery_roots() {
      for relative in [
        "proxy-gate/target/release/proxy-gate.exe",
        "proxy-gate/target/x86_64-pc-windows-msvc/release/proxy-gate.exe",
        "proxy-gate/target/x86_64-pc-windows-gnu/release/proxy-gate.exe",
        "proxy-gate/dist/proxy-gate-windows-x64/proxy-gate.exe",
      ] {
        candidates.push((root.join(relative), "仓库内 Gate 构建".to_string()));
      }
    }

    let mut seen = HashSet::<String>::new();
    let mut result = candidates
      .into_iter()
      .filter_map(|(path, source)| {
        if !path.is_file() {
          return None;
        }
        let canonical = fs::canonicalize(&path).unwrap_or(path);
        let key = path_key(&canonical);
        if !seen.insert(key) {
          return None;
        }
        let version = read_gate_version(&canonical).ok();
        let compatible = version.as_deref().is_some_and(is_supported_gate_version);
        Some(ProxyGateExecutableCandidate {
          current: same_path(
            &canonical.display().to_string(),
            &current.display().to_string(),
          ),
          path: canonical.display().to_string(),
          source,
          version,
          protocol_version: None,
          compatible,
          modified_at_ms: file_modified_at_ms(&canonical),
        })
      })
      .collect::<Vec<_>>();
    result.sort_by(|left, right| {
      right
        .current
        .cmp(&left.current)
        .then(right.compatible.cmp(&left.compatible))
        .then(left.source.cmp(&right.source))
        .then(left.path.cmp(&right.path))
    });
    result
  }

  fn discover_pool_candidates(&self, inspection_exe: Option<&Path>) -> Vec<ProxyPoolCandidate> {
    let selected = self.selected_pool_path();
    let configured = self
      .config_path()
      .is_file()
      .then(|| read_config(&self.config_path()).ok())
      .flatten()
      .and_then(|config| config.pool_path);
    let mut candidates = Vec::<(PathBuf, String)>::new();
    if let Some(raw) = std::env::var_os(POOL_OVERRIDE) {
      candidates.push((
        PathBuf::from(raw),
        "环境变量 DIEHAO_PROXY_POOL_FILE".to_string(),
      ));
    }
    if let Some(path) = selected.clone() {
      candidates.push((path, "已保存的代理池来源".to_string()));
    }
    if let Some(path) = configured {
      candidates.push((path, "Gate 配置中的代理池".to_string()));
    }
    if let Some(exe) = inspection_exe {
      if let Ok(discovered) = self.discovered_pool_paths_for_exe(exe) {
        candidates.extend(
          discovered
            .into_iter()
            .map(|path| (path, "Gate 自动发现的 sidecar.yaml".to_string())),
        );
      }
    }

    let mut seen = HashSet::<String>::new();
    candidates
      .into_iter()
      .filter_map(|(path, source)| {
        let canonical = fs::canonicalize(&path).ok()?;
        if !canonical.is_file() || !seen.insert(path_key(&canonical)) {
          return None;
        }
        let inspected = inspection_exe.map(|exe| inspect_pool_with_exe(exe, &canonical));
        let (entry_count, revision, error) = match inspected {
          Some(Ok(output)) => (Some(output.entries.len()), Some(output.revision), None),
          Some(Err(error)) => (None, None, Some(error)),
          None => (
            None,
            None,
            Some("没有可用的 Gate 程序来解析该代理池".to_string()),
          ),
        };
        Some(ProxyPoolCandidate {
          selected: selected.as_ref().is_some_and(|selected| {
            same_path(
              &selected.display().to_string(),
              &canonical.display().to_string(),
            )
          }),
          path: canonical.display().to_string(),
          source,
          entry_count,
          revision,
          modified_at_ms: file_modified_at_ms(&canonical),
          error,
        })
      })
      .collect()
  }

  fn discovered_pool_paths_for_exe(&self, exe_path: &Path) -> Result<Vec<PathBuf>, String> {
    let output = run_gate_with_config(
      exe_path,
      &self.config_path(),
      &["discover"],
      SETUP_COMMAND_TIMEOUT,
    )?;
    output
      .lines()
      .map(str::trim)
      .filter(|line| !line.is_empty() && *line != "未发现 sidecar.yaml")
      .map(normalized_file)
      .collect()
  }

  fn ensure_config(&self) -> Result<GateConfig, String> {
    let path = self.config_path();
    if path.exists() {
      return read_config(&path);
    }
    let mut config = default_gate_config();
    config.pool_path = self.selected_pool_path().or_else(|| {
      self
        .discovered_pool_paths()
        .ok()
        .and_then(|sources| (sources.len() == 1).then(|| sources[0].clone()))
    });
    save_json_file(&path, &config)?;
    Ok(config)
  }

  fn selected_pool_path(&self) -> Option<PathBuf> {
    if let Some(raw) = std::env::var_os(POOL_OVERRIDE) {
      return normalized_file(PathBuf::from(raw).to_string_lossy().as_ref()).ok();
    }
    let path = self.data_dir.join(PROXY_POOL_SOURCE_FILE);
    let bytes = fs::read(path).ok()?;
    let selection: ProxyPoolSource = serde_json::from_slice(&bytes).ok()?;
    if selection.version != 1 {
      return None;
    }
    normalized_file(&selection.source_path).ok()
  }

  fn save_pool_selection(&self, source: &Path) -> Result<(), String> {
    save_json_file(
      &self.data_dir.join(PROXY_POOL_SOURCE_FILE),
      &ProxyPoolSource {
        version: 1,
        source_path: source.display().to_string(),
      },
    )
  }

  fn read_status(&self) -> Option<ProxyGateStatus> {
    let path = self.status_path();
    let bytes = fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
  }

  fn discovered_pool_paths(&self) -> Result<Vec<PathBuf>, String> {
    let output = self.run_gate(&["discover"])?;
    output
      .lines()
      .map(str::trim)
      .filter(|line| !line.is_empty() && *line != "未发现 sidecar.yaml")
      .map(normalized_file)
      .collect()
  }

  fn managed_child_is_running(&self) -> bool {
    let Ok(mut managed) = self.managed_child.lock() else {
      return false;
    };
    let Some(child) = managed.as_mut() else {
      return false;
    };
    match child.try_wait() {
      Ok(None) => true,
      Ok(Some(_)) | Err(_) => {
        *managed = None;
        false
      }
    }
  }

  fn reap_managed_child(&self) {
    let Ok(mut managed) = self.managed_child.lock() else {
      return;
    };
    let Some(child) = managed.as_mut() else {
      return;
    };
    match child.try_wait() {
      Ok(Some(_)) | Err(_) => {
        *managed = None;
      }
      Ok(None) => {}
    }
  }

  fn kill_managed_child(&self) -> Result<(), String> {
    let mut managed = self
      .managed_child
      .lock()
      .map_err(|_| "Proxy Gate 进程状态锁不可用".to_string())?;
    let Some(mut child) = managed.take() else {
      return Ok(());
    };
    if let Ok(Some(_)) = child.try_wait() {
      return Ok(());
    }
    child
      .kill()
      .map_err(|_| "无法结束本进程启动的 Proxy Gate".to_string())?;
    let _ = child.wait();
    Ok(())
  }

  fn exe_path(&self) -> PathBuf {
    std::env::var_os(EXE_OVERRIDE)
      .map(PathBuf::from)
      .unwrap_or_else(|| self.data_dir.join(EXE_FILE))
  }

  fn config_path(&self) -> PathBuf {
    std::env::var_os(CONFIG_OVERRIDE)
      .map(PathBuf::from)
      .unwrap_or_else(|| self.data_dir.join(CONFIG_FILE))
  }

  fn status_path(&self) -> PathBuf {
    self.config_path().with_file_name(STATUS_FILE)
  }

  fn control_descriptor_path(&self) -> PathBuf {
    self.config_path().with_file_name(CONTROL_FILE)
  }
}

impl Drop for ProxyGateAdapter {
  fn drop(&mut self) {
    // The managed process intentionally outlives this adapter so account traffic
    // is not cut when the management window is recreated. Users stop it explicitly.
  }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ControlDescriptor {
  schema_version: u64,
  protocol_version: u64,
  transport: String,
  host: String,
  port: u16,
  token: String,
  instance_id: String,
  pid: u32,
  started_at_ms: u64,
}

impl ControlDescriptor {
  fn validate(&self) -> Result<(), String> {
    if self.schema_version != CONTROL_SCHEMA_VERSION
      || self.protocol_version != CONTROL_PROTOCOL_VERSION
    {
      return Err(format!(
        "不支持的 PGCP 描述版本 schema={} protocol={}",
        self.schema_version, self.protocol_version
      ));
    }
    if self.transport != "tcp-jsonl" || self.host != "127.0.0.1" || self.port == 0 {
      return Err("Proxy Gate 控制面必须使用 127.0.0.1 TCP JSON Lines".to_string());
    }
    if !is_lower_hex(&self.token, 64) || !is_lower_hex(&self.instance_id, 32) {
      return Err("Proxy Gate 控制描述中的 token 或 instanceId 格式无效".to_string());
    }
    if self.pid == 0 || self.started_at_ms == 0 {
      return Err("Proxy Gate 控制描述中的进程身份无效".to_string());
    }
    Ok(())
  }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProxyPoolSource {
  version: u32,
  source_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GateConfig {
  version: u32,
  pool_path: Option<PathBuf>,
  listen_host: String,
  port_start: u16,
  port_end: u16,
  health_target: String,
  health_interval_seconds: u64,
  allow_handshake_only: bool,
  #[serde(default)]
  assignments: Vec<GateConfigAssignment>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GateConfigAssignment {
  account_id: String,
  entry_id: String,
  fingerprint: String,
  label: String,
  port: u16,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PoolSnapshotOutput {
  source_path: Option<String>,
  revision: String,
  entries: Vec<PoolEntry>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PoolEntry {
  id: String,
  label: String,
  proxy_url: String,
  fingerprint: String,
  #[serde(default = "default_duplicate_count")]
  duplicate_count: usize,
}

fn default_duplicate_count() -> usize {
  1
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProbeOutput {
  revision: String,
  entries: Vec<PoolEntry>,
  health: Vec<ListHealthEntry>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListHealthEntry {
  entry_id: String,
  status: String,
  latency_ms: u64,
  message: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SystemSnapshotOutput {
  status: ProxyGateStatus,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AssignOutput {
  assignment: ProxyGateRuntimeAssignment,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UnassignOutput {
  account_id: String,
  removed: bool,
  outcome: String,
}

fn read_config(path: &Path) -> Result<GateConfig, String> {
  let bytes =
    fs::read(path).map_err(|_| format!("无法读取 Proxy Gate 配置：{}", path.display()))?;
  let config: GateConfig = serde_json::from_slice(&bytes)
    .map_err(|_| format!("Proxy Gate 配置格式无效：{}", path.display()))?;
  if config.version != 1 {
    return Err(format!("不支持的 Proxy Gate 配置版本 {}", config.version));
  }
  if config.listen_host != "127.0.0.1" && config.listen_host != "::1" {
    return Err("Proxy Gate 只允许监听本机回环地址".to_string());
  }
  if config.port_start > config.port_end {
    return Err("Proxy Gate 端口范围无效".to_string());
  }
  Ok(config)
}

fn save_json_file<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
  if let Some(parent) = path.parent() {
    fs::create_dir_all(parent)
      .map_err(|_| format!("无法创建 Proxy Gate 配置目录：{}", parent.display()))?;
  }
  let bytes =
    serde_json::to_vec_pretty(value).map_err(|_| "无法序列化 Proxy Gate 配置".to_string())?;
  let nonce = SystemTime::now()
    .duration_since(UNIX_EPOCH)
    .unwrap_or_default()
    .as_nanos();
  let temp = path.with_extension(format!("json.{}-{nonce}.tmp", std::process::id()));
  {
    let mut file = fs::OpenOptions::new()
      .create(true)
      .truncate(true)
      .write(true)
      .open(&temp)
      .map_err(|error| format!("无法创建 Proxy Gate 临时配置：{error}"))?;
    file
      .write_all(&bytes)
      .and_then(|_| file.sync_all())
      .map_err(|error| format!("无法写入并同步 Proxy Gate 临时配置：{error}"))?;
  }
  crate::safe_updater::replace_file_atomic(&temp, path).map_err(|error| {
    let _ = fs::remove_file(&temp);
    format!("无法原子保存 Proxy Gate 配置：{error}")
  })
}

fn write_json_file_from_value<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
  if let Some(parent) = path.parent() {
    fs::create_dir_all(parent)
      .map_err(|error| format!("无法创建事务暂存目录 {}：{error}", parent.display()))?;
  }
  let bytes =
    serde_json::to_vec_pretty(value).map_err(|_| "无法序列化 Proxy Gate 事务文件".to_string())?;
  let mut file = fs::OpenOptions::new()
    .create(true)
    .truncate(true)
    .write(true)
    .open(path)
    .map_err(|error| format!("无法创建事务暂存文件 {}：{error}", path.display()))?;
  file
    .write_all(&bytes)
    .map_err(|error| format!("无法写入事务暂存文件 {}：{error}", path.display()))?;
  file
    .sync_all()
    .map_err(|error| format!("无法同步事务暂存文件 {}：{error}", path.display()))
}

fn backup_optional_file(
  source: &Path,
  backup: &Path,
  label: &str,
) -> Result<Option<ProxyGateBackupFingerprint>, String> {
  if let Some(parent) = backup.parent() {
    fs::create_dir_all(parent).map_err(|error| format!("无法创建{label}事务备份目录：{error}"))?;
  }
  match fs::copy(source, backup) {
    Ok(_) => {
      sync_file(backup).map_err(|error| format!("无法同步{label}事务备份：{error}"))?;
      compute_file_fingerprint(backup).map(Some)
    }
    Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
    Err(error) => Err(format!("无法备份{label} {}：{error}", source.display())),
  }
}

fn restore_optional_file(
  target: &Path,
  backup: &Path,
  fingerprint: Option<&ProxyGateBackupFingerprint>,
) -> Result<(), String> {
  match fingerprint {
    Some(fingerprint) => {
      verify_file_fingerprint(backup, fingerprint)?;
      copy_file_atomic(backup, target)?;
      verify_file_fingerprint(target, fingerprint)
    }
    None => match fs::remove_file(target) {
      Ok(()) => Ok(()),
      Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
      Err(error) => Err(format!("无法删除新文件 {}：{error}", target.display())),
    },
  }
}

fn copy_file_atomic(source: &Path, destination: &Path) -> Result<(), String> {
  if let Some(parent) = destination.parent() {
    fs::create_dir_all(parent)
      .map_err(|error| format!("无法创建回滚目标目录 {}：{error}", parent.display()))?;
  }
  let nonce = SystemTime::now()
    .duration_since(UNIX_EPOCH)
    .unwrap_or_default()
    .as_nanos();
  let temp = destination.with_extension(format!("restore.{}-{nonce}.tmp", std::process::id()));
  fs::copy(source, &temp)
    .map_err(|error| format!("无法暂存回滚文件 {}：{error}", temp.display()))?;
  sync_file(&temp).map_err(|error| format!("无法同步回滚暂存文件 {}：{error}", temp.display()))?;
  crate::safe_updater::replace_file_atomic(&temp, destination).map_err(|error| {
    let _ = fs::remove_file(&temp);
    format!("无法原子恢复 {}：{error}", destination.display())
  })
}

fn sync_file(path: &Path) -> Result<(), String> {
  fs::OpenOptions::new()
    .read(true)
    .write(true)
    .open(path)
    .and_then(|file| file.sync_all())
    .map_err(|error| format!("无法同步文件 {}：{error}", path.display()))
}

fn compute_file_fingerprint(path: &Path) -> Result<ProxyGateBackupFingerprint, String> {
  let byte_len = fs::metadata(path)
    .map_err(|error| format!("无法读取事务文件大小 {}：{error}", path.display()))?
    .len();
  let sha256 = crate::safe_updater::compute_file_sha256_hex(path)?;
  Ok(ProxyGateBackupFingerprint { byte_len, sha256 })
}

fn verify_file_fingerprint(
  path: &Path,
  expected: &ProxyGateBackupFingerprint,
) -> Result<(), String> {
  let actual = compute_file_fingerprint(path)?;
  if actual.byte_len != expected.byte_len || !actual.sha256.eq_ignore_ascii_case(&expected.sha256) {
    return Err(format!("事务备份校验失败：{}", path.display()));
  }
  Ok(())
}

fn default_gate_config() -> GateConfig {
  GateConfig {
    version: 1,
    pool_path: None,
    listen_host: "127.0.0.1".to_string(),
    port_start: 19100,
    port_end: 19199,
    health_target: "https://muse.ai/".to_string(),
    health_interval_seconds: 60,
    allow_handshake_only: true,
    assignments: Vec::new(),
  }
}

fn active_environment_overrides() -> Vec<String> {
  [EXE_OVERRIDE, CONFIG_OVERRIDE, POOL_OVERRIDE]
    .into_iter()
    .filter_map(|name| {
      std::env::var_os(name).map(|value| format!("{name}={}", PathBuf::from(value).display()))
    })
    .collect()
}

fn discovery_roots() -> Vec<PathBuf> {
  let mut starts = Vec::<PathBuf>::new();
  if let Ok(cwd) = std::env::current_dir() {
    starts.push(cwd);
  }
  if let Ok(exe) = std::env::current_exe() {
    if let Some(parent) = exe.parent() {
      starts.push(parent.to_path_buf());
    }
  }
  let mut roots = Vec::<PathBuf>::new();
  let mut seen = HashSet::<String>::new();
  for start in starts {
    for ancestor in start.ancestors().take(10) {
      let key = path_key(ancestor);
      if seen.insert(key) {
        roots.push(ancestor.to_path_buf());
      }
    }
  }
  roots
}

fn command_output_with_timeout(
  command: &mut Command,
  timeout: Duration,
) -> Result<std::process::Output, String> {
  let nonce = SystemTime::now()
    .duration_since(UNIX_EPOCH)
    .unwrap_or_default()
    .as_nanos();
  let root = std::env::temp_dir().join(format!(
    "maam-proxy-gate-command-{}-{nonce}",
    std::process::id()
  ));
  fs::create_dir(&root).map_err(|error| format!("无法创建 Proxy Gate 命令临时目录：{error}"))?;
  let stdout_path = root.join("stdout.log");
  let stderr_path = root.join("stderr.log");
  let stdout_file = fs::File::create(&stdout_path)
    .map_err(|error| format!("无法创建 Proxy Gate 标准输出文件：{error}"))?;
  let stderr_file = fs::File::create(&stderr_path)
    .map_err(|error| format!("无法创建 Proxy Gate 标准错误文件：{error}"))?;
  command
    .stdin(Stdio::null())
    .stdout(Stdio::from(stdout_file))
    .stderr(Stdio::from(stderr_file));
  let mut child = match command.spawn() {
    Ok(child) => child,
    Err(error) => {
      let _ = fs::remove_dir_all(&root);
      return Err(format!("无法运行 Proxy Gate：{error}"));
    }
  };
  let deadline = Instant::now() + timeout;
  let status = loop {
    match child.try_wait() {
      Ok(Some(status)) => break status,
      Ok(None) if Instant::now() < deadline => {
        match command_output_size(&stdout_path, &stderr_path) {
          Ok(size) if size > MAX_SETUP_COMMAND_OUTPUT_BYTES as u64 => {
            let _ = child.kill();
            let _ = child.wait();
            let _ = fs::remove_dir_all(&root);
            return Err("Proxy Gate 命令输出超过 8 MiB 上限".to_string());
          }
          Ok(_) => {}
          Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            let _ = fs::remove_dir_all(&root);
            return Err(error);
          }
        }
        std::thread::sleep(Duration::from_millis(30));
      }
      Ok(None) => {
        let _ = child.kill();
        let _ = child.wait();
        let _ = fs::remove_dir_all(&root);
        return Err(format!("Proxy Gate 命令超时（{} 秒）", timeout.as_secs()));
      }
      Err(error) => {
        let _ = child.kill();
        let _ = child.wait();
        let _ = fs::remove_dir_all(&root);
        return Err(format!("无法等待 Proxy Gate 命令：{error}"));
      }
    }
  };
  let output_size = match command_output_size(&stdout_path, &stderr_path) {
    Ok(size) => size,
    Err(error) => {
      let _ = fs::remove_dir_all(&root);
      return Err(error);
    }
  };
  if output_size > MAX_SETUP_COMMAND_OUTPUT_BYTES as u64 {
    let _ = fs::remove_dir_all(&root);
    return Err("Proxy Gate 命令输出超过 8 MiB 上限".to_string());
  }
  let stdout = match fs::read(&stdout_path) {
    Ok(bytes) => bytes,
    Err(error) => {
      let _ = fs::remove_dir_all(&root);
      return Err(format!("无法读取 Proxy Gate 标准输出：{error}"));
    }
  };
  let stderr = match fs::read(&stderr_path) {
    Ok(bytes) => bytes,
    Err(error) => {
      let _ = fs::remove_dir_all(&root);
      return Err(format!("无法读取 Proxy Gate 标准错误：{error}"));
    }
  };
  let _ = fs::remove_dir_all(&root);
  if stdout.len() + stderr.len() > MAX_SETUP_COMMAND_OUTPUT_BYTES {
    return Err("Proxy Gate 命令输出超过 8 MiB 上限".to_string());
  }
  Ok(std::process::Output {
    status,
    stdout,
    stderr,
  })
}

fn command_output_size(stdout_path: &Path, stderr_path: &Path) -> Result<u64, String> {
  let stdout_size = fs::metadata(stdout_path)
    .map_err(|error| format!("无法检查 Proxy Gate 标准输出大小：{error}"))?
    .len();
  let stderr_size = fs::metadata(stderr_path)
    .map_err(|error| format!("无法检查 Proxy Gate 标准错误大小：{error}"))?
    .len();
  Ok(stdout_size.saturating_add(stderr_size))
}

fn run_gate_with_config(
  exe_path: &Path,
  config_path: &Path,
  args: &[&str],
  timeout: Duration,
) -> Result<String, String> {
  if !exe_path.is_file() {
    return Err(format!(
      "未找到 Proxy Gate 可执行文件：{}",
      exe_path.display()
    ));
  }
  let mut command = Command::new(exe_path);
  command.arg("--config").arg(config_path).args(args);
  if let Some(parent) = config_path.parent() {
    command.current_dir(parent);
  }
  configure_hidden_process(&mut command);
  let output = command_output_with_timeout(&mut command, timeout)?;
  if !output.status.success() {
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let detail = if !stderr.is_empty() { stderr } else { stdout };
    return Err(if detail.is_empty() {
      format!("Proxy Gate 命令失败：{}", output.status)
    } else {
      format!("Proxy Gate 命令失败：{detail}")
    });
  }
  String::from_utf8(output.stdout).map_err(|_| "Proxy Gate 输出不是有效 UTF-8".to_string())
}

fn read_gate_version(exe_path: &Path) -> Result<String, String> {
  let mut command = Command::new(exe_path);
  command.arg("--version");
  configure_hidden_process(&mut command);
  let output = command_output_with_timeout(&mut command, Duration::from_secs(5))?;
  if !output.status.success() {
    return Err(format!("Proxy Gate 版本命令失败：{}", output.status));
  }
  let stdout = String::from_utf8(output.stdout)
    .map_err(|_| "Proxy Gate 版本输出不是有效 UTF-8".to_string())?;
  let version = stdout.trim();
  if version.is_empty() {
    return Err("Proxy Gate 版本输出为空".to_string());
  }
  Ok(version.to_string())
}

fn is_supported_gate_version(version: &str) -> bool {
  version
    .split_whitespace()
    .last()
    .is_some_and(|value| value.trim_start_matches('v').starts_with("0.2."))
}

fn inspect_pool_with_exe(exe_path: &Path, pool_path: &Path) -> Result<PoolSnapshotOutput, String> {
  let temp_root = temporary_setup_dir()?;
  let config_path = temp_root.join("inspect-config.json");
  let mut config = default_gate_config();
  config.pool_path = Some(pool_path.to_path_buf());
  let result = (|| {
    save_json_file(&config_path, &config)?;
    let output = run_gate_with_config(
      exe_path,
      &config_path,
      &["inspect", "--json"],
      SETUP_COMMAND_TIMEOUT,
    )?;
    serde_json::from_str(&output)
      .map_err(|error| format!("Proxy Gate 返回的代理池 JSON 无效：{error}"))
  })();
  let _ = fs::remove_dir_all(&temp_root);
  result
}

fn probe_pool_with_exe(
  exe_path: &Path,
  pool_path: &Path,
  data_dir: &Path,
) -> Result<ProbeOutput, String> {
  let temp_root = data_dir.join(format!(
    ".proxy-gate-probe-{}-{}",
    std::process::id(),
    SystemTime::now()
      .duration_since(UNIX_EPOCH)
      .unwrap_or_default()
      .as_nanos()
  ));
  fs::create_dir_all(&temp_root).map_err(|error| format!("无法创建代理池检测临时目录：{error}"))?;
  let config_path = temp_root.join("probe-config.json");
  let mut config = default_gate_config();
  config.pool_path = Some(pool_path.to_path_buf());
  let result = (|| {
    save_json_file(&config_path, &config)?;
    let output = run_gate_with_config(
      exe_path,
      &config_path,
      &["list", "--json"],
      SETUP_PROBE_TIMEOUT,
    )?;
    serde_json::from_str(&output)
      .map_err(|error| format!("Proxy Gate 健康检测结果格式无效：{error}"))
  })();
  let _ = fs::remove_dir_all(&temp_root);
  result
}

fn temporary_setup_dir() -> Result<PathBuf, String> {
  let root = std::env::temp_dir().join(format!(
    ".proxy-gate-inspect-{}-{}",
    std::process::id(),
    SystemTime::now()
      .duration_since(UNIX_EPOCH)
      .unwrap_or_default()
      .as_nanos()
  ));
  fs::create_dir_all(&root).map_err(|error| format!("无法创建代理池检查临时目录：{error}"))?;
  Ok(root)
}

fn apply_probe_output(snapshot: &mut ProxyGateProbeSnapshot, parsed: ProbeOutput) {
  let entries_by_id = parsed
    .entries
    .iter()
    .map(|entry| (entry.id.as_str(), entry))
    .collect::<HashMap<_, _>>();
  snapshot.entries = parsed
    .health
    .into_iter()
    .filter_map(|health| {
      let entry = entries_by_id.get(health.entry_id.as_str()).copied()?;
      Some(ProxyGateProbeEntry {
        entry_id: entry.id.clone(),
        display_name: entry.label.clone(),
        r#type: proxy_type(&entry.proxy_url),
        proxy_url: entry.proxy_url.clone(),
        fingerprint: entry.fingerprint.clone(),
        duplicate_count: entry.duplicate_count,
        chain_depth: None,
        health: health.status,
        latency_ms: health.latency_ms,
        message: health.message,
      })
    })
    .collect();
  snapshot.entries.sort_by(|left, right| {
    health_rank(Some(&left.health))
      .cmp(&health_rank(Some(&right.health)))
      .then_with(|| left.latency_ms.cmp(&right.latency_ms))
      .then_with(|| left.entry_id.cmp(&right.entry_id))
  });
  snapshot.revision = parsed.revision;
  snapshot.available = true;
}

fn file_modified_at_ms(path: &Path) -> Option<u64> {
  fs::metadata(path)
    .ok()?
    .modified()
    .ok()?
    .duration_since(UNIX_EPOCH)
    .ok()
    .map(|duration| duration.as_millis() as u64)
}

fn path_key(path: &Path) -> String {
  path.display().to_string().to_lowercase()
}

fn same_path(left: &str, right: &str) -> bool {
  let left = fs::canonicalize(left).unwrap_or_else(|_| PathBuf::from(left));
  let right = fs::canonicalize(right).unwrap_or_else(|_| PathBuf::from(right));
  path_key(&left) == path_key(&right)
}

fn connect_control(descriptor: &ControlDescriptor) -> Result<TcpStream, ControlCallError> {
  let address = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), descriptor.port);
  let stream = TcpStream::connect_timeout(&address, CONTROL_CONNECT_TIMEOUT).map_err(|error| {
    ControlCallError::transport(format!("无法连接 Proxy Gate PGCP/1 控制面：{error}"))
  })?;
  stream
    .set_read_timeout(Some(CONTROL_READ_TIMEOUT))
    .map_err(|error| {
      ControlCallError::protocol(format!("无法设置 Proxy Gate 控制面读取超时：{error}"))
    })?;
  stream
    .set_write_timeout(Some(CONTROL_READ_TIMEOUT))
    .map_err(|error| {
      ControlCallError::protocol(format!("无法设置 Proxy Gate 控制面写入超时：{error}"))
    })?;
  stream
    .set_nodelay(true)
    .map_err(|error| {
      ControlCallError::protocol(format!("无法设置 Proxy Gate 控制面 TCP_NODELAY：{error}"))
    })?;
  Ok(stream)
}

fn hello_params(descriptor: &ControlDescriptor) -> Value {
  json!({
    "token": descriptor.token,
    "instanceId": descriptor.instance_id,
    "protocolVersion": descriptor.protocol_version,
  })
}

fn write_json_line(stream: &mut TcpStream, value: &Value) -> Result<(), ControlCallError> {
  let mut bytes = serde_json::to_vec(value)
    .map_err(|error| ControlCallError::protocol(format!("无法序列化 PGCP/1 请求：{error}")))?;
  bytes.push(b'\n');
  stream
    .write_all(&bytes)
    .and_then(|_| stream.flush())
    .map_err(|error| ControlCallError::transport(format!("写入 Proxy Gate PGCP/1 请求失败：{error}")))
}

fn read_response(
  reader: &mut BufReader<TcpStream>,
  expected_id: u64,
) -> Result<Value, ControlCallError> {
  let line = read_limited_line(reader)?;
  let response: Value = serde_json::from_slice(&line).map_err(|error| {
    ControlCallError::protocol(format!("Proxy Gate 返回了无效的 PGCP/1 JSON：{error}"))
  })?;
  let object = response
    .as_object()
    .ok_or_else(|| ControlCallError::protocol("Proxy Gate PGCP/1 响应不是对象"))?;
  if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
    return Err(ControlCallError::protocol(
      "Proxy Gate PGCP/1 响应缺少 jsonrpc=2.0",
    ));
  }
  if object.get("id").and_then(Value::as_u64) != Some(expected_id) {
    return Err(ControlCallError::protocol(
      "Proxy Gate PGCP/1 响应 ID 不匹配",
    ));
  }
  if let Some(error) = object.get("error") {
    let message = error
      .get("message")
      .and_then(Value::as_str)
      .unwrap_or("unknown control error");
    let code = error
      .get("data")
      .and_then(Value::as_object)
      .and_then(|data| data.get("code"))
      .and_then(Value::as_str)
      .unwrap_or("PG-PROTO-001");
    return Err(ControlCallError::protocol(format!(
      "Proxy Gate 控制请求失败 [{code}]：{message}"
    )));
  }
  object
    .get("result")
    .cloned()
    .ok_or_else(|| ControlCallError::protocol("Proxy Gate PGCP/1 响应缺少 result"))
}

fn read_limited_line(reader: &mut BufReader<TcpStream>) -> Result<Vec<u8>, ControlCallError> {
  let mut frame = Vec::new();
  loop {
    let available = reader.fill_buf().map_err(|error| {
      ControlCallError::transport(format!(
        "读取 Proxy Gate PGCP/1 响应失败（{:?}）：{error}",
        error.kind()
      ))
    })?;
    if available.is_empty() {
      return Err(ControlCallError::transport(
        "Proxy Gate 在响应完成前关闭了控制连接",
      ));
    }
    let take = available
      .iter()
      .position(|byte| *byte == b'\n')
      .map(|position| position + 1)
      .unwrap_or(available.len());
    if frame.len() + take > MAX_CONTROL_RESPONSE_BYTES {
      return Err(ControlCallError::protocol(
        "Proxy Gate PGCP/1 响应超过 4 MiB 上限",
      ));
    }
    let has_newline = available.get(take.saturating_sub(1)) == Some(&b'\n');
    frame.extend_from_slice(&available[..take]);
    reader.consume(take);
    if has_newline {
      break;
    }
  }
  while frame
    .last()
    .is_some_and(|byte| *byte == b'\n' || *byte == b'\r')
  {
    frame.pop();
  }
  Ok(frame)
}

fn proxy_pool_revision_record(
  inspected: &PoolSnapshotOutput,
  captured_at_ms: u64,
) -> ProxyPoolRevisionRecord {
  let mut entries = inspected
    .entries
    .iter()
    .map(|entry| ProxyPoolRevisionEntry {
      entry_id: entry.id.clone(),
      display_name: entry.label.clone(),
      proxy_type: proxy_type(&entry.proxy_url),
      proxy_url: entry.proxy_url.clone(),
      fingerprint: entry.fingerprint.clone(),
    })
    .collect::<Vec<_>>();
  entries.sort_by(|left, right| left.entry_id.cmp(&right.entry_id));
  ProxyPoolRevisionRecord {
    source_path: inspected.source_path.clone().unwrap_or_default(),
    revision: inspected.revision.clone(),
    captured_at_ms,
    entries,
  }
}

fn compute_proxy_pool_diff(
  previous: &[ProxyPoolRevisionEntry],
  current: &[ProxyPoolRevisionEntry],
) -> (
  Vec<ProxyPoolDiffEntry>,
  Vec<ProxyPoolDiffEntry>,
  Vec<ProxyPoolDiffEntry>,
) {
  let previous_by_id = previous
    .iter()
    .map(|entry| (entry.entry_id.as_str(), entry))
    .collect::<HashMap<_, _>>();
  let current_by_id = current
    .iter()
    .map(|entry| (entry.entry_id.as_str(), entry))
    .collect::<HashMap<_, _>>();
  let mut added = current
    .iter()
    .filter(|entry| !previous_by_id.contains_key(entry.entry_id.as_str()))
    .map(|entry| ProxyPoolDiffEntry {
      entry_id: entry.entry_id.clone(),
      display_name: entry.display_name.clone(),
      change_kinds: vec!["added".to_string()],
      old_fingerprint: None,
      new_fingerprint: Some(entry.fingerprint.clone()),
      old_proxy_url: None,
      new_proxy_url: Some(entry.proxy_url.clone()),
    })
    .collect::<Vec<_>>();
  let mut removed = previous
    .iter()
    .filter(|entry| !current_by_id.contains_key(entry.entry_id.as_str()))
    .map(|entry| ProxyPoolDiffEntry {
      entry_id: entry.entry_id.clone(),
      display_name: entry.display_name.clone(),
      change_kinds: vec!["removed".to_string()],
      old_fingerprint: Some(entry.fingerprint.clone()),
      new_fingerprint: None,
      old_proxy_url: Some(entry.proxy_url.clone()),
      new_proxy_url: None,
    })
    .collect::<Vec<_>>();
  let mut changed = current
    .iter()
    .filter_map(|new| {
      let old = previous_by_id.get(new.entry_id.as_str())?;
      let mut change_kinds = Vec::new();
      if old.fingerprint != new.fingerprint {
        change_kinds.push("fingerprint".to_string());
      }
      if old.proxy_url != new.proxy_url {
        change_kinds.push("endpoint".to_string());
      }
      if old.display_name != new.display_name {
        change_kinds.push("label".to_string());
      }
      if old.proxy_type != new.proxy_type {
        change_kinds.push("type".to_string());
      }
      if change_kinds.is_empty() {
        return None;
      }
      Some(ProxyPoolDiffEntry {
        entry_id: new.entry_id.clone(),
        display_name: new.display_name.clone(),
        change_kinds,
        old_fingerprint: Some(old.fingerprint.clone()),
        new_fingerprint: Some(new.fingerprint.clone()),
        old_proxy_url: Some(old.proxy_url.clone()),
        new_proxy_url: Some(new.proxy_url.clone()),
      })
    })
    .collect::<Vec<_>>();
  added.sort_by(|left, right| left.entry_id.cmp(&right.entry_id));
  removed.sort_by(|left, right| left.entry_id.cmp(&right.entry_id));
  changed.sort_by(|left, right| left.entry_id.cmp(&right.entry_id));
  (added, removed, changed)
}

fn proxy_pool_affected_account_ids(
  config: &GateConfig,
  current_entries: &[ProxyPoolRevisionEntry],
  accounts: &[ProxyGateAccountRef],
  confirmed: Option<&ProxyPoolRevisionRecord>,
  current_source_path: &str,
) -> Vec<String> {
  let current_by_id = current_entries
    .iter()
    .map(|entry| (entry.entry_id.as_str(), entry))
    .collect::<HashMap<_, _>>();
  let source_changed =
    confirmed.is_some_and(|baseline| !same_path(&baseline.source_path, current_source_path));
  let assignments_by_account = config
    .assignments
    .iter()
    .map(|assignment| (assignment.account_id.as_str(), assignment))
    .collect::<HashMap<_, _>>();
  let known_gate_accounts = accounts
    .iter()
    .filter_map(|account| {
      let assignment = assignments_by_account.get(account.account_id.as_str())?;
      let expected_endpoint = gate_endpoint(&config.listen_host, assignment.port);
      account
        .proxy_url
        .as_deref()
        .is_some_and(|endpoint| same_endpoint(endpoint, &expected_endpoint))
        .then_some(account.account_id.as_str())
    })
    .collect::<HashSet<_>>();
  config
    .assignments
    .iter()
    .filter(|assignment| {
      if !known_gate_accounts.contains(assignment.account_id.as_str()) {
        return false;
      }
      if source_changed {
        return true;
      }
      current_by_id
        .get(assignment.entry_id.as_str())
        .map_or(true, |entry| entry.fingerprint != assignment.fingerprint)
    })
    .map(|assignment| assignment.account_id.clone())
    .collect()
}

fn unavailable_pool_diff(
  checked_at_ms: u64,
  store: Option<ProxyPoolRevisionStore>,
  error: String,
  cache_error: Option<String>,
) -> ProxyPoolRevisionDiff {
  ProxyPoolRevisionDiff {
    checked_at_ms,
    status: "unavailable".to_string(),
    current_revision: None,
    confirmed_revision: store
      .as_ref()
      .and_then(|store| store.confirmed.as_ref())
      .map(|record| record.revision.clone()),
    last_observed_revision: store
      .as_ref()
      .and_then(|store| store.last_observed.as_ref())
      .map(|record| record.revision.clone()),
    source_path: None,
    confirmed_source_path: store
      .as_ref()
      .and_then(|store| store.confirmed.as_ref())
      .map(|record| record.source_path.clone()),
    confirmed_at_ms: store
      .as_ref()
      .and_then(|store| store.confirmed.as_ref())
      .map(|record| record.captured_at_ms),
    last_observed_at_ms: store
      .as_ref()
      .and_then(|store| store.last_observed.as_ref())
      .map(|record| record.captured_at_ms),
    entries_added: Vec::new(),
    entries_removed: Vec::new(),
    entries_changed: Vec::new(),
    affected_account_ids: Vec::new(),
    has_changes: false,
    can_confirm_revision: false,
    error: Some(error),
    cache_error,
  }
}

fn sort_strings(values: &mut Vec<String>) {
  values.sort();
  values.dedup();
}

fn entries_from_pool(
  inspected: &PoolSnapshotOutput,
  status: Option<&ProxyGateStatus>,
) -> Vec<ProxyGateEntry> {
  let runtime_by_entry = status
    .map(|status| {
      status
        .assignments
        .iter()
        .map(|assignment| (assignment.entry_id.as_str(), assignment))
        .collect::<HashMap<_, _>>()
    })
    .unwrap_or_default();
  let mut entries = inspected
    .entries
    .iter()
    .map(|entry| {
      let runtime = runtime_by_entry.get(entry.id.as_str()).copied();
      ProxyGateEntry {
        entry_id: entry.id.clone(),
        display_name: entry.label.clone(),
        r#type: proxy_type(&entry.proxy_url),
        fingerprint: entry.fingerprint.clone(),
        duplicate_count: entry.duplicate_count,
        chain_depth: None,
        health: runtime.and_then(|item| item.health.clone()),
        latency_ms: runtime.and_then(|item| item.latency_ms),
        message: runtime.and_then(|item| item.error.clone()),
      }
    })
    .collect::<Vec<_>>();
  sort_entries(&mut entries);
  entries
}

fn assignments_from_config_and_status(
  config: &GateConfig,
  entries: &[PoolEntry],
  status: Option<&ProxyGateStatus>,
) -> Vec<ProxyGateAssignment> {
  let entries_by_id = entries
    .iter()
    .map(|entry| (entry.id.as_str(), entry))
    .collect::<HashMap<_, _>>();
  let runtime_by_account = status
    .map(|status| {
      status
        .assignments
        .iter()
        .map(|assignment| (assignment.account_id.as_str(), assignment))
        .collect::<HashMap<_, _>>()
    })
    .unwrap_or_default();
  let config_by_account = config
    .assignments
    .iter()
    .map(|assignment| (assignment.account_id.as_str(), assignment))
    .collect::<HashMap<_, _>>();
  let mut account_ids = config
    .assignments
    .iter()
    .map(|assignment| assignment.account_id.clone())
    .collect::<HashSet<_>>();
  if let Some(status) = status {
    account_ids.extend(
      status
        .assignments
        .iter()
        .map(|assignment| assignment.account_id.clone()),
    );
  }

  let mut assignments = account_ids
    .into_iter()
    .filter_map(|account_id| {
      let configured = config_by_account.get(account_id.as_str()).copied();
      let runtime = runtime_by_account.get(account_id.as_str()).copied();
      let entry_id = runtime
        .map(|item| item.entry_id.clone())
        .or_else(|| configured.map(|item| item.entry_id.clone()))?;
      let fingerprint = runtime
        .map(|item| item.fingerprint.clone())
        .or_else(|| configured.map(|item| item.fingerprint.clone()))
        .unwrap_or_default();
      let display_name = runtime
        .map(|item| item.label.clone())
        .or_else(|| configured.map(|item| item.label.clone()))
        .or_else(|| {
          entries_by_id
            .get(entry_id.as_str())
            .map(|entry| entry.label.clone())
        })
        .unwrap_or_else(|| entry_id.clone());
      let endpoint = runtime
        .map(|item| item.endpoint.clone())
        .filter(|item| !item.is_empty())
        .or_else(|| configured.map(|item| gate_endpoint(&config.listen_host, item.port)))
        .unwrap_or_default();
      let port = configured
        .map(|item| item.port)
        .or_else(|| port_from_endpoint(&endpoint))
        .unwrap_or(0);
      let binding_valid = runtime.map(|item| item.binding_valid).unwrap_or_else(|| {
        entries_by_id
          .get(entry_id.as_str())
          .is_some_and(|entry| entry.fingerprint == fingerprint)
      });
      let (provider_id, uuid) = split_account_id(&account_id);
      let mut error = runtime.and_then(|item| item.error.clone());
      if !binding_valid && error.is_none() {
        error = Some("代理入口定义已变化，需要重新确认绑定".to_string());
      }
      Some(ProxyGateAssignment {
        account_id,
        provider_id,
        uuid,
        account_alias: None,
        entry_id,
        display_name,
        fingerprint,
        port,
        endpoint,
        binding_valid,
        allowed: runtime.map(|item| item.allowed),
        health: runtime.and_then(|item| item.health.clone()),
        latency_ms: runtime.and_then(|item| item.latency_ms),
        error,
      })
    })
    .collect::<Vec<_>>();
  assignments.sort_by(|left, right| {
    left
      .account_id
      .cmp(&right.account_id)
      .then(left.port.cmp(&right.port))
  });
  assignments
}

fn assignment_from_runtime(assignment: &ProxyGateRuntimeAssignment) -> Option<ProxyGateAssignment> {
  let port = port_from_endpoint(&assignment.endpoint)?;
  let (provider_id, uuid) = split_account_id(&assignment.account_id);
  Some(ProxyGateAssignment {
    account_id: assignment.account_id.clone(),
    provider_id,
    uuid,
    account_alias: None,
    entry_id: assignment.entry_id.clone(),
    display_name: assignment.label.clone(),
    fingerprint: assignment.fingerprint.clone(),
    port,
    endpoint: assignment.endpoint.clone(),
    binding_valid: assignment.binding_valid,
    allowed: Some(assignment.allowed),
    health: assignment.health.clone(),
    latency_ms: assignment.latency_ms,
    error: assignment.error.clone(),
  })
}

fn assignments_without_pool(config: &GateConfig) -> Vec<ProxyGateAssignment> {
  config
    .assignments
    .iter()
    .map(|assignment| {
      let (provider_id, uuid) = split_account_id(&assignment.account_id);
      ProxyGateAssignment {
        account_id: assignment.account_id.clone(),
        provider_id,
        uuid,
        account_alias: None,
        entry_id: assignment.entry_id.clone(),
        display_name: assignment.label.clone(),
        fingerprint: assignment.fingerprint.clone(),
        port: assignment.port,
        endpoint: gate_endpoint(&config.listen_host, assignment.port),
        binding_valid: false,
        allowed: Some(false),
        health: None,
        latency_ms: None,
        error: Some("代理池无法读取".to_string()),
      }
    })
    .collect()
}

fn split_account_id(account_id: &str) -> (String, String) {
  account_id
    .split_once(':')
    .map(|(provider, uuid)| (provider.to_string(), uuid.to_string()))
    .unwrap_or_else(|| (String::new(), account_id.to_string()))
}

fn gate_account_id(provider_id: &str, uuid: &str) -> String {
  format!(
    "{}:{}",
    provider_id.trim().to_ascii_lowercase(),
    uuid.trim()
  )
}

fn proxy_type(proxy_url: &str) -> String {
  url::Url::parse(proxy_url)
    .ok()
    .and_then(|url| url.scheme().split('+').next().map(str::to_string))
    .unwrap_or_else(|| "proxy".to_string())
}

fn port_from_endpoint(endpoint: &str) -> Option<u16> {
  url::Url::parse(endpoint).ok()?.port()
}

fn sort_entries(entries: &mut [ProxyGateEntry]) {
  entries.sort_by(|left, right| {
    health_rank(left.health.as_deref())
      .cmp(&health_rank(right.health.as_deref()))
      .then_with(|| {
        left
          .latency_ms
          .unwrap_or(u64::MAX)
          .cmp(&right.latency_ms.unwrap_or(u64::MAX))
      })
      .then_with(|| left.entry_id.cmp(&right.entry_id))
  });
}

fn health_rank(health: Option<&str>) -> u8 {
  match health {
    Some("available") => 0,
    Some("handshake_only") => 1,
    Some("unavailable") => 2,
    _ => 3,
  }
}

fn normalized_file(raw: &str) -> Result<PathBuf, String> {
  let path = PathBuf::from(raw.trim());
  if raw.trim().is_empty() || !path.is_absolute() {
    return Err("代理池来源必须是本机文件的绝对路径".to_string());
  }
  let canonical = fs::canonicalize(&path).map_err(|_| "代理池来源不存在或不可读取".to_string())?;
  if !canonical.is_file() {
    return Err("代理池来源必须是文件".to_string());
  }
  Ok(canonical)
}

fn is_lower_hex(value: &str, expected_len: usize) -> bool {
  value.len() == expected_len
    && value
      .bytes()
      .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn unix_time_ms() -> u64 {
  SystemTime::now()
    .duration_since(UNIX_EPOCH)
    .map(|duration| duration.as_millis() as u64)
    .unwrap_or(0)
}

fn push_diagnostic(
  report: &mut ProxyGateDiagnostics,
  code: &str,
  severity: &str,
  title: &str,
  detail: Option<String>,
  repair_hint: Option<&str>,
) {
  report.items.push(ProxyGateDiagnosticItem {
    code: code.to_string(),
    severity: severity.to_string(),
    title: title.to_string(),
    detail,
    repair_hint: repair_hint.map(str::to_string),
  });
}

fn analyze_gate_accounts(
  accounts: &[ProxyGateAccountRef],
  assignments: &[ProxyGateAssignment],
  port_start: u16,
  port_end: u16,
) -> ProxyGateAccountDiagnostics {
  let assignments_by_account = assignments
    .iter()
    .map(|assignment| (assignment.account_id.as_str(), assignment))
    .collect::<HashMap<_, _>>();
  let known_account_ids = accounts
    .iter()
    .map(|account| account.account_id.as_str())
    .collect::<HashSet<_>>();
  let mut result = ProxyGateAccountDiagnostics::default();

  for assignment in assignments {
    if !known_account_ids.contains(assignment.account_id.as_str()) {
      result
        .orphan_account_ids
        .push(assignment.account_id.clone());
      result.orphan_assignments.push(assignment.clone());
    } else if !assignment.binding_valid {
      result
        .invalid_binding_account_ids
        .push(assignment.account_id.clone());
    } else if assignment.allowed == Some(false) {
      result
        .unavailable_account_ids
        .push(assignment.account_id.clone());
    }
    if assignment.port < port_start || assignment.port > port_end {
      result
        .out_of_range_port_account_ids
        .push(assignment.account_id.clone());
    }
  }

  for account in accounts {
    if !is_gate_endpoint(account.proxy_url.as_deref(), port_start, port_end) {
      continue;
    }
    match assignments_by_account.get(account.account_id.as_str()) {
      None => result
        .missing_binding_account_ids
        .push(account.account_id.clone()),
      Some(assignment)
        if account
          .proxy_url
          .as_deref()
          .is_some_and(|endpoint| !same_endpoint(endpoint, &assignment.endpoint)) =>
      {
        result
          .endpoint_mismatch_account_ids
          .push(account.account_id.clone());
      }
      Some(_) => {}
    }
  }

  let mut accounts_by_port = HashMap::<u16, Vec<String>>::new();
  for assignment in assignments {
    accounts_by_port
      .entry(assignment.port)
      .or_default()
      .push(assignment.account_id.clone());
  }
  for account_ids in accounts_by_port.values_mut().filter(|ids| ids.len() > 1) {
    result
      .duplicate_port_account_ids
      .extend(account_ids.drain(..));
  }

  result.orphan_account_ids.sort();
  result.orphan_account_ids.dedup();
  result
    .orphan_assignments
    .sort_by(|left, right| left.account_id.cmp(&right.account_id));
  result
    .orphan_assignments
    .dedup_by(|left, right| left.account_id == right.account_id);
  result.missing_binding_account_ids.sort();
  result.missing_binding_account_ids.dedup();
  result.endpoint_mismatch_account_ids.sort();
  result.endpoint_mismatch_account_ids.dedup();
  result.invalid_binding_account_ids.sort();
  result.invalid_binding_account_ids.dedup();
  result.unavailable_account_ids.sort();
  result.unavailable_account_ids.dedup();
  result.duplicate_port_account_ids.sort();
  result.duplicate_port_account_ids.dedup();
  result.out_of_range_port_account_ids.sort();
  result.out_of_range_port_account_ids.dedup();
  result
}

fn is_gate_endpoint(raw: Option<&str>, port_start: u16, port_end: u16) -> bool {
  let Some(port) = gate_endpoint_port(raw) else {
    return false;
  };
  (port_start..=port_end).contains(&port)
}

fn gate_endpoint_port(raw: Option<&str>) -> Option<u16> {
  let url = url::Url::parse(raw?.trim()).ok()?;
  if url.scheme() != "http" {
    return None;
  }
  match url.host()? {
    url::Host::Ipv4(host) if host == Ipv4Addr::LOCALHOST => url.port(),
    url::Host::Ipv6(host) if host.is_loopback() => url.port(),
    _ => None,
  }
}

fn gate_endpoint(host: &str, port: u16) -> String {
  if host.contains(':') {
    format!("http://[{host}]:{port}")
  } else {
    format!("http://{host}:{port}")
  }
}

fn same_endpoint(left: &str, right: &str) -> bool {
  left
    .trim()
    .trim_end_matches('/')
    .eq_ignore_ascii_case(right.trim().trim_end_matches('/'))
}

fn join_account_ids(account_ids: &[String]) -> String {
  account_ids.join(", ")
}

#[cfg(windows)]
fn configure_hidden_process(command: &mut Command) {
  use std::os::windows::process::CommandExt;
  command.creation_flags(0x08000000);
}

#[cfg(not(windows))]
fn configure_hidden_process(_command: &mut Command) {}

#[cfg(test)]
mod tests {
  use std::io::Write;
  use std::time::{Duration, SystemTime, UNIX_EPOCH};

  use serde_json::{Map, Value};

  use super::{
    analyze_gate_accounts, compute_file_fingerprint, compute_proxy_pool_diff, gate_account_id,
    gate_endpoint, gate_endpoint_port, health_rank, is_lower_hex, is_supported_gate_version,
    port_from_endpoint, proxy_pool_affected_account_ids, proxy_type, read_limited_line,
    save_json_file, sort_entries, split_account_id, write_json_line, ControlDescriptor, GateConfig,
    GateConfigAssignment, ProxyGateAccountRef, ProxyGateAdapter, ProxyGateAssignment,
    ProxyGateEntry, ProxyGateSetupTransaction, ProxyPoolRevisionEntry, CONTROL_PROTOCOL_VERSION,
    CONTROL_SCHEMA_VERSION, SETUP_TRANSACTION_DIR, SETUP_TRANSACTION_FILE,
    SETUP_TRANSACTION_SCHEMA_VERSION,
  };

  #[test]
  fn account_ids_are_provider_scoped() {
    assert_eq!(gate_account_id("Muse", "abc"), "muse:abc".to_string());
    assert_eq!(
      split_account_id("hark:abc"),
      ("hark".to_string(), "abc".to_string())
    );
  }

  #[test]
  fn proxy_types_are_derived_from_url() {
    assert_eq!(proxy_type("socks5://127.0.0.1:7891"), "socks5");
    assert_eq!(proxy_type("http://127.0.0.1:7891"), "http");
    assert_eq!(port_from_endpoint("http://127.0.0.1:19100"), Some(19100));
  }

  #[test]
  fn descriptor_tokens_require_lowercase_hex_lengths() {
    assert!(is_lower_hex(&"a".repeat(64), 64));
    assert!(!is_lower_hex(&"A".repeat(64), 64));
    assert!(!is_lower_hex(&"a".repeat(63), 64));
  }

  fn test_control_descriptor(port: u16) -> ControlDescriptor {
    ControlDescriptor {
      schema_version: CONTROL_SCHEMA_VERSION,
      protocol_version: CONTROL_PROTOCOL_VERSION,
      transport: "tcp-jsonl".to_string(),
      host: "127.0.0.1".to_string(),
      port,
      token: "a".repeat(64),
      instance_id: "b".repeat(32),
      pid: 1,
      started_at_ms: 1,
    }
  }

  fn install_test_control_descriptor(
    adapter: &ProxyGateAdapter,
    descriptor: &ControlDescriptor,
  ) {
    let value = serde_json::json!({
      "schemaVersion": descriptor.schema_version,
      "protocolVersion": descriptor.protocol_version,
      "transport": descriptor.transport,
      "host": descriptor.host,
      "port": descriptor.port,
      "token": descriptor.token,
      "instanceId": descriptor.instance_id,
      "pid": descriptor.pid,
      "startedAtMs": descriptor.started_at_ms,
    });
    std::fs::write(
      adapter.control_descriptor_path(),
      serde_json::to_vec(&value).unwrap(),
    )
    .unwrap();
  }

  fn read_test_request(reader: &mut std::io::BufReader<std::net::TcpStream>) -> Value {
    let line = read_limited_line(reader).unwrap();
    serde_json::from_slice(&line).unwrap()
  }

  fn request_id(request: &Value) -> u64 {
    request.get("id").and_then(Value::as_u64).unwrap()
  }

  fn write_test_result(stream: &mut std::net::TcpStream, id: u64, result: Value) {
    write_json_line(
      stream,
      &serde_json::json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
      }),
    )
    .unwrap();
  }

  fn write_test_hello(
    reader: &mut std::io::BufReader<std::net::TcpStream>,
    stream: &mut std::net::TcpStream,
    descriptor: &ControlDescriptor,
  ) {
    let request = read_test_request(reader);
    write_test_result(
      stream,
      request_id(&request),
      serde_json::json!({
        "protocol": "PGCP/1",
        "instanceId": descriptor.instance_id,
        "capabilities": [],
      }),
    );
  }

  #[test]
  fn read_only_rpc_retries_once_after_business_read_timeout() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let descriptor = test_control_descriptor(listener.local_addr().unwrap().port());
    let root = std::env::temp_dir().join(format!(
      "maam-proxy-gate-timeout-retry-{}-{}",
      std::process::id(),
      SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let adapter = ProxyGateAdapter::new(root.clone());
    install_test_control_descriptor(&adapter, &descriptor);

    let server_descriptor = descriptor.clone();
    let server = std::thread::spawn(move || {
      let (first, _) = listener.accept().unwrap();
      let first_descriptor = server_descriptor.clone();
      let first_handler = std::thread::spawn(move || {
        let mut stream = first;
        let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
        write_test_hello(&mut reader, &mut stream, &first_descriptor);
        let request = read_test_request(&mut reader);
        assert_eq!(
          request.get("method").and_then(Value::as_str),
          Some("status.get")
        );
        std::thread::sleep(Duration::from_millis(250));
      });

      let (second, _) = listener.accept().unwrap();
      let mut stream = second;
      let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
      write_test_hello(&mut reader, &mut stream, &server_descriptor);
      let request = read_test_request(&mut reader);
      assert_eq!(
        request.get("method").and_then(Value::as_str),
        Some("status.get")
      );
      write_test_result(
        &mut stream,
        request_id(&request),
        serde_json::json!({"attempt": 2}),
      );
      first_handler.join().unwrap();
    });

    let value = adapter
      .rpc_call_with_timeout_and_retry(
        &descriptor,
        "status.get",
        Map::new(),
        Duration::from_millis(100),
        &[],
      )
      .unwrap();
    assert_eq!(value, serde_json::json!({"attempt": 2}));
    server.join().unwrap();
    std::fs::remove_dir_all(root).unwrap();
  }

  #[test]
  fn read_only_rpc_does_not_retry_remote_protocol_errors() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let descriptor = test_control_descriptor(listener.local_addr().unwrap().port());
    let root = std::env::temp_dir().join(format!(
      "maam-proxy-gate-protocol-error-{}-{}",
      std::process::id(),
      SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let adapter = ProxyGateAdapter::new(root.clone());
    install_test_control_descriptor(&adapter, &descriptor);

    let server_descriptor = descriptor.clone();
    let server = std::thread::spawn(move || {
      let (stream, _) = listener.accept().unwrap();
      let mut stream = stream;
      let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
      write_test_hello(&mut reader, &mut stream, &server_descriptor);
      let request = read_test_request(&mut reader);
      write_json_line(
        &mut stream,
        &serde_json::json!({
          "jsonrpc": "2.0",
          "id": request_id(&request),
          "error": {
            "message": "authentication rejected",
            "data": {"code": "PG-AUTH-001"}
          }
        }),
      )
      .unwrap();
    });

    let error = adapter
      .rpc_call_with_timeout_and_retry(
        &descriptor,
        "status.get",
        Map::new(),
        Duration::from_secs(1),
        &[],
      )
      .unwrap_err();
    assert!(error.contains("PG-AUTH-001"));
    server.join().unwrap();
    std::fs::remove_dir_all(root).unwrap();
  }

  #[test]
  fn write_rpc_is_not_retried_after_connection_close() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let descriptor = test_control_descriptor(listener.local_addr().unwrap().port());
    let root = std::env::temp_dir().join(format!(
      "maam-proxy-gate-write-no-retry-{}-{}",
      std::process::id(),
      SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let adapter = ProxyGateAdapter::new(root.clone());
    install_test_control_descriptor(&adapter, &descriptor);

    let server_descriptor = descriptor.clone();
    let server = std::thread::spawn(move || {
      let (stream, _) = listener.accept().unwrap();
      let mut stream = stream;
      let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
      write_test_hello(&mut reader, &mut stream, &server_descriptor);
      let request = read_test_request(&mut reader);
      assert_eq!(
        request.get("method").and_then(Value::as_str),
        Some("assignment.assign")
      );
    });

    let error = adapter
      .rpc_call_with_timeout_and_retry(
        &descriptor,
        "assignment.assign",
        Map::new(),
        Duration::from_secs(1),
        &[],
      )
      .unwrap_err();
    assert!(error.contains("关闭了控制连接"));
    server.join().unwrap();
    std::fs::remove_dir_all(root).unwrap();
  }

  #[test]
  fn control_reader_accepts_responses_larger_than_bufreader_capacity() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let payload = "x".repeat(32 * 1024);
    let server_payload = payload.clone();
    let server = std::thread::spawn(move || {
      let (mut stream, _) = listener.accept().unwrap();
      stream.write_all(b"\"").unwrap();
      stream.write_all(server_payload.as_bytes()).unwrap();
      stream.write_all(b"\"\n").unwrap();
      stream.flush().unwrap();
    });
    let stream = std::net::TcpStream::connect(address).unwrap();
    stream
      .set_read_timeout(Some(Duration::from_secs(1)))
      .unwrap();
    let mut reader = std::io::BufReader::new(stream);
    let line = read_limited_line(&mut reader).unwrap();

    assert_eq!(line.len(), payload.len() + 2);
    assert_eq!(line.first(), Some(&b'"'));
    assert_eq!(line.last(), Some(&b'"'));
    server.join().unwrap();
  }

  #[test]
  fn setup_accepts_only_the_adapted_gate_line() {
    assert!(is_supported_gate_version("proxy-gate 0.2.0"));
    assert!(is_supported_gate_version("proxy-gate v0.2.9"));
    assert!(!is_supported_gate_version("proxy-gate 0.1.9"));
    assert!(!is_supported_gate_version("proxy-gate 0.3.0"));
    assert!(!is_supported_gate_version(""));
  }

  #[test]
  fn setup_discovery_does_not_create_gate_config() {
    let root = std::env::temp_dir().join(format!(
      "maam-proxy-gate-setup-{}-{}",
      std::process::id(),
      SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let adapter = ProxyGateAdapter::new(root.clone());
    let snapshot = adapter.setup_snapshot();
    assert!(snapshot.required);
    assert!(!root.join("proxy-gate.json").exists());
    std::fs::remove_dir_all(root).unwrap();
  }

  #[test]
  fn prepared_setup_transaction_is_rolled_back_on_recovery() {
    let root = std::env::temp_dir().join(format!(
      "maam-proxy-gate-recovery-{}-{}",
      std::process::id(),
      SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let transaction_id = "test-recovery".to_string();
    let transaction_root = root.join(SETUP_TRANSACTION_DIR).join(&transaction_id);
    let backup = transaction_root.join("backup");
    std::fs::create_dir_all(&backup).unwrap();
    for file_name in [
      "proxy-gate.exe",
      "proxy-gate.json",
      "proxy-pool-source.json",
    ] {
      std::fs::write(backup.join(file_name), format!("old-{file_name}")).unwrap();
      std::fs::write(root.join(file_name), format!("new-{file_name}")).unwrap();
    }
    let exe_backup = compute_file_fingerprint(&backup.join("proxy-gate.exe")).unwrap();
    let config_backup = compute_file_fingerprint(&backup.join("proxy-gate.json")).unwrap();
    let pool_source_backup =
      compute_file_fingerprint(&backup.join("proxy-pool-source.json")).unwrap();
    let transaction = ProxyGateSetupTransaction {
      schema_version: SETUP_TRANSACTION_SCHEMA_VERSION,
      transaction_id,
      phase: "prepared".to_string(),
      gate_was_running: false,
      desired_running: false,
      exe_backup: Some(exe_backup),
      config_backup: Some(config_backup),
      pool_source_backup: Some(pool_source_backup),
    };
    save_json_file(&root.join(SETUP_TRANSACTION_FILE), &transaction).unwrap();

    let adapter = ProxyGateAdapter::new(root.clone());
    assert!(adapter.recover_pending_setup().unwrap());
    for file_name in [
      "proxy-gate.exe",
      "proxy-gate.json",
      "proxy-pool-source.json",
    ] {
      assert_eq!(
        std::fs::read_to_string(root.join(file_name)).unwrap(),
        format!("old-{file_name}")
      );
    }
    assert!(!root.join(SETUP_TRANSACTION_FILE).exists());
    assert!(!root
      .join(SETUP_TRANSACTION_DIR)
      .join(&transaction.transaction_id)
      .exists());
    std::fs::remove_dir_all(root).unwrap();
  }

  #[test]
  fn committed_setup_transaction_is_not_rolled_back() {
    let root = std::env::temp_dir().join(format!(
      "maam-proxy-gate-committed-{}-{}",
      std::process::id(),
      SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let transaction_id = "test-committed".to_string();
    let transaction_root = root.join(SETUP_TRANSACTION_DIR).join(&transaction_id);
    std::fs::create_dir_all(transaction_root.join("backup")).unwrap();
    for file_name in [
      "proxy-gate.exe",
      "proxy-gate.json",
      "proxy-pool-source.json",
    ] {
      std::fs::write(root.join(file_name), format!("committed-{file_name}")).unwrap();
    }
    let transaction = ProxyGateSetupTransaction {
      schema_version: SETUP_TRANSACTION_SCHEMA_VERSION,
      transaction_id,
      phase: "committed".to_string(),
      gate_was_running: false,
      desired_running: false,
      exe_backup: None,
      config_backup: None,
      pool_source_backup: None,
    };
    save_json_file(&root.join(SETUP_TRANSACTION_FILE), &transaction).unwrap();

    let adapter = ProxyGateAdapter::new(root.clone());
    assert!(adapter.recover_pending_setup().unwrap());
    for file_name in [
      "proxy-gate.exe",
      "proxy-gate.json",
      "proxy-pool-source.json",
    ] {
      assert_eq!(
        std::fs::read_to_string(root.join(file_name)).unwrap(),
        format!("committed-{file_name}")
      );
    }
    assert!(!root.join(SETUP_TRANSACTION_FILE).exists());
    std::fs::remove_dir_all(root).unwrap();
  }

  #[test]
  fn tampered_setup_backup_blocks_recovery_without_touching_targets() {
    let root = std::env::temp_dir().join(format!(
      "maam-proxy-gate-tampered-{}-{}",
      std::process::id(),
      SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let transaction_id = "test-tampered".to_string();
    let transaction_root = root.join(SETUP_TRANSACTION_DIR).join(&transaction_id);
    let backup = transaction_root.join("backup");
    std::fs::create_dir_all(&backup).unwrap();
    for file_name in [
      "proxy-gate.exe",
      "proxy-gate.json",
      "proxy-pool-source.json",
    ] {
      std::fs::write(backup.join(file_name), format!("old-{file_name}")).unwrap();
      std::fs::write(root.join(file_name), format!("new-{file_name}")).unwrap();
    }
    let exe_backup = compute_file_fingerprint(&backup.join("proxy-gate.exe")).unwrap();
    let config_backup = compute_file_fingerprint(&backup.join("proxy-gate.json")).unwrap();
    let pool_source_backup =
      compute_file_fingerprint(&backup.join("proxy-pool-source.json")).unwrap();
    std::fs::write(backup.join("proxy-gate.exe"), "tampered").unwrap();
    let transaction = ProxyGateSetupTransaction {
      schema_version: SETUP_TRANSACTION_SCHEMA_VERSION,
      transaction_id,
      phase: "prepared".to_string(),
      gate_was_running: false,
      desired_running: false,
      exe_backup: Some(exe_backup),
      config_backup: Some(config_backup),
      pool_source_backup: Some(pool_source_backup),
    };
    save_json_file(&root.join(SETUP_TRANSACTION_FILE), &transaction).unwrap();

    let adapter = ProxyGateAdapter::new(root.clone());
    assert!(adapter.recover_pending_setup().is_err());
    assert_eq!(
      std::fs::read_to_string(root.join("proxy-gate.exe")).unwrap(),
      "new-proxy-gate.exe"
    );
    assert!(root.join(SETUP_TRANSACTION_FILE).exists());
    std::fs::remove_dir_all(root).unwrap();
  }

  #[test]
  fn health_sort_put_available_first_and_unknown_last() {
    assert_eq!(health_rank(Some("available")), 0);
    assert_eq!(health_rank(Some("handshake_only")), 1);
    assert_eq!(health_rank(Some("unavailable")), 2);
    assert_eq!(health_rank(None), 3);

    let mut entries = vec![
      ProxyGateEntry {
        entry_id: "c".to_string(),
        display_name: String::new(),
        r#type: "socks5".to_string(),
        fingerprint: String::new(),
        duplicate_count: 1,
        chain_depth: None,
        health: None,
        latency_ms: None,
        message: None,
      },
      ProxyGateEntry {
        entry_id: "b".to_string(),
        display_name: String::new(),
        r#type: "socks5".to_string(),
        fingerprint: String::new(),
        duplicate_count: 1,
        chain_depth: None,
        health: Some("handshake_only".to_string()),
        latency_ms: Some(50),
        message: None,
      },
      ProxyGateEntry {
        entry_id: "a".to_string(),
        display_name: String::new(),
        r#type: "socks5".to_string(),
        fingerprint: String::new(),
        duplicate_count: 1,
        chain_depth: None,
        health: Some("available".to_string()),
        latency_ms: Some(80),
        message: None,
      },
    ];
    sort_entries(&mut entries);
    assert_eq!(
      entries
        .iter()
        .map(|entry| entry.entry_id.as_str())
        .collect::<Vec<_>>(),
      vec!["a", "b", "c"]
    );
  }

  fn revision_entry(
    entry_id: &str,
    label: &str,
    proxy_url: &str,
    fingerprint: &str,
  ) -> ProxyPoolRevisionEntry {
    ProxyPoolRevisionEntry {
      entry_id: entry_id.to_string(),
      display_name: label.to_string(),
      proxy_type: proxy_type(proxy_url),
      proxy_url: proxy_url.to_string(),
      fingerprint: fingerprint.to_string(),
    }
  }

  #[test]
  fn proxy_pool_diff_reports_add_remove_fingerprint_endpoint_and_label_changes() {
    let previous = vec![
      revision_entry(
        "socks5:18001",
        "removed",
        "socks5://127.0.0.1:18001",
        "old-removed",
      ),
      revision_entry(
        "http:18002",
        "old label",
        "http://127.0.0.1:18002",
        "old-fingerprint",
      ),
      revision_entry(
        "http:18003",
        "unchanged",
        "http://127.0.0.1:18003",
        "same-fingerprint",
      ),
    ];
    let current = vec![
      revision_entry(
        "http:18002",
        "new label",
        "http://127.0.0.1:19002",
        "new-fingerprint",
      ),
      revision_entry(
        "http:18003",
        "unchanged",
        "http://127.0.0.1:18003",
        "same-fingerprint",
      ),
      revision_entry(
        "socks5:18004",
        "added",
        "socks5://127.0.0.1:18004",
        "new-entry",
      ),
    ];

    let (added, removed, changed) = compute_proxy_pool_diff(&previous, &current);

    assert_eq!(added.len(), 1);
    assert_eq!(added[0].entry_id, "socks5:18004");
    assert_eq!(removed.len(), 1);
    assert_eq!(removed[0].entry_id, "socks5:18001");
    assert_eq!(changed.len(), 1);
    assert_eq!(changed[0].entry_id, "http:18002");
    assert_eq!(
      changed[0].change_kinds,
      vec![
        "fingerprint".to_string(),
        "endpoint".to_string(),
        "label".to_string()
      ]
    );
  }

  #[test]
  fn proxy_pool_diff_affects_only_known_gate_bound_accounts() {
    let config = GateConfig {
      version: 1,
      pool_path: None,
      listen_host: "127.0.0.1".to_string(),
      port_start: 19100,
      port_end: 19199,
      health_target: "https://example.com".to_string(),
      health_interval_seconds: 30,
      allow_handshake_only: false,
      assignments: vec![
        GateConfigAssignment {
          account_id: "muse:drift".to_string(),
          entry_id: "http:18002".to_string(),
          fingerprint: "old-fingerprint".to_string(),
          label: "drift".to_string(),
          port: 19100,
        },
        GateConfigAssignment {
          account_id: "muse:stable".to_string(),
          entry_id: "http:18003".to_string(),
          fingerprint: "same-fingerprint".to_string(),
          label: "stable".to_string(),
          port: 19101,
        },
        GateConfigAssignment {
          account_id: "muse:orphan".to_string(),
          entry_id: "http:18002".to_string(),
          fingerprint: "old-fingerprint".to_string(),
          label: "orphan".to_string(),
          port: 19102,
        },
      ],
    };
    let current = vec![
      revision_entry(
        "http:18002",
        "drift",
        "http://127.0.0.1:18002",
        "new-fingerprint",
      ),
      revision_entry(
        "http:18003",
        "stable",
        "http://127.0.0.1:18003",
        "same-fingerprint",
      ),
    ];
    let accounts = vec![
      ProxyGateAccountRef {
        account_id: "muse:drift".to_string(),
        proxy_url: Some("http://127.0.0.1:19100".to_string()),
      },
      ProxyGateAccountRef {
        account_id: "muse:stable".to_string(),
        proxy_url: Some("http://127.0.0.1:19101".to_string()),
      },
      ProxyGateAccountRef {
        account_id: "muse:manual".to_string(),
        proxy_url: Some("http://127.0.0.1:7890".to_string()),
      },
    ];

    let confirmed = super::ProxyPoolRevisionRecord {
      source_path: "C:/proxy-pools/current.yaml".to_string(),
      revision: "same-revision".to_string(),
      captured_at_ms: 1,
      entries: current.clone(),
    };
    assert_eq!(
      proxy_pool_affected_account_ids(
        &config,
        &current,
        &accounts,
        Some(&confirmed),
        &confirmed.source_path,
      ),
      vec!["muse:drift".to_string()]
    );
    let mut source_changed = proxy_pool_affected_account_ids(
      &config,
      &current,
      &accounts,
      Some(&confirmed),
      "C:/proxy-pools/replaced.yaml",
    );
    source_changed.sort();
    assert_eq!(
      source_changed,
      vec!["muse:drift".to_string(), "muse:stable".to_string()]
    );
  }

  #[test]
  fn proxy_pool_diff_recognizes_gate_assignments_after_range_changes() {
    let config = GateConfig {
      version: 1,
      pool_path: None,
      listen_host: "127.0.0.1".to_string(),
      port_start: 19200,
      port_end: 19299,
      health_target: "https://example.com".to_string(),
      health_interval_seconds: 30,
      allow_handshake_only: false,
      assignments: vec![GateConfigAssignment {
        account_id: "muse:legacy".to_string(),
        entry_id: "http:18002".to_string(),
        fingerprint: "old-fingerprint".to_string(),
        label: "legacy".to_string(),
        port: 19150,
      }],
    };
    let current = vec![revision_entry(
      "http:18002",
      "legacy",
      "http://127.0.0.1:18002",
      "new-fingerprint",
    )];
    let accounts = vec![ProxyGateAccountRef {
      account_id: "muse:legacy".to_string(),
      proxy_url: Some("http://127.0.0.1:19150".to_string()),
    }];

    assert_eq!(
      proxy_pool_affected_account_ids(&config, &current, &accounts, None, ""),
      vec!["muse:legacy".to_string()]
    );
  }

  #[test]
  fn proxy_pool_diff_recognizes_ipv6_loopback_gate_endpoints() {
    let config = GateConfig {
      version: 1,
      pool_path: None,
      listen_host: "::1".to_string(),
      port_start: 19100,
      port_end: 19199,
      health_target: "https://example.com".to_string(),
      health_interval_seconds: 30,
      allow_handshake_only: false,
      assignments: vec![GateConfigAssignment {
        account_id: "muse:ipv6".to_string(),
        entry_id: "http:18002".to_string(),
        fingerprint: "old-fingerprint".to_string(),
        label: "ipv6".to_string(),
        port: 19100,
      }],
    };
    let current = vec![revision_entry(
      "http:18002",
      "ipv6",
      "http://127.0.0.1:18002",
      "new-fingerprint",
    )];
    let accounts = vec![ProxyGateAccountRef {
      account_id: "muse:ipv6".to_string(),
      proxy_url: Some("http://[::1]:19100".to_string()),
    }];

    assert_eq!(gate_endpoint("::1", 19100), "http://[::1]:19100");
    assert_eq!(gate_endpoint_port(Some("http://[::1]:19100")), Some(19100));
    assert_eq!(
      proxy_pool_affected_account_ids(&config, &current, &accounts, None, ""),
      vec!["muse:ipv6".to_string()]
    );
  }

  fn assignment(account_id: &str, port: u16) -> ProxyGateAssignment {
    let (provider_id, uuid) = split_account_id(account_id);
    ProxyGateAssignment {
      account_id: account_id.to_string(),
      provider_id,
      uuid,
      account_alias: None,
      entry_id: "entry-1".to_string(),
      display_name: "Entry 1".to_string(),
      fingerprint: "fingerprint".to_string(),
      port,
      endpoint: format!("http://127.0.0.1:{port}"),
      binding_valid: true,
      allowed: Some(true),
      health: Some("available".to_string()),
      latency_ms: Some(20),
      error: None,
    }
  }

  #[test]
  fn account_relationship_diagnostics_only_checks_gate_endpoints() {
    let accounts = vec![
      ProxyGateAccountRef {
        account_id: "muse:bound".to_string(),
        proxy_url: Some("http://127.0.0.1:19100".to_string()),
      },
      ProxyGateAccountRef {
        account_id: "muse:missing".to_string(),
        proxy_url: Some("http://127.0.0.1:19101".to_string()),
      },
      ProxyGateAccountRef {
        account_id: "muse:mismatch".to_string(),
        proxy_url: Some("http://127.0.0.1:19102".to_string()),
      },
      ProxyGateAccountRef {
        account_id: "muse:manual".to_string(),
        proxy_url: Some("http://127.0.0.1:7890".to_string()),
      },
    ];
    let assignments = vec![
      assignment("muse:bound", 19100),
      assignment("muse:mismatch", 19103),
      assignment("muse:orphan", 19104),
      assignment("muse:duplicate-a", 19105),
      assignment("muse:duplicate-b", 19105),
      assignment("muse:out-of-range", 19200),
    ];

    let report = analyze_gate_accounts(&accounts, &assignments, 19100, 19199);

    assert_eq!(
      report.missing_binding_account_ids,
      vec!["muse:missing".to_string()]
    );
    assert_eq!(
      report.endpoint_mismatch_account_ids,
      vec!["muse:mismatch".to_string()]
    );
    assert_eq!(
      report.orphan_account_ids,
      vec![
        "muse:duplicate-a".to_string(),
        "muse:duplicate-b".to_string(),
        "muse:orphan".to_string(),
        "muse:out-of-range".to_string(),
      ]
    );
    assert_eq!(
      report
        .orphan_assignments
        .iter()
        .map(|item| item.account_id.as_str())
        .collect::<Vec<_>>(),
      vec![
        "muse:duplicate-a",
        "muse:duplicate-b",
        "muse:orphan",
        "muse:out-of-range",
      ]
    );
    assert_eq!(
      report.duplicate_port_account_ids,
      vec![
        "muse:duplicate-a".to_string(),
        "muse:duplicate-b".to_string()
      ]
    );
    assert_eq!(
      report.out_of_range_port_account_ids,
      vec!["muse:out-of-range".to_string()]
    );
  }

  #[test]
  fn account_relationship_diagnostics_ignore_non_gate_proxies() {
    let accounts = vec![
      ProxyGateAccountRef {
        account_id: "muse:manual-socks".to_string(),
        proxy_url: Some("socks5://127.0.0.1:7890".to_string()),
      },
      ProxyGateAccountRef {
        account_id: "muse:manual-http".to_string(),
        proxy_url: Some("http://127.0.0.1:7890".to_string()),
      },
    ];

    let report = analyze_gate_accounts(&accounts, &[], 19100, 19199);

    assert!(report.missing_binding_account_ids.is_empty());
  }

  #[test]
  fn account_relationship_diagnostics_report_binding_health() {
    let accounts = vec![
      ProxyGateAccountRef {
        account_id: "muse:drift".to_string(),
        proxy_url: Some("http://127.0.0.1:19100".to_string()),
      },
      ProxyGateAccountRef {
        account_id: "muse:down".to_string(),
        proxy_url: Some("http://127.0.0.1:19101".to_string()),
      },
    ];
    let mut drift = assignment("muse:drift", 19100);
    drift.binding_valid = false;
    let mut down = assignment("muse:down", 19101);
    down.allowed = Some(false);

    let report = analyze_gate_accounts(&accounts, &[drift, down], 19100, 19199);

    assert_eq!(
      report.invalid_binding_account_ids,
      vec!["muse:drift".to_string()]
    );
    assert_eq!(
      report.unavailable_account_ids,
      vec!["muse:down".to_string()]
    );
  }
}
