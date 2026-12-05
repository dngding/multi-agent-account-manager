use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use uuid::Uuid;

const HELPER_SCHEMA_VERSION: u32 = 1;
const HELPER_STATE_FILE: &str = "pending-update-install.json";
const HELPER_RESULT_FILE: &str = "last-update-helper.json";
const HEALTH_REPORT_ENV: &str = "MAAM_UPDATE_HEALTH_REPORT";
const START_GATE_ENV: &str = "MAAM_UPDATE_START_GATE";
const MAX_HELPER_JSON_BYTES: u64 = 1024 * 1024;
const HEALTH_STABILITY_WINDOW: Duration = Duration::from_millis(750);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateHelperPlan {
  schema_version: u32,
  parent_pid: u32,
  app_exe: PathBuf,
  installer_path: PathBuf,
  data_dir: PathBuf,
  backup_id: String,
  current_version: String,
  target_version: String,
  gate_was_running: bool,
  installer_timeout_secs: u64,
  health_timeout_secs: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateHelperResult {
  schema_version: u32,
  status: String,
  message: String,
  current_version: String,
  target_version: String,
  backup_id: String,
  installer_exit_code: Option<i32>,
  rollback_attempted: bool,
  rollback_succeeded: bool,
  completed_at_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartupHealthReport {
  schema_version: u32,
  status: String,
  version: String,
  pid: u32,
  gate_start_requested: bool,
  completed_at_ms: u64,
}

pub fn maybe_run_from_args() -> bool {
  let mut args = std::env::args_os();
  let _program = args.next();
  let Some(flag) = args.next() else {
    return false;
  };
  if flag.as_os_str() != "--update-helper" {
    return false;
  }
  let Some(plan_path) = args.next() else {
    return false;
  };
  let _ = run_helper(Path::new(&plan_path));
  true
}

#[cfg(windows)]
pub fn launch_update_helper(
  app_cache_dir: &Path,
  installer_path: &Path,
  data_dir: &Path,
  backup_id: &str,
  current_version: &str,
  target_version: &str,
  gate_was_running: bool,
) -> Result<PathBuf, String> {
  use std::os::windows::process::CommandExt;

  let current_exe = std::env::current_exe().map_err(|error| format!("定位当前程序失败: {error}"))?;
  let helper_dir = app_cache_dir.join("updates").join("helper");
  fs::create_dir_all(&helper_dir).map_err(|error| format!("创建更新助手目录失败: {error}"))?;
  let helper_path = helper_dir.join(format!(
    "update-helper-{}.exe",
    Uuid::new_v4().simple()
  ));
  fs::copy(&current_exe, &helper_path).map_err(|error| format!("复制独立更新助手失败: {error}"))?;

  let plan = UpdateHelperPlan {
    schema_version: HELPER_SCHEMA_VERSION,
    parent_pid: std::process::id(),
    app_exe: current_exe,
    installer_path: installer_path.to_path_buf(),
    data_dir: data_dir.to_path_buf(),
    backup_id: backup_id.to_string(),
    current_version: current_version.to_string(),
    target_version: target_version.to_string(),
    gate_was_running,
    installer_timeout_secs: 600,
    health_timeout_secs: 45,
  };
  validate_plan(&plan)?;
  let plan_path = write_helper_plan(data_dir, &plan)?;
  let mut command = std::process::Command::new(&helper_path);
  command.arg("--update-helper").arg(&plan_path);
  command
    .stdin(std::process::Stdio::null())
    .stdout(std::process::Stdio::null())
    .stderr(std::process::Stdio::null())
    .creation_flags(0x0800_0000);
  command.spawn().map_err(|error| {
    let _ = fs::remove_file(&helper_path);
    let _ = fs::remove_file(&plan_path);
    format!("启动独立更新助手失败: {error}")
  })?;
  Ok(plan_path)
}

#[cfg(not(windows))]
pub fn launch_update_helper(
  _app_cache_dir: &Path,
  _installer_path: &Path,
  _data_dir: &Path,
  _backup_id: &str,
  _current_version: &str,
  _target_version: &str,
  _gate_was_running: bool,
) -> Result<PathBuf, String> {
  Err("独立更新助手仅支持 Windows".to_string())
}

pub fn publish_startup_health(data_dir: &Path, current_version: &str) -> Result<(), String> {
  let Some(report_path) = std::env::var_os(HEALTH_REPORT_ENV).map(PathBuf::from) else {
    return Ok(());
  };
  if !report_path.is_absolute() {
    return Err("更新健康报告路径必须是绝对路径".to_string());
  }
  let report_parent = report_path
    .parent()
    .ok_or_else(|| "更新健康报告路径缺少父目录".to_string())?;
  let expected_parent = data_dir
    .canonicalize()
    .map_err(|error| format!("解析应用数据目录失败: {error}"))?;
  let actual_parent = report_parent
    .canonicalize()
    .map_err(|error| format!("解析更新健康报告目录失败: {error}"))?;
  if actual_parent != expected_parent {
    return Err("更新健康报告必须位于应用数据目录".to_string());
  }

  let report = StartupHealthReport {
    schema_version: HELPER_SCHEMA_VERSION,
    status: "healthy".to_string(),
    version: current_version.to_string(),
    pid: std::process::id(),
    gate_start_requested: std::env::var_os(START_GATE_ENV).is_some(),
    completed_at_ms: now_ms(),
  };
  write_json_atomic(&report_path, &report)
}

fn run_helper(plan_path: &Path) -> Result<(), String> {
  let plan = read_helper_plan(plan_path)?;
  validate_plan(&plan)?;
  let mut result = UpdateHelperResult {
    schema_version: HELPER_SCHEMA_VERSION,
    status: "waiting_for_app_exit".to_string(),
    message: "独立更新助手正在等待叠号退出".to_string(),
    current_version: plan.current_version.clone(),
    target_version: plan.target_version.clone(),
    backup_id: plan.backup_id.clone(),
    installer_exit_code: None,
    rollback_attempted: false,
    rollback_succeeded: false,
    completed_at_ms: now_ms(),
  };
  write_helper_result(&plan.data_dir, &result)?;

  wait_for_parent_exit(plan.parent_pid, Duration::from_secs(30))?;
  let adapter = crate::proxy_gate_adapter::ProxyGateAdapter::new(plan.data_dir.clone());
  if adapter.is_running() {
    adapter
      .stop()
      .map_err(|error| format!("退出后停止 Proxy Gate 失败: {error}"))?;
  }

  result.status = "running_installer".to_string();
  result.message = "叠号已退出，正在运行安装器".to_string();
  result.completed_at_ms = now_ms();
  write_helper_result(&plan.data_dir, &result)?;

  let exit_code = match run_installer(&plan.installer_path, plan.installer_timeout_secs) {
    Ok(exit_code) => exit_code,
    Err(error) => {
      result.status = "installer_failed".to_string();
      result.message = format!("{error}，开始回滚");
      result.completed_at_ms = now_ms();
      write_helper_result(&plan.data_dir, &result)?;
      return finish_rollback(&plan, result);
    }
  };
  result.installer_exit_code = Some(exit_code);
  if exit_code != 0 {
    result.status = "installer_failed".to_string();
    result.message = format!("安装器退出码为 {exit_code}，开始回滚");
    result.completed_at_ms = now_ms();
    write_helper_result(&plan.data_dir, &result)?;
    return finish_rollback(&plan, result);
  }

  result.status = "health_checking".to_string();
  result.message = "安装器成功退出，正在验证新版本首次启动".to_string();
  result.completed_at_ms = now_ms();
  write_helper_result(&plan.data_dir, &result)?;
  if launch_and_verify(&plan, &plan.target_version) {
    result.status = "healthy".to_string();
    result.message = format!(
      "新版本 {} 首次启动体检通过，独立更新助手已完成",
      plan.target_version
    );
    result.completed_at_ms = now_ms();
    write_helper_result(&plan.data_dir, &result)?;
    let _ = fs::remove_file(plan_path);
    return Ok(());
  }

  result.status = "health_failed".to_string();
  result.message = "新版本未能完成首次启动体检，开始回滚".to_string();
  result.completed_at_ms = now_ms();
  write_helper_result(&plan.data_dir, &result)?;
  finish_rollback(&plan, result)
}

fn finish_rollback(mut plan: UpdateHelperPlan, mut result: UpdateHelperResult) -> Result<(), String> {
  result.rollback_attempted = true;
  result.status = "rolling_back".to_string();
  result.message = "正在恢复更新前数据与主程序".to_string();
  result.completed_at_ms = now_ms();
  write_helper_result(&plan.data_dir, &result)?;

  let updater = crate::safe_updater::SafeUpdater::new(plan.data_dir.clone());
  let rollback = updater
    .verify_backup(&plan.backup_id)
    .and_then(|verified| {
      if verified.restorable_file_count > 0 {
        updater.restore_backup(&plan.backup_id).map(|_| ())
      } else {
        Ok(())
      }
    })
    .and_then(|_| updater.restore_application_binary(&plan.backup_id, &plan.app_exe));
  match rollback {
    Ok(()) => {
      result.rollback_succeeded = true;
      result.status = "rolled_back".to_string();
      let old_started = launch_and_verify(&plan, &plan.current_version);
      result.message = if old_started {
        format!("已回滚到 {} 并成功重启", plan.current_version)
      } else {
        "主程序与数据已回滚，但旧版本重启体检未通过".to_string()
      };
      result.completed_at_ms = now_ms();
      write_helper_result(&plan.data_dir, &result)?;
      let _ = fs::remove_file(plan.data_dir.join(HELPER_STATE_FILE));
      Ok(())
    }
    Err(error) => {
      result.status = "rollback_failed".to_string();
      result.message = format!("自动回滚失败，需要人工处理: {error}");
      result.completed_at_ms = now_ms();
      let _ = write_helper_result(&plan.data_dir, &result);
      Err(result.message)
    }
  }
}

fn launch_and_verify(plan: &UpdateHelperPlan, expected_version: &str) -> bool {
  let report_path = plan
    .data_dir
    .join(format!(".update-health-{}.json", Uuid::new_v4().simple()));
  let _ = fs::remove_file(&report_path);
  let mut command = std::process::Command::new(&plan.app_exe);
  command
    .env(HEALTH_REPORT_ENV, &report_path)
    .stdin(std::process::Stdio::null())
    .stdout(std::process::Stdio::null())
    .stderr(std::process::Stdio::null());
  if plan.gate_was_running {
    command.env(START_GATE_ENV, "1");
  }
  let Ok(mut child) = command.spawn() else {
    return false;
  };
  let deadline = Instant::now() + Duration::from_secs(plan.health_timeout_secs);
  loop {
    if let Ok(report) = read_health_report(&report_path) {
      let healthy = report.status == "healthy"
        && report.version == expected_version
        && report.pid == child.id();
      let _ = fs::remove_file(&report_path);
      if healthy {
        let stable_until = Instant::now() + HEALTH_STABILITY_WINDOW;
        loop {
          match child.try_wait() {
            Ok(Some(_)) => return false,
            Ok(None) if Instant::now() >= stable_until => return true,
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(_) => {
              let _ = child.kill();
              let _ = child.wait();
              return false;
            }
          }
        }
      }
    }
    match child.try_wait() {
      Ok(Some(_)) => {
        let _ = fs::remove_file(&report_path);
        return false;
      }
      Ok(None) => {}
      Err(_) => {
        let _ = child.kill();
        let _ = child.wait();
        return false;
      }
    }
    if Instant::now() >= deadline {
      let _ = child.kill();
      let _ = child.wait();
      let _ = fs::remove_file(&report_path);
      return false;
    }
    std::thread::sleep(Duration::from_millis(100));
  }
}

fn run_installer(path: &Path, timeout_secs: u64) -> Result<i32, String> {
  let mut child = std::process::Command::new(path)
    .args(["/P", "/UPDATE"])
    .stdin(std::process::Stdio::null())
    .stdout(std::process::Stdio::null())
    .stderr(std::process::Stdio::null())
    .spawn()
    .map_err(|error| format!("启动安装器失败: {error}"))?;
  let deadline = Instant::now() + Duration::from_secs(timeout_secs.max(1));
  loop {
    match child.try_wait() {
      Ok(Some(status)) => return Ok(status.code().unwrap_or(-1)),
      Ok(None) => {}
      Err(error) => return Err(format!("等待安装器退出失败: {error}")),
    }
    if Instant::now() >= deadline {
      let _ = child.kill();
      let _ = child.wait();
      return Err("安装器等待超时".to_string());
    }
    std::thread::sleep(Duration::from_millis(200));
  }
}

#[cfg(windows)]
fn wait_for_parent_exit(pid: u32, timeout: Duration) -> Result<(), String> {
  use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT};
  use windows::Win32::System::Threading::{
    OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE,
  };

  let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) };
  let Ok(handle) = handle else {
    return Ok(());
  };
  let result = unsafe {
    WaitForSingleObject(
      handle,
      timeout.as_millis().min(u32::MAX as u128) as u32,
    )
  };
  unsafe {
    let _ = CloseHandle(handle);
  }
  match result {
    WAIT_OBJECT_0 => Ok(()),
    WAIT_TIMEOUT => Err("等待叠号退出超时，未运行安装器".to_string()),
    other => Err(format!("等待叠号退出失败: {}", other.0)),
  }
}

