use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const EXE_OVERRIDE: &str = "PROXY_GATE_EXE";
const CONFIG_OVERRIDE: &str = "PROXY_GATE_CONFIG";
const POOL_OVERRIDE: &str = "DIEHAO_PROXY_POOL_FILE";
const EXE_FILE: &str = "proxy-gate.exe";
const CONFIG_FILE: &str = "proxy-gate.json";
const CONTROL_FILE: &str = "proxy-gate-control.json";
const STATUS_FILE: &str = "proxy-gate-status.json";
const PROXY_POOL_SOURCE_FILE: &str = "proxy-pool-source.json";
const CONTROL_PROTOCOL_VERSION: u64 = 1;
const CONTROL_SCHEMA_VERSION: u64 = 1;
const MAX_CONTROL_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
const CONTROL_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const CONTROL_READ_TIMEOUT: Duration = Duration::from_secs(15);
const CONTROL_PROBE_TIMEOUT: Duration = Duration::from_secs(45);
const PROCESS_START_TIMEOUT: Duration = Duration::from_secs(30);
const PROCESS_STOP_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyGateEntry {
  pub entry_id: String,
  pub display_name: String,
  pub r#type: String,
  pub fingerprint: String,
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
pub struct ProxyGateProbeSnapshot {
  pub available: bool,
  pub error: Option<String>,
  pub revision: String,
  pub entries: Vec<ProxyGateProbeEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyGateProbeEntry {
  pub entry_id: String,
  pub display_name: String,
  pub r#type: String,
  pub proxy_url: String,
  pub fingerprint: String,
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

pub struct ProxyGateAdapter {
  data_dir: PathBuf,
  managed_child: Mutex<Option<Child>>,
  lifecycle: Mutex<()>,
}

impl ProxyGateAdapter {
  pub fn new(data_dir: PathBuf) -> Self {
    Self {
      data_dir,
      managed_child: Mutex::new(None),
      lifecycle: Mutex::new(()),
    }
  }

  pub fn snapshot(&self) -> ProxyGateSnapshot {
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
      match self.rpc_call(descriptor, "system.snapshot", Map::new(), CONTROL_READ_TIMEOUT) {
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
      match self.rpc_call(
        descriptor,
        "pool.inspect",
        Map::new(),
        CONTROL_READ_TIMEOUT,
      ) {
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
    snapshot.assignments = assignments_from_config_and_status(
      &config,
      &inspected.entries,
      status.as_ref(),
    );
    snapshot.status = status;
    snapshot
  }

  pub fn preflight(&self, provider_id: &str, uuid: &str) -> Result<(), String> {
    let snapshot = self.snapshot();
    if !snapshot.available {
      return Err(snapshot
        .error
        .unwrap_or_else(|| "Proxy Gate 当前不可用".to_string()));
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
      return Err(assignment
        .error
        .clone()
        .unwrap_or_else(|| "Proxy Gate 上游不可用，已阻止打开账号".to_string()));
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
    if let Err(error) = self.start() {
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
    let value = match self.rpc_call(
      &descriptor,
      "pool.probe",
      Map::new(),
      CONTROL_PROBE_TIMEOUT,
    ) {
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
    let _lifecycle = self
      .lifecycle
      .lock()
      .map_err(|_| "Proxy Gate 生命周期锁不可用".to_string())?;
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
    let _lifecycle = self
      .lifecycle
      .lock()
      .map_err(|_| "Proxy Gate 生命周期锁不可用".to_string())?;
    let live_descriptor = self.live_descriptor().ok();
    let shutdown_result = live_descriptor.as_ref().map(|descriptor| {
      self.rpc_call(descriptor, "system.shutdown", Map::new(), CONTROL_READ_TIMEOUT)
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
      let detail = shutdown_error
        .unwrap_or_else(|| "Proxy Gate 在 shutdown 后仍未退出".to_string());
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
    if provider_id.trim().is_empty() || uuid.trim().is_empty() {
      return Err("providerId 和 uuid 不能为空".to_string());
    }
    if entry_id.trim().is_empty() {
      return Err("请选择一个代理池入口".to_string());
    }
    self.start()?;
    let descriptor = self.require_live_descriptor()?;
    let account_id = gate_account_id(provider_id, uuid);
    let mut params = Map::new();
    params.insert("accountId".to_string(), Value::String(account_id.clone()));
    params.insert(
      "entryId".to_string(),
      Value::String(entry_id.trim().to_string()),
    );
    let value = self.rpc_call(
      &descriptor,
      "assignment.assign",
      params,
      CONTROL_PROBE_TIMEOUT,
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
    if provider_id.trim().is_empty() || uuid.trim().is_empty() {
      return Err("providerId 和 uuid 不能为空".to_string());
    }
    self.start()?;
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

  pub fn set_pool_source(&self, source_path: &str) -> Result<(), String> {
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
    self.start()?;
    let descriptor = self.require_live_descriptor()?;
    let mut params = Map::new();
    params.insert(
      "sourcePath".to_string(),
      Value::String(source.display().to_string()),
    );
    self.rpc_call(
      &descriptor,
      "pool.setSource",
      params,
      CONTROL_READ_TIMEOUT,
    )?;
    self.save_pool_selection(&source)?;
    Ok(())
  }

  fn require_live_descriptor(&self) -> Result<ControlDescriptor, String> {
    self
      .live_descriptor()
      .map_err(|error| format!("Proxy Gate PGCP/1 控制面不可用：{error}"))
  }

  fn live_descriptor(&self) -> Result<ControlDescriptor, String> {
    let descriptor = self.read_control_descriptor()?;
    self.probe_control_hello(&descriptor)?;
    Ok(descriptor)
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

  fn probe_control_hello(&self, descriptor: &ControlDescriptor) -> Result<(), String> {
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
      return Err("Proxy Gate 控制面 hello 身份不匹配".to_string());
    }
    Ok(())
  }

  fn rpc_call(
    &self,
    descriptor: &ControlDescriptor,
    method: &str,
    params: Map<String, Value>,
    timeout: Duration,
  ) -> Result<Value, String> {
    descriptor.validate()?;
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
      return Err(format!("PGCP/1 客户端不接受未知方法：{method}"));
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
    read_response(&mut reader, 1)?;

    let read_timeout = if timeout > CONTROL_READ_TIMEOUT {
      timeout
    } else {
      CONTROL_READ_TIMEOUT
    };
    reader
      .get_mut()
      .set_read_timeout(Some(read_timeout))
      .map_err(|_| "无法设置 Proxy Gate 控制面读取超时".to_string())?;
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

  fn ensure_config(&self) -> Result<GateConfig, String> {
    let path = self.config_path();
    if path.exists() {
      return read_config(&path);
    }
    let config = GateConfig {
      version: 1,
      pool_path: self.selected_pool_path().or_else(|| {
        self
          .discovered_pool_paths()
          .ok()
          .and_then(|sources| (sources.len() == 1).then(|| sources[0].clone()))
      }),
      listen_host: "127.0.0.1".to_string(),
      port_start: 19100,
      port_end: 19199,
      health_target: "https://muse.ai/".to_string(),
      health_interval_seconds: 60,
      allow_handshake_only: true,
      assignments: Vec::new(),
    };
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
  fs::write(&temp, bytes).map_err(|_| "无法写入 Proxy Gate 临时配置".to_string())?;
  if path.exists() {
    fs::remove_file(path).map_err(|_| "无法替换 Proxy Gate 配置".to_string())?;
  }
  fs::rename(&temp, path).map_err(|_| "无法保存 Proxy Gate 配置".to_string())
}

fn connect_control(descriptor: &ControlDescriptor) -> Result<TcpStream, String> {
  let address = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), descriptor.port);
  let stream = TcpStream::connect_timeout(&address, CONTROL_CONNECT_TIMEOUT)
    .map_err(|_| "无法连接 Proxy Gate PGCP/1 控制面".to_string())?;
  stream
    .set_read_timeout(Some(CONTROL_READ_TIMEOUT))
    .map_err(|_| "无法设置 Proxy Gate 控制面读取超时".to_string())?;
  stream
    .set_write_timeout(Some(CONTROL_READ_TIMEOUT))
    .map_err(|_| "无法设置 Proxy Gate 控制面写入超时".to_string())?;
  stream
    .set_nodelay(true)
    .map_err(|_| "无法设置 Proxy Gate 控制面 TCP_NODELAY".to_string())?;
  Ok(stream)
}

fn hello_params(descriptor: &ControlDescriptor) -> Value {
  json!({
    "token": descriptor.token,
    "instanceId": descriptor.instance_id,
    "protocolVersion": descriptor.protocol_version,
  })
}

fn write_json_line(stream: &mut TcpStream, value: &Value) -> Result<(), String> {
  let mut bytes =
    serde_json::to_vec(value).map_err(|_| "无法序列化 PGCP/1 请求".to_string())?;
  bytes.push(b'\n');
  stream
    .write_all(&bytes)
    .and_then(|_| stream.flush())
    .map_err(|_| "写入 Proxy Gate PGCP/1 请求失败".to_string())
}

fn read_response(
  reader: &mut BufReader<TcpStream>,
  expected_id: u64,
) -> Result<Value, String> {
  let line = read_limited_line(reader)?;
  let response: Value = serde_json::from_slice(&line)
    .map_err(|_| "Proxy Gate 返回了无效的 PGCP/1 JSON".to_string())?;
  let object = response
    .as_object()
    .ok_or_else(|| "Proxy Gate PGCP/1 响应不是对象".to_string())?;
  if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
    return Err("Proxy Gate PGCP/1 响应缺少 jsonrpc=2.0".to_string());
  }
  if object.get("id").and_then(Value::as_u64) != Some(expected_id) {
    return Err("Proxy Gate PGCP/1 响应 ID 不匹配".to_string());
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
    return Err(format!("Proxy Gate 控制请求失败 [{code}]：{message}"));
  }
  object
    .get("result")
    .cloned()
    .ok_or_else(|| "Proxy Gate PGCP/1 响应缺少 result".to_string())
}

fn read_limited_line(reader: &mut BufReader<TcpStream>) -> Result<Vec<u8>, String> {
  let mut frame = Vec::new();
  loop {
    let available = reader
      .fill_buf()
      .map_err(|_| "读取 Proxy Gate PGCP/1 响应失败".to_string())?;
    if available.is_empty() {
      return Err("Proxy Gate 在响应完成前关闭了控制连接".to_string());
    }
    let take = available
      .iter()
      .position(|byte| *byte == b'\n')
      .map(|position| position + 1)
      .unwrap_or(available.len());
    if frame.len() + take > MAX_CONTROL_RESPONSE_BYTES {
      return Err("Proxy Gate PGCP/1 响应超过 4 MiB 上限".to_string());
    }
    let has_newline = available.get(take.saturating_sub(1)) == Some(&b'\n');
    frame.extend_from_slice(&available[..take]);
    reader.consume(take);
    if has_newline {
      break;
    }
  }
  while frame.last().is_some_and(|byte| *byte == b'\n' || *byte == b'\r') {
    frame.pop();
  }
  Ok(frame)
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
        .or_else(|| {
          configured.map(|item| format!("http://{}:{}", config.listen_host, item.port))
        })
        .unwrap_or_default();
      let port = configured
        .map(|item| item.port)
        .or_else(|| port_from_endpoint(&endpoint))
        .unwrap_or(0);
      let binding_valid = runtime
        .map(|item| item.binding_valid)
        .unwrap_or_else(|| {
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

fn assignment_from_runtime(
  assignment: &ProxyGateRuntimeAssignment,
) -> Option<ProxyGateAssignment> {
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
        endpoint: format!("http://{}:{}", config.listen_host, assignment.port),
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

#[cfg(windows)]
fn configure_hidden_process(command: &mut Command) {
  use std::os::windows::process::CommandExt;
  command.creation_flags(0x08000000);
}

#[cfg(not(windows))]
fn configure_hidden_process(_command: &mut Command) {}

#[cfg(test)]
mod tests {
  use super::{
    gate_account_id, health_rank, is_lower_hex, port_from_endpoint, proxy_type, sort_entries,
    split_account_id, ProxyGateEntry,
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
}