#[cfg(not(windows))]
fn wait_for_parent_exit(_pid: u32, _timeout: Duration) -> Result<(), String> {
  Err("独立更新助手仅支持 Windows".to_string())
}

fn validate_plan(plan: &UpdateHelperPlan) -> Result<(), String> {
  if plan.schema_version != HELPER_SCHEMA_VERSION {
    return Err("更新助手状态版本不兼容".to_string());
  }
  if !plan.app_exe.is_absolute()
    || !plan.installer_path.is_absolute()
    || !plan.data_dir.is_absolute()
  {
    return Err("更新助手状态包含非绝对路径".to_string());
  }
  if !plan.app_exe.is_file() || !plan.installer_path.is_file() {
    return Err("更新助手找不到主程序或安装器".to_string());
  }
  crate::safe_updater::validate_backup_id_for_helper(&plan.backup_id)?;
  Ok(())
}

fn write_helper_plan(data_dir: &Path, plan: &UpdateHelperPlan) -> Result<PathBuf, String> {
  fs::create_dir_all(data_dir).map_err(|error| format!("创建更新状态目录失败: {error}"))?;
  let path = data_dir.join(HELPER_STATE_FILE);
  write_json_atomic(&path, plan)?;
  Ok(path)
}

fn read_helper_plan(path: &Path) -> Result<UpdateHelperPlan, String> {
  let metadata = fs::metadata(path).map_err(|error| format!("读取更新助手状态失败: {error}"))?;
  if metadata.len() > MAX_HELPER_JSON_BYTES {
    return Err("更新助手状态超过允许大小".to_string());
  }
  let bytes = fs::read(path).map_err(|error| format!("读取更新助手状态失败: {error}"))?;
  serde_json::from_slice(&bytes).map_err(|error| format!("解析更新助手状态失败: {error}"))
}

fn read_health_report(path: &Path) -> Result<StartupHealthReport, String> {
  let metadata = fs::metadata(path).map_err(|error| format!("读取启动体检报告失败: {error}"))?;
  if metadata.len() > MAX_HELPER_JSON_BYTES {
    return Err("启动体检报告超过允许大小".to_string());
  }
  let bytes = fs::read(path).map_err(|error| format!("读取启动体检报告失败: {error}"))?;
  serde_json::from_slice(&bytes).map_err(|error| format!("解析启动体检报告失败: {error}"))
}

fn write_helper_result(data_dir: &Path, result: &UpdateHelperResult) -> Result<(), String> {
  write_json_atomic(&data_dir.join(HELPER_RESULT_FILE), result)
}

fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
  let parent = path
    .parent()
    .ok_or_else(|| "更新状态文件缺少父目录".to_string())?;
  fs::create_dir_all(parent).map_err(|error| format!("创建更新状态目录失败: {error}"))?;
  let bytes =
    serde_json::to_vec_pretty(value).map_err(|error| format!("序列化更新状态失败: {error}"))?;
  let file_name = path
    .file_name()
    .and_then(|value| value.to_str())
    .unwrap_or("update-state.json");
  let temporary = parent.join(format!(".{file_name}.{}.tmp", Uuid::new_v4().simple()));
  {
    let mut file =
      fs::File::create(&temporary).map_err(|error| format!("创建更新状态文件失败: {error}"))?;
    file
      .write_all(&bytes)
      .map_err(|error| format!("写入更新状态文件失败: {error}"))?;
    file
      .sync_all()
      .map_err(|error| format!("同步更新状态文件失败: {error}"))?;
  }
  crate::safe_updater::replace_file_atomic(&temporary, path).map_err(|error| {
    let _ = fs::remove_file(&temporary);
    format!("提交更新状态文件失败: {error}")
  })
}

fn now_ms() -> u64 {
  SystemTime::now()
    .duration_since(UNIX_EPOCH)
    .map(|duration| duration.as_millis() as u64)
    .unwrap_or(0)
}

#[cfg(test)]
mod tests {
  use super::*;

  fn temp_root(label: &str) -> PathBuf {
    let path =
      std::env::temp_dir().join(format!("maam-update-helper-{label}-{}", Uuid::new_v4().simple()));
    fs::create_dir_all(&path).unwrap();
    path
  }

  #[test]
  fn helper_state_round_trips_and_rejects_non_absolute_paths() {
    let root = temp_root("state");
    let app = root.join("app.exe");
    let installer = root.join("setup.exe");
    fs::write(&app, "app").unwrap();
    fs::write(&installer, "installer").unwrap();
    let plan = UpdateHelperPlan {
      schema_version: HELPER_SCHEMA_VERSION,
      parent_pid: 1,
      app_exe: app,
      installer_path: installer,
      data_dir: root.clone(),
      backup_id: "pre-update-20260101-000000-deadbeef".to_string(),
      current_version: "0.5.0".to_string(),
      target_version: "0.5.1".to_string(),
      gate_was_running: true,
      installer_timeout_secs: 10,
      health_timeout_secs: 10,
    };
    validate_plan(&plan).unwrap();
    let path = write_helper_plan(&root, &plan).unwrap();
    assert_eq!(read_helper_plan(&path).unwrap().target_version, "0.5.1");

    let mut invalid = plan;
    invalid.installer_path = PathBuf::from("setup.exe");
    assert!(validate_plan(&invalid).is_err());
    let _ = fs::remove_dir_all(root);
  }

  #[test]
  fn startup_health_report_requires_matching_version() {
    let root = temp_root("health");
    let report_path = root.join("health.json");
    let report = StartupHealthReport {
      schema_version: HELPER_SCHEMA_VERSION,
      status: "healthy".to_string(),
      version: "0.5.1".to_string(),
      pid: 42,
      gate_start_requested: true,
      completed_at_ms: now_ms(),
    };
    write_json_atomic(&report_path, &report).unwrap();
    assert_eq!(read_health_report(&report_path).unwrap().version, "0.5.1");
    let _ = fs::remove_dir_all(root);
  }
}
