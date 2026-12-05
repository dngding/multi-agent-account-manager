use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Manager};
use uuid::Uuid;

const DATA_DIR_OVERRIDE_ENV: &str = "DIEHAO_DATA_DIR";
const BACKUP_ROOT_DIR: &str = "update-backups";
const BACKUP_PREFIX: &str = "pre-update-";
const MANIFEST_FILE: &str = "backup-manifest.json";
const PENDING_RESTORE_FILE: &str = "pending-update-restore.json";
const RESTORE_RESULT_FILE: &str = "last-update-restore.json";
const BACKUP_SCHEMA_VERSION: u32 = 1;
const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;
const KEEP_BACKUPS: usize = 3;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateBackupManifest {
  schema_version: u32,
  backup_id: String,
  created_at_ms: u64,
  current_version: String,
  target_version: String,
  files: Vec<UpdateBackupFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateBackupFile {
  pub kind: String,
  pub file_name: String,
  pub sha256: String,
  pub size: u64,
  pub restorable: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateBackupInfo {
  pub backup_id: String,
  pub backup_path: String,
  pub created_at_ms: u64,
  pub current_version: String,
  pub target_version: String,
  pub files: Vec<UpdateBackupFile>,
  pub restorable_file_count: usize,
  pub verified: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateRestoreOutcome {
  pub backup_id: String,
  pub restored_files: Vec<String>,
  pub skipped_files: Vec<String>,
  pub gate_was_running: bool,
  pub message: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreparedUpdateBackup {
  pub backup_id: String,
  pub backup_dir: String,
  pub restorable_file_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PendingRestore {
  schema_version: u32,
  backup_id: String,
  requested_at_ms: u64,
  #[serde(default)]
  gate_was_running: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct RestoreResult {
  status: String,
  backup_id: String,
  message: String,
  restored_files: Vec<String>,
  skipped_files: Vec<String>,
  gate_was_running: bool,
  completed_at_ms: u64,
}

#[derive(Debug, Clone)]
struct BackupCandidate {
  kind: &'static str,
  source: PathBuf,
  restorable: bool,
}

#[derive(Debug)]
struct PreparedRestoreFile {
  kind: String,
  target: PathBuf,
  incoming: PathBuf,
  snapshot: Option<PathBuf>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct RestoreEvidenceFile {
  kind: String,
  target: String,
  incoming: String,
  snapshot: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct RestoreTransactionEvidence {
  schema_version: u32,
  transaction_id: String,
  backup_id: String,
  status: String,
  started_at_ms: u64,
  updated_at_ms: u64,
  failed_target: Option<String>,
  error: Option<String>,
  rolled_back_file_count: usize,
  rollback_error: Option<String>,
  files: Vec<RestoreEvidenceFile>,
}

struct RestoreTransaction {
  backup_id: String,
  evidence_dir: PathBuf,
  evidence_path: PathBuf,
  evidence: RestoreTransactionEvidence,
  files: Vec<PreparedRestoreFile>,
}

struct RestoreCommitFailure {
  failed_target: PathBuf,
  error: String,
  rolled_back_file_count: usize,
  rollback_error: Option<String>,
}

#[derive(Clone)]
pub struct SafeUpdater {
  data_dir: PathBuf,
}

impl SafeUpdater {
  pub fn new(data_dir: PathBuf) -> Self {
    Self { data_dir }
  }

  pub fn create_backup(
    &self,
    current_version: &str,
    target_version: &str,
  ) -> Result<UpdateBackupInfo, String> {
    fs::create_dir_all(&self.data_dir).map_err(|error| format!("创建应用数据目录失败: {error}"))?;
    let backup_root = self.backup_root();
    fs::create_dir_all(&backup_root).map_err(|error| format!("创建更新备份目录失败: {error}"))?;

    let created_at_ms = now_ms();
    let backup_id = format!(
      "{}{}-{}",
      BACKUP_PREFIX,
      compact_utc_timestamp(created_at_ms),
      &Uuid::new_v4().simple().to_string()[..8]
    );
    validate_backup_id(&backup_id)?;
    let backup_dir = backup_root.join(&backup_id);
    let files_dir = backup_dir.join("files");
    let created_dir = fs::create_dir_all(&files_dir)
      .map_err(|error| format!("创建本次更新备份目录失败: {error}"))?;
    let _ = created_dir;

    let operation = (|| -> Result<UpdateBackupManifest, String> {
      let candidates = self.backup_candidates();
      let mut files = Vec::new();
      let mut application_binary_found = false;

      for candidate in candidates {
        if !candidate.source.is_file() {
          continue;
        }
        reject_symlink(&candidate.source)?;
        let extension = candidate
          .source
          .extension()
          .and_then(|value| value.to_str())
          .unwrap_or("bin");
        let stored_name = format!("{}-{}", candidate.kind, sanitize_extension(extension));
        let destination = files_dir.join(&stored_name);
        copy_file_synced(&candidate.source, &destination)?;
        let size = fs::metadata(&destination)
          .map_err(|error| format!("读取备份文件信息失败: {error}"))?
          .len();
        let sha256 = compute_file_sha256_hex(&destination)?;
        if candidate.kind == "application" {
          application_binary_found = true;
        }
        files.push(UpdateBackupFile {
          kind: candidate.kind.to_string(),
          file_name: stored_name,
          sha256,
          size,
          restorable: candidate.restorable,
        });
      }

      if !application_binary_found {
        return Err("无法备份当前叠号主程序，已取消更新".to_string());
      }

      let manifest = UpdateBackupManifest {
        schema_version: BACKUP_SCHEMA_VERSION,
        backup_id: backup_id.clone(),
        created_at_ms,
        current_version: current_version.to_string(),
        target_version: target_version.to_string(),
        files,
      };
      write_json_atomic(&backup_dir.join(MANIFEST_FILE), &manifest)?;
      verify_manifest_files(&backup_dir, &manifest)?;
      Ok(manifest)
    })();

    let manifest = match operation {
      Ok(manifest) => manifest,
      Err(error) => {
        let _ = fs::remove_dir_all(&backup_dir);
        return Err(error);
      }
    };

    self.prune_old_backups(&backup_id);
    Ok(manifest_to_info(&backup_dir, manifest, true))
  }

  pub fn list_backups(&self) -> Result<Vec<UpdateBackupInfo>, String> {
    let backup_root = self.backup_root();
    if !backup_root.is_dir() {
      return Ok(Vec::new());
    }

    let mut backups = Vec::new();
    for entry in fs::read_dir(&backup_root)
      .map_err(|error| format!("读取更新备份目录失败: {error}"))?
      .flatten()
    {
      let path = entry.path();
      let backup_id = match path.file_name().and_then(|value| value.to_str()) {
        Some(value) if path.is_dir() && validate_backup_id(value).is_ok() => value.to_string(),
        _ => continue,
      };
      if let Ok(manifest) = read_manifest(&path, &backup_id) {
        backups.push(manifest_to_info(&path, manifest, false));
      }
    }
    backups.sort_by(|left, right| {
      right
        .created_at_ms
        .cmp(&left.created_at_ms)
        .then_with(|| right.backup_id.cmp(&left.backup_id))
    });
    Ok(backups)
  }

  pub fn verify_backup(&self, backup_id: &str) -> Result<UpdateBackupInfo, String> {
    validate_backup_id(backup_id)?;
    let backup_dir = self.backup_root().join(backup_id);
    let manifest = read_manifest(&backup_dir, backup_id)?;
    verify_manifest_files(&backup_dir, &manifest)?;
    Ok(manifest_to_info(&backup_dir, manifest, true))
  }

  pub fn schedule_restore(
    &self,
    backup_id: &str,
    gate_was_running: bool,
  ) -> Result<UpdateBackupInfo, String> {
    let verified = self.verify_backup(backup_id)?;
    let plan = PendingRestore {
      schema_version: BACKUP_SCHEMA_VERSION,
      backup_id: backup_id.to_string(),
      requested_at_ms: now_ms(),
      gate_was_running,
    };
    write_json_atomic(&self.data_dir.join(PENDING_RESTORE_FILE), &plan)?;
    Ok(verified)
  }

  pub(crate) fn restore_backup(&self, backup_id: &str) -> Result<UpdateRestoreOutcome, String> {
    let backup_dir = self.backup_root().join(backup_id);
    let manifest = read_manifest(&backup_dir, backup_id)?;
    let skipped_files = {
      manifest
        .files
        .into_iter()
        .filter(|file| !file.restorable)
        .map(|file| file.kind)
        .collect::<Vec<_>>()
    };
    let mut transaction = self.prepare_restore_transaction(backup_id)?;
    let restored_files = transaction
      .files
      .iter()
      .map(|file| file.kind.clone())
      .collect::<Vec<_>>();

    let commit_result = commit_prepared_restore(&mut transaction.files, replace_file_atomic);
    if let Err(failure) = commit_result {
      transaction.evidence.status = if failure.rollback_error.is_some() {
        "rollback_failed".to_string()
      } else {
        "rolled_back".to_string()
      };
      transaction.evidence.updated_at_ms = now_ms();
      transaction.evidence.failed_target = Some(failure.failed_target.display().to_string());
      transaction.evidence.error = Some(failure.error.clone());
      transaction.evidence.rolled_back_file_count = failure.rolled_back_file_count;
      transaction.evidence.rollback_error = failure.rollback_error.clone();
      let evidence_write_error =
        write_json_atomic(&transaction.evidence_path, &transaction.evidence).err();

      if failure.rollback_error.is_none() {
        cleanup_restore_transaction(&transaction);
        return Err(format!(
          "恢复 {} 失败，已按相反顺序回滚 {} 个已替换文件：{}",
          failure.failed_target.display(),
          failure.rolled_back_file_count,
          failure.error
        ));
      }

      let evidence_detail = evidence_write_error
        .map(|error| format!("；现场清单更新也失败：{error}"))
        .unwrap_or_default();
      return Err(format!(
        "恢复 {} 失败，回滚时也发生错误：{}。已替换 {} 个文件。恢复现场保留在：{}{}",
        failure.failed_target.display(),
        failure
          .rollback_error
          .unwrap_or_else(|| "未知回滚错误".to_string()),
        failure.rolled_back_file_count,
        transaction.evidence_dir.display(),
        evidence_detail
      ));
    }

    transaction.evidence.status = "restored".to_string();
    transaction.evidence.updated_at_ms = now_ms();
    let evidence_write_error =
      write_json_atomic(&transaction.evidence_path, &transaction.evidence).err();
    cleanup_restore_transaction(&transaction);

    let message = match evidence_write_error {
      Some(error) => format!(
        "已恢复 {} 个文件；事务证据写入失败，但数据已通过逐文件原子替换提交：{error}",
        restored_files.len()
      ),
      None => format!(
        "已恢复 {} 个文件，包括可用的账号、Gate 配置和 Gate 程序；主程序自动回滚仍需独立更新助手。",
        restored_files.len()
      ),
    };
    Ok(UpdateRestoreOutcome {
      backup_id: transaction.backup_id.clone(),
      message,
      restored_files,
      skipped_files,
      gate_was_running: false,
    })
  }

  pub(crate) fn restore_application_binary(
    &self,
    backup_id: &str,
    destination: &Path,
  ) -> Result<(), String> {
    validate_backup_id(backup_id)?;
    if !destination.is_absolute() {
      return Err("主程序回滚目标必须是绝对路径".to_string());
    }
    let backup_dir = self.backup_root().join(backup_id);
    let manifest = read_manifest(&backup_dir, backup_id)?;
    verify_manifest_files(&backup_dir, &manifest)?;
    let application = manifest
      .files
      .iter()
      .find(|file| file.kind == "application")
      .ok_or_else(|| "更新备份中没有主程序文件".to_string())?;
    validate_stored_file_name(&application.file_name)?;
    let source = backup_dir.join("files").join(&application.file_name);
    reject_symlink(&source)?;
    let incoming = restore_temporary_path(
      destination,
      &Uuid::new_v4().simple().to_string(),
      "helper-rollback",
    )?;
    remove_file_if_present(&incoming)?;
    if let Err(error) = copy_file_synced(&source, &incoming) {
      let _ = fs::remove_file(&incoming);
      return Err(error);
    }
    let actual = match compute_file_sha256_hex(&incoming) {
      Ok(actual) => actual,
      Err(error) => {
        let _ = fs::remove_file(&incoming);
        return Err(error);
      }
    };
    if !actual.eq_ignore_ascii_case(&application.sha256) {
      let _ = fs::remove_file(&incoming);
      return Err("主程序回滚暂存文件 SHA-256 不匹配".to_string());
    }
    replace_file_atomic(&incoming, destination).map_err(|error| {
      let _ = fs::remove_file(&incoming);
      format!("原子替换主程序失败: {error}")
    })
  }

  fn prepare_restore_transaction(&self, backup_id: &str) -> Result<RestoreTransaction, String> {
    let verified = self.verify_backup(backup_id)?;
    let backup_dir = self.backup_root().join(backup_id);
    let manifest = read_manifest(&backup_dir, backup_id)?;
    let transaction_id = Uuid::new_v4().simple().to_string();
    let evidence_dir = self
      .data_dir
      .join(format!(".restore-transaction-{transaction_id}"));
    fs::create_dir_all(&evidence_dir)
      .map_err(|error| format!("创建恢复事务现场目录失败: {error}"))?;
    let evidence_path = evidence_dir.join("restore-transaction.json");
    let started_at_ms = now_ms();
    let mut prepared_files = Vec::new();
    let mut evidence_files = Vec::new();

    let prepare_result = (|| -> Result<(), String> {
      for file in &manifest.files {
        if !file.restorable {
          continue;
        }
        let target_name = restore_target_name(&file.kind)
          .ok_or_else(|| format!("备份文件类型不可恢复: {}", file.kind))?;
        validate_stored_file_name(&file.file_name)?;
        let source = backup_dir.join("files").join(&file.file_name);
        let target = self.data_dir.join(target_name);
        reject_symlink_if_present(&target)?;
        let target_metadata = match fs::metadata(&target) {
          Ok(metadata) if metadata.is_file() => Some(metadata),
          Ok(_) => return Err(format!("恢复目标不是普通文件: {}", target.display())),
          Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
          Err(error) => {
            return Err(format!(
              "读取恢复目标信息失败 {}: {error}",
              target.display()
            ));
          }
        };

        let incoming = restore_temporary_path(&target, &transaction_id, "incoming")?;
        remove_file_if_present(&incoming)?;
        if let Err(error) = copy_file_synced(&source, &incoming) {
          let _ = fs::remove_file(&incoming);
          return Err(error);
        }
        let incoming_sha256 = match compute_file_sha256_hex(&incoming) {
          Ok(sha256) => sha256,
          Err(error) => {
            let _ = fs::remove_file(&incoming);
            return Err(error);
          }
        };
        if !incoming_sha256.eq_ignore_ascii_case(&file.sha256) {
          let _ = fs::remove_file(&incoming);
          return Err(format!("暂存文件 SHA-256 不匹配: {}", file.kind));
        }

        let snapshot = if target_metadata.is_some() {
          let snapshot_path = restore_temporary_path(&target, &transaction_id, "snapshot")?;
          if let Err(error) = remove_file_if_present(&snapshot_path) {
            let _ = fs::remove_file(&incoming);
            return Err(error);
          }
          if let Err(error) = copy_file_synced(&target, &snapshot_path) {
            let _ = fs::remove_file(&snapshot_path);
            let _ = fs::remove_file(&incoming);
            return Err(error);
          }
          Some(snapshot_path)
        } else {
          None
        };

        evidence_files.push(RestoreEvidenceFile {
          kind: file.kind.clone(),
          target: target.display().to_string(),
          incoming: incoming.display().to_string(),
          snapshot: snapshot.as_ref().map(|path| path.display().to_string()),
        });
        prepared_files.push(PreparedRestoreFile {
          kind: file.kind.clone(),
          target,
          incoming,
          snapshot,
        });
      }

      if prepared_files.is_empty() {
        return Err("该备份没有可在当前应用内恢复的配置文件".to_string());
      }
      Ok(())
    })();

    if let Err(error) = prepare_result {
      cleanup_prepared_files(&prepared_files);
      let _ = fs::remove_dir_all(&evidence_dir);
      return Err(error);
    }

    let evidence = RestoreTransactionEvidence {
      schema_version: BACKUP_SCHEMA_VERSION,
      transaction_id,
      backup_id: verified.backup_id.clone(),
      status: "prepared".to_string(),
      started_at_ms,
      updated_at_ms: now_ms(),
      failed_target: None,
      error: None,
      rolled_back_file_count: 0,
      rollback_error: None,
      files: evidence_files,
    };
    if let Err(error) = write_json_atomic(&evidence_path, &evidence) {
      cleanup_prepared_files(&prepared_files);
      let _ = fs::remove_dir_all(&evidence_dir);
      return Err(format!("写入恢复事务清单失败: {error}"));
    }

    Ok(RestoreTransaction {
      backup_id: verified.backup_id,
      evidence_dir,
      evidence_path,
      evidence,
      files: prepared_files,
    })
  }

  fn backup_candidates(&self) -> Vec<BackupCandidate> {
    let mut candidates = vec![
      BackupCandidate {
        kind: "application",
        source: std::env::current_exe().unwrap_or_default(),
        restorable: false,
      },
      BackupCandidate {
        kind: "accounts",
        source: self.data_dir.join("accounts.json"),
        restorable: true,
      },
      BackupCandidate {
        kind: "gate-config",
        source: self.data_dir.join("proxy-gate.json"),
        restorable: true,
      },
      BackupCandidate {
        kind: "gate-control",
        source: self.data_dir.join("proxy-gate-control.json"),
        restorable: false,
      },
      BackupCandidate {
        kind: "gate-status",
        source: self.data_dir.join("proxy-gate-status.json"),
        restorable: false,
      },
      BackupCandidate {
        kind: "pool-source",
        source: self.data_dir.join("proxy-pool-source.json"),
        restorable: true,
      },
      BackupCandidate {
        kind: "pool-revision",
        source: self.data_dir.join("proxy-pool-revision.json"),
        restorable: true,
      },
      BackupCandidate {
        kind: "gate-migration",
        source: self
          .data_dir
          .join(crate::proxy_gate_migration::MIGRATION_STATE_FILE),
        restorable: true,
      },
      BackupCandidate {
        kind: "site-adapters",
        source: self.data_dir.join("site_adapters.json"),
        restorable: true,
      },
      BackupCandidate {
        kind: "gate-binary",
        source: self.data_dir.join("proxy-gate.exe"),
        restorable: true,
      },
    ];

    if let Some(custom_gate_path) = std::env::var_os("PROXY_GATE_EXE") {
      let custom_gate_path = PathBuf::from(custom_gate_path);
      if custom_gate_path.is_absolute() && custom_gate_path != self.data_dir.join("proxy-gate.exe")
      {
        candidates.push(BackupCandidate {
          kind: "gate-binary-external",
          source: custom_gate_path,
          restorable: false,
        });
      }
    }
    candidates
  }

  fn backup_root(&self) -> PathBuf {
    self.data_dir.join(BACKUP_ROOT_DIR)
  }

  fn prune_old_backups(&self, keep_id: &str) {
    let backup_root = self.backup_root();
    let Ok(entries) = fs::read_dir(&backup_root) else {
      return;
    };
    let pending_backup_id = match read_pending_restore_id(&self.data_dir) {
      Ok(backup_id) => backup_id,
      Err(_) => return,
    };
    let mut backups = entries
      .flatten()
      .filter_map(|entry| {
        let path = entry.path();
        let id = path.file_name()?.to_str()?.to_string();
        if !path.is_dir() || validate_backup_id(&id).is_err() {
          return None;
        }
        let created_at_ms = read_manifest(&path, &id)
          .map(|manifest| manifest.created_at_ms)
          .unwrap_or(0);
        Some((id, path, created_at_ms))
      })
      .collect::<Vec<_>>();
    backups.sort_by(|left, right| right.2.cmp(&left.2).then_with(|| right.0.cmp(&left.0)));

    let mut kept = 0usize;
    for (id, path, _) in backups {
      let protected = id == keep_id
        || pending_backup_id
          .as_deref()
          .is_some_and(|pending_id| pending_id == id.as_str());
      if protected || kept < KEEP_BACKUPS {
        kept += 1;
        continue;
      }
      let _ = fs::remove_dir_all(path);
    }
  }
}

pub fn resolve_data_dir(app: &AppHandle) -> Result<PathBuf, String> {
  if let Some(override_dir) = std::env::var_os(DATA_DIR_OVERRIDE_ENV) {
    let path = PathBuf::from(override_dir);
    if !path.is_absolute() {
      return Err(format!("{DATA_DIR_OVERRIDE_ENV} 必须是绝对路径"));
    }
    fs::create_dir_all(&path).map_err(|error| format!("创建应用数据目录失败: {error}"))?;
    return Ok(path);
  }
  app
    .path()
    .app_data_dir()
    .map_err(|error| format!("获取应用数据目录失败: {error}"))
}

pub fn prepare_update_backup(
  app: &AppHandle,
  target_version: &str,
) -> Result<PreparedUpdateBackup, String> {
  let data_dir = resolve_data_dir(app)?;
  let current_version = app.package_info().version.to_string();
  let backup = SafeUpdater::new(data_dir).create_backup(&current_version, target_version)?;
  Ok(PreparedUpdateBackup {
    backup_id: backup.backup_id,
    backup_dir: backup.backup_path,
    restorable_file_count: backup.restorable_file_count,
  })
}

pub fn has_pending_restore(data_dir: &Path) -> Result<bool, String> {
  let plan_path = data_dir.join(PENDING_RESTORE_FILE);
  match fs::symlink_metadata(&plan_path) {
    Ok(_) => Ok(true),
    Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
    Err(error) => Err(format!("读取待恢复计划信息失败: {error}")),
  }
}

pub fn apply_pending_restore(data_dir: &Path) -> Result<Option<UpdateRestoreOutcome>, String> {
  let plan_path = data_dir.join(PENDING_RESTORE_FILE);
  if !has_pending_restore(data_dir)? {
    return Ok(None);
  }
  if let Err(error) = reject_symlink_if_present(&plan_path) {
    let message = format!("读取待恢复计划失败: {error}");
    let _ = write_restore_result(data_dir, "", Err(&message));
    return Err(message);
  }
  let plan: PendingRestore = match read_json_limited(&plan_path) {
    Ok(plan) => plan,
    Err(error) => {
      let message = format!("读取待恢复计划失败: {error}");
      let _ = write_restore_result(data_dir, "", Err(&message));
      return Err(message);
    }
  };
  if plan.schema_version != BACKUP_SCHEMA_VERSION {
    let error = format!("不支持的恢复计划版本: {}", plan.schema_version);
    let _ = write_restore_result(data_dir, &plan.backup_id, Err(&error));
    return Err(error);
  }
  if let Err(error) = validate_backup_id(&plan.backup_id) {
    let _ = write_restore_result(data_dir, &plan.backup_id, Err(&error));
    return Err(error);
  }

  let updater = SafeUpdater::new(data_dir.to_path_buf());
  let mut outcome = match updater.restore_backup(&plan.backup_id) {
    Ok(outcome) => outcome,
    Err(error) => {
      let _ = write_restore_result(data_dir, &plan.backup_id, Err(&error));
      return Err(error);
    }
  };
  outcome.gate_was_running = plan.gate_was_running;

  if let Err(error) = write_restore_result(data_dir, &plan.backup_id, Ok(&outcome)) {
    let message = format!("恢复已完成，但写入恢复结果失败: {error}");
    let _ = write_restore_result(data_dir, &plan.backup_id, Err(&message));
    return Err(message);
  }
  Ok(Some(outcome))
}

pub fn complete_pending_restore(data_dir: &Path, backup_id: &str) -> Result<(), String> {
  let pending_backup_id = read_pending_restore_id(data_dir)?
    .ok_or_else(|| "恢复计划意外消失，无法确认 Gate 状态已处理".to_string())?;
  if pending_backup_id != backup_id {
    return Err(format!(
      "恢复计划已被替换：期望 {backup_id}，当前 {pending_backup_id}"
    ));
  }
  let plan_path = data_dir.join(PENDING_RESTORE_FILE);
  fs::remove_file(&plan_path).map_err(|error| format!("删除恢复计划失败: {error}"))
}

fn read_pending_restore_id(data_dir: &Path) -> Result<Option<String>, String> {
  let plan_path = data_dir.join(PENDING_RESTORE_FILE);
  match fs::symlink_metadata(&plan_path) {
    Ok(_) => {}
    Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
    Err(error) => return Err(format!("读取恢复计划信息失败: {error}")),
  }
  reject_symlink_if_present(&plan_path)?;
  let plan: PendingRestore = read_json_limited(&plan_path)?;
  if plan.schema_version != BACKUP_SCHEMA_VERSION {
    return Err(format!("不支持的恢复计划版本: {}", plan.schema_version));
  }
  validate_backup_id(&plan.backup_id)?;
  Ok(Some(plan.backup_id))
}

fn restore_target_name(kind: &str) -> Option<&'static str> {
  match kind {
    "accounts" => Some("accounts.json"),
    "gate-config" => Some("proxy-gate.json"),
    "pool-source" => Some("proxy-pool-source.json"),
    "pool-revision" => Some("proxy-pool-revision.json"),
    "site-adapters" => Some("site_adapters.json"),
    "gate-binary" => Some("proxy-gate.exe"),
    _ => None,
  }
}

fn commit_prepared_restore<F>(
  files: &mut [PreparedRestoreFile],
  mut replace: F,
) -> Result<(), RestoreCommitFailure>
where
  F: FnMut(&Path, &Path) -> Result<(), String>,
{
  let mut applied_count = 0usize;
  for index in 0..files.len() {
    let file = &files[index];
    if let Err(error) = replace(&file.incoming, &file.target) {
      let rollback_result = rollback_prepared_restore(&mut files[..applied_count], &mut replace);
      let (rolled_back_file_count, rollback_error) = match rollback_result {
        Ok(()) => (applied_count, None),
        Err((rolled_back, rollback_error)) => (rolled_back, Some(rollback_error)),
      };
      return Err(RestoreCommitFailure {
        failed_target: files[index].target.clone(),
        error,
        rolled_back_file_count,
        rollback_error,
      });
    }
    applied_count += 1;
  }
  Ok(())
}

fn rollback_prepared_restore<F>(
  applied_files: &mut [PreparedRestoreFile],
  replace: &mut F,
) -> Result<(), (usize, String)>
where
  F: FnMut(&Path, &Path) -> Result<(), String>,
{
  let mut rolled_back = 0usize;
  for file in applied_files.iter_mut().rev() {
    let result = if let Some(snapshot) = file.snapshot.as_ref() {
      replace(snapshot, &file.target)
    } else if file.target.exists() {
      fs::remove_file(&file.target).map_err(|error| format!("删除本次新恢复文件失败: {error}"))
    } else {
      Ok(())
    };
    if let Err(error) = result {
      return Err((
        rolled_back,
        format!("回滚 {} 失败：{error}", file.target.display()),
      ));
    }
    rolled_back += 1;
  }
  Ok(())
}

fn restore_temporary_path(
  target: &Path,
  transaction_id: &str,
  role: &str,
) -> Result<PathBuf, String> {
  let parent = target
    .parent()
    .ok_or_else(|| "恢复目标缺少父目录".to_string())?;
  let file_name = target
    .file_name()
    .and_then(|value| value.to_str())
    .ok_or_else(|| "恢复目标文件名异常".to_string())?;
  Ok(parent.join(format!(".{file_name}.restore-{transaction_id}-{role}.tmp")))
}

fn cleanup_restore_transaction(transaction: &RestoreTransaction) {
  cleanup_prepared_files(&transaction.files);
  let _ = fs::remove_dir_all(&transaction.evidence_dir);
}

fn cleanup_prepared_files(files: &[PreparedRestoreFile]) {
  for file in files {
    let _ = fs::remove_file(&file.incoming);
    if let Some(snapshot) = file.snapshot.as_ref() {
      let _ = fs::remove_file(snapshot);
    }
  }
}

fn remove_file_if_present(path: &Path) -> Result<(), String> {
  match fs::remove_file(path) {
    Ok(()) => Ok(()),
    Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
    Err(error) => Err(format!("删除临时文件失败 {}: {error}", path.display())),
  }
}

fn write_restore_result(
  data_dir: &Path,
  backup_id: &str,
  result: Result<&UpdateRestoreOutcome, &String>,
) -> Result<(), String> {
  let payload = match result {
    Ok(outcome) => RestoreResult {
      status: "restored".to_string(),
      backup_id: backup_id.to_string(),
      message: outcome.message.clone(),
      restored_files: outcome.restored_files.clone(),
      skipped_files: outcome.skipped_files.clone(),
      gate_was_running: outcome.gate_was_running,
      completed_at_ms: now_ms(),
    },
    Err(error) => RestoreResult {
      status: "failed".to_string(),
      backup_id: backup_id.to_string(),
      message: (*error).clone(),
      restored_files: Vec::new(),
      skipped_files: Vec::new(),
      gate_was_running: false,
      completed_at_ms: now_ms(),
    },
  };
  write_json_atomic(&data_dir.join(RESTORE_RESULT_FILE), &payload)
}

fn manifest_to_info(
  backup_dir: &Path,
  manifest: UpdateBackupManifest,
  verified: bool,
) -> UpdateBackupInfo {
  let restorable_file_count = manifest.files.iter().filter(|file| file.restorable).count();
  UpdateBackupInfo {
    backup_id: manifest.backup_id,
    backup_path: backup_dir.display().to_string(),
    created_at_ms: manifest.created_at_ms,
    current_version: manifest.current_version,
    target_version: manifest.target_version,
    files: manifest.files,
    restorable_file_count,
    verified,
  }
}

fn read_manifest(backup_dir: &Path, expected_id: &str) -> Result<UpdateBackupManifest, String> {
  let manifest_path = backup_dir.join(MANIFEST_FILE);
  reject_symlink(&manifest_path)?;
  let manifest: UpdateBackupManifest = read_json_limited(&manifest_path)?;
  if manifest.schema_version != BACKUP_SCHEMA_VERSION {
    return Err(format!("备份清单版本不兼容: {}", manifest.schema_version));
  }
  if manifest.backup_id != expected_id {
    return Err("备份清单 ID 与目录不一致".to_string());
  }
  let mut kinds = HashSet::new();
  let mut file_names = HashSet::new();
  let mut restore_targets = HashSet::new();
  for file in &manifest.files {
    if !kinds.insert(file.kind.as_str()) {
      return Err(format!("备份清单包含重复文件类型: {}", file.kind));
    }
    if !file_names.insert(file.file_name.as_str()) {
      return Err(format!("备份清单包含重复文件名: {}", file.file_name));
    }
    validate_stored_file_name(&file.file_name)?;
    if file.sha256.len() != 64 || !file.sha256.chars().all(|ch| ch.is_ascii_hexdigit()) {
      return Err("备份清单包含无效 SHA-256".to_string());
    }
    if file.restorable {
      let target_name = restore_target_name(&file.kind)
        .ok_or_else(|| format!("备份清单将未知类型标记为可恢复: {}", file.kind))?;
      if !restore_targets.insert(target_name) {
        return Err("备份清单包含重复恢复目标".to_string());
      }
    }
  }
  Ok(manifest)
}

fn verify_manifest_files(backup_dir: &Path, manifest: &UpdateBackupManifest) -> Result<(), String> {
  for file in &manifest.files {
    let path = backup_dir.join("files").join(&file.file_name);
    if !path.is_file() {
      return Err(format!("备份文件缺失: {}", file.kind));
    }
    reject_symlink(&path)?;
    let size = fs::metadata(&path)
      .map_err(|error| format!("读取备份文件大小失败: {error}"))?
      .len();
    if size != file.size {
      return Err(format!("备份文件大小不匹配: {}", file.kind));
    }
    let actual = compute_file_sha256_hex(&path)?;
    if !actual.eq_ignore_ascii_case(&file.sha256) {
      return Err(format!("备份文件 SHA-256 不匹配: {}", file.kind));
    }
  }
  Ok(())
}

fn copy_file_synced(source: &Path, destination: &Path) -> Result<(), String> {
  if let Some(parent) = destination.parent() {
    fs::create_dir_all(parent).map_err(|error| format!("创建备份文件目录失败: {error}"))?;
  }
  fs::copy(source, destination)
    .map_err(|error| format!("复制备份文件失败 {}: {error}", source.display()))?;
  fs::OpenOptions::new()
    .read(true)
    .write(true)
    .open(destination)
    .and_then(|file| file.sync_all())
    .map_err(|error| format!("同步备份文件失败: {error}"))
}

fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
  let parent = path
    .parent()
    .ok_or_else(|| "JSON 目标缺少父目录".to_string())?;
  fs::create_dir_all(parent).map_err(|error| format!("创建 JSON 目录失败: {error}"))?;
  let bytes =
    serde_json::to_vec_pretty(value).map_err(|error| format!("序列化 JSON 失败: {error}"))?;
  let file_name = path
    .file_name()
    .and_then(|value| value.to_str())
    .unwrap_or("data.json");
  let temporary = parent.join(format!(".{file_name}.{}.tmp", Uuid::new_v4().simple()));
  {
    let mut file =
      fs::File::create(&temporary).map_err(|error| format!("创建 JSON 临时文件失败: {error}"))?;
    file
      .write_all(&bytes)
      .map_err(|error| format!("写入 JSON 临时文件失败: {error}"))?;
    file
      .sync_all()
      .map_err(|error| format!("同步 JSON 临时文件失败: {error}"))?;
  }
  replace_file_atomic(&temporary, path).map_err(|error| {
    let _ = fs::remove_file(&temporary);
    format!("原子提交 JSON 文件失败: {error}")
  })
}

pub(crate) fn replace_file_atomic(source: &Path, destination: &Path) -> Result<(), String> {
  #[cfg(windows)]
  {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{
      MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };

    let source_wide = source
      .as_os_str()
      .encode_wide()
      .chain(std::iter::once(0))
      .collect::<Vec<_>>();
    let destination_wide = destination
      .as_os_str()
      .encode_wide()
      .chain(std::iter::once(0))
      .collect::<Vec<_>>();
    unsafe {
      MoveFileExW(
        PCWSTR(source_wide.as_ptr()),
        PCWSTR(destination_wide.as_ptr()),
        MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
      )
      .map_err(|error| {
        format!(
          "MoveFileExW 原子替换失败 {} -> {}: {error}",
          source.display(),
          destination.display()
        )
      })
    }
  }

  #[cfg(not(windows))]
  {
    fs::rename(source, destination).map_err(|error| {
      format!(
        "原子替换失败 {} -> {}: {error}",
        source.display(),
        destination.display()
      )
    })
  }
}

fn read_json_limited<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T, String> {
  let metadata = fs::metadata(path).map_err(|error| format!("读取 JSON 文件信息失败: {error}"))?;
  if metadata.len() > MAX_MANIFEST_BYTES {
    return Err("JSON 文件超过允许大小".to_string());
  }
  let content = fs::read(path).map_err(|error| format!("读取 JSON 文件失败: {error}"))?;
  serde_json::from_slice(&content).map_err(|error| format!("解析 JSON 文件失败: {error}"))
}

fn validate_backup_id(backup_id: &str) -> Result<(), String> {
  if backup_id.len() < BACKUP_PREFIX.len() + 9
    || backup_id.len() > 96
    || !backup_id.starts_with(BACKUP_PREFIX)
    || !backup_id
      .chars()
      .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'))
    || backup_id.contains("..")
  {
    return Err("备份 ID 不合法".to_string());
  }
  Ok(())
}

pub(crate) fn validate_backup_id_for_helper(backup_id: &str) -> Result<(), String> {
  validate_backup_id(backup_id)
}

fn validate_stored_file_name(file_name: &str) -> Result<(), String> {
  let mut components = Path::new(file_name).components();
  let first = components.next();
  if !matches!(first, Some(Component::Normal(_))) || components.next().is_some() {
    return Err("备份清单包含非法文件路径".to_string());
  }
  if file_name.trim().is_empty()
    || file_name.contains('/')
    || file_name.contains('\\')
    || file_name.contains("..")
  {
    return Err("备份清单包含非法文件路径".to_string());
  }
  Ok(())
}

fn sanitize_extension(extension: &str) -> &'static str {
  if extension.eq_ignore_ascii_case("json") {
    "json"
  } else if extension.eq_ignore_ascii_case("exe") {
    "exe"
  } else {
    "bin"
  }
}

fn reject_symlink(path: &Path) -> Result<(), String> {
  let metadata =
    fs::symlink_metadata(path).map_err(|error| format!("读取文件元数据失败: {error}"))?;
  if metadata.file_type().is_symlink() {
    return Err(format!("拒绝处理符号链接: {}", path.display()));
  }
  Ok(())
}

fn reject_symlink_if_present(path: &Path) -> Result<(), String> {
  if path.exists() || fs::symlink_metadata(path).is_ok() {
    reject_symlink(path)?;
  }
  Ok(())
}

pub fn compute_file_sha256_hex(path: &Path) -> Result<String, String> {
  let mut file =
    fs::File::open(path).map_err(|error| format!("打开文件计算 SHA-256 失败: {error}"))?;
  let mut hasher = Sha256::new();
  let mut buffer = [0u8; 32 * 1024];
  loop {
    let read = file
      .read(&mut buffer)
      .map_err(|error| format!("读取文件计算 SHA-256 失败: {error}"))?;
    if read == 0 {
      break;
    }
    hasher.update(&buffer[..read]);
  }
  Ok(format!("{:x}", hasher.finalize()))
}

fn now_ms() -> u64 {
  SystemTime::now()
    .duration_since(UNIX_EPOCH)
    .map(|duration| duration.as_millis() as u64)
    .unwrap_or(0)
}

fn compact_utc_timestamp(timestamp_ms: u64) -> String {
  let total_seconds = (timestamp_ms / 1000) as i64;
  let days = total_seconds.div_euclid(86_400);
  let seconds_of_day = total_seconds.rem_euclid(86_400);
  let (year, month, day) = civil_from_days(days);
  let hour = seconds_of_day / 3_600;
  let minute = (seconds_of_day % 3_600) / 60;
  let second = seconds_of_day % 60;
  format!("{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}")
}

fn civil_from_days(days_since_epoch: i64) -> (i64, i64, i64) {
  let z = days_since_epoch + 719_468;
  let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
  let day_of_era = z - era * 146_097;
  let year_of_era =
    (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
  let mut year = year_of_era + era * 400;
  let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
  let month_prime = (5 * day_of_year + 2) / 153;
  let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
  let month = month_prime + if month_prime < 10 { 3 } else { -9 };
  year += if month <= 2 { 1 } else { 0 };
  (year, month, day)
}

#[cfg(test)]
mod tests {
  use super::*;

  fn temp_root(label: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
      "maam-safe-updater-{label}-{}",
      Uuid::new_v4().simple()
    ));
    fs::create_dir_all(&path).unwrap();
    path
  }

  #[test]
  fn backup_copies_allowlisted_files_and_verifies_hashes() {
    let root = temp_root("backup");
    fs::write(root.join("accounts.json"), r#"{"accounts":[]}"#).unwrap();
    fs::write(root.join("proxy-gate.json"), r#"{"version":1}"#).unwrap();
    fs::write(root.join("secret.txt"), "must-not-be-copied").unwrap();

    let updater = SafeUpdater::new(root.clone());
    let info = updater.create_backup("0.2.4", "0.2.5").unwrap();
    assert!(info.verified);
    assert!(info.files.iter().any(|file| file.kind == "accounts"));
    assert!(info.files.iter().all(|file| file.kind != "secret"));
    let verified = updater.verify_backup(&info.backup_id).unwrap();
    assert!(verified.verified);
    let _ = fs::remove_dir_all(root);
  }

  #[test]
  fn restore_replaces_allowlisted_data_files() {
    let root = temp_root("restore");
    fs::write(root.join("accounts.json"), "before").unwrap();
    let updater = SafeUpdater::new(root.clone());
    let info = updater.create_backup("0.2.4", "0.2.5").unwrap();
    fs::write(root.join("accounts.json"), "after").unwrap();
    let outcome = updater.restore_backup(&info.backup_id).unwrap();
    assert!(outcome.restored_files.iter().any(|kind| kind == "accounts"));
    assert_eq!(
      fs::read_to_string(root.join("accounts.json")).unwrap(),
      "before"
    );
    let _ = fs::remove_dir_all(root);
  }

  #[test]
  fn helper_can_restore_the_application_binary_from_a_verified_backup() {
    let root = temp_root("restore-application");
    fs::write(root.join("accounts.json"), "accounts-before").unwrap();
    let updater = SafeUpdater::new(root.clone());
    let info = updater.create_backup("0.5.0", "0.5.1").unwrap();
    let backup = updater
      .verify_backup(&info.backup_id)
      .unwrap()
      .files
      .into_iter()
      .find(|file| file.kind == "application")
      .unwrap();
    let destination = root.join("installed-app.exe");
    fs::write(&destination, "new-version").unwrap();
    updater
      .restore_application_binary(&info.backup_id, &destination)
      .unwrap();
    assert_eq!(compute_file_sha256_hex(&destination).unwrap(), backup.sha256);
    let _ = fs::remove_dir_all(root);
  }

  #[test]
  fn restore_rolls_back_all_applied_files_when_a_later_replace_fails() {
    let root = temp_root("restore-rollback");
    fs::write(root.join("accounts.json"), "accounts-before").unwrap();
    fs::write(root.join("proxy-gate.json"), "gate-before").unwrap();
    let updater = SafeUpdater::new(root.clone());
    let info = updater.create_backup("0.2.4", "0.2.5").unwrap();
    fs::write(root.join("accounts.json"), "accounts-after").unwrap();
    fs::write(root.join("proxy-gate.json"), "gate-after").unwrap();

    let mut transaction = updater
      .prepare_restore_transaction(&info.backup_id)
      .unwrap();
    let mut incoming_replacements = 0usize;
    let failure = commit_prepared_restore(&mut transaction.files, |source, target| {
      if source
        .file_name()
        .and_then(|value| value.to_str())
        .is_some_and(|name| name.ends_with("-incoming.tmp"))
      {
        incoming_replacements += 1;
        if incoming_replacements == 2 {
          return Err("injected replacement failure".to_string());
        }
      }
      replace_file_atomic(source, target)
    })
    .unwrap_err();

    assert!(failure.rollback_error.is_none());
    assert_eq!(failure.rolled_back_file_count, 1);
    assert_eq!(
      fs::read_to_string(root.join("accounts.json")).unwrap(),
      "accounts-after"
    );
    assert_eq!(
      fs::read_to_string(root.join("proxy-gate.json")).unwrap(),
      "gate-after"
    );
    cleanup_restore_transaction(&transaction);
    let _ = fs::remove_dir_all(root);
  }

  #[test]
  fn rollback_failure_preserves_transaction_evidence() {
    let root = temp_root("rollback-evidence");
    fs::write(root.join("accounts.json"), "accounts-before").unwrap();
    fs::write(root.join("proxy-gate.json"), "gate-before").unwrap();
    let updater = SafeUpdater::new(root.clone());
    let info = updater.create_backup("0.2.4", "0.2.5").unwrap();
    fs::write(root.join("accounts.json"), "accounts-after").unwrap();
    fs::write(root.join("proxy-gate.json"), "gate-after").unwrap();

    let mut transaction = updater
      .prepare_restore_transaction(&info.backup_id)
      .unwrap();
    let mut incoming_replacements = 0usize;
    let failure = commit_prepared_restore(&mut transaction.files, |source, target| {
      let file_name = source
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or_default();
      if file_name.ends_with("-incoming.tmp") {
        incoming_replacements += 1;
        if incoming_replacements == 2 {
          return Err("injected commit failure".to_string());
        }
      }
      if file_name.ends_with("-snapshot.tmp") {
        return Err("injected rollback failure".to_string());
      }
      replace_file_atomic(source, target)
    })
    .unwrap_err();

    assert!(failure.rollback_error.is_some());
    assert_eq!(failure.rolled_back_file_count, 0);
    assert!(transaction.evidence_dir.is_dir());
    cleanup_restore_transaction(&transaction);
    let _ = fs::remove_dir_all(root);
  }

  #[test]
  fn failed_pending_restore_keeps_plan_for_manual_recovery() {
    let root = temp_root("pending-retained");
    let plan = PendingRestore {
      schema_version: BACKUP_SCHEMA_VERSION,
      backup_id: "pre-update-20260101-000000-deadbeef".to_string(),
      requested_at_ms: now_ms(),
      gate_was_running: false,
    };
    write_json_atomic(&root.join(PENDING_RESTORE_FILE), &plan).unwrap();

    assert!(apply_pending_restore(&root).is_err());
    assert!(root.join(PENDING_RESTORE_FILE).is_file());
    assert!(root.join(RESTORE_RESULT_FILE).is_file());
    let _ = fs::remove_dir_all(root);
  }

  #[test]
  fn pending_restore_is_cleared_only_after_gate_state_handling() {
    let root = temp_root("pending-complete");
    fs::write(root.join("accounts.json"), "before").unwrap();
    let updater = SafeUpdater::new(root.clone());
    let info = updater.create_backup("0.2.4", "0.2.5").unwrap();
    fs::write(root.join("accounts.json"), "after").unwrap();
    updater.schedule_restore(&info.backup_id, true).unwrap();

    let outcome = apply_pending_restore(&root).unwrap().unwrap();
    assert!(outcome.gate_was_running);
    assert_eq!(
      fs::read_to_string(root.join("accounts.json")).unwrap(),
      "before"
    );
    assert!(root.join(PENDING_RESTORE_FILE).is_file());
    complete_pending_restore(&root, &info.backup_id).unwrap();
    assert!(!root.join(PENDING_RESTORE_FILE).exists());
    let _ = fs::remove_dir_all(root);
  }

  #[test]
  fn pruning_keeps_the_backup_referenced_by_pending_restore() {
    let root = temp_root("pending-prune");
    fs::write(root.join("accounts.json"), r#"{"accounts":[]}"#).unwrap();
    let updater = SafeUpdater::new(root.clone());
    let oldest = updater.create_backup("0.2.4", "0.2.5").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(3));
    updater.create_backup("0.2.4", "0.2.5").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(3));
    updater.create_backup("0.2.4", "0.2.5").unwrap();
    updater.schedule_restore(&oldest.backup_id, true).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(3));
    updater.create_backup("0.2.4", "0.2.5").unwrap();

    assert!(updater.backup_root().join(&oldest.backup_id).is_dir());
    assert_eq!(updater.list_backups().unwrap().len(), 4);
    let _ = fs::remove_dir_all(root);
  }

  #[test]
  fn json_writes_replace_existing_file_without_leaving_temporary_data() {
    let root = temp_root("json-atomic");
    let path = root.join("state.json");
    write_json_atomic(&path, &serde_json::json!({ "value": 1 })).unwrap();
    write_json_atomic(&path, &serde_json::json!({ "value": 2 })).unwrap();
    let value: serde_json::Value = read_json_limited(&path).unwrap();
    assert_eq!(value["value"], 2);
    assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
    let _ = fs::remove_dir_all(root);
  }

  #[test]
  fn rejects_path_traversal_backup_ids_and_file_names() {
    assert!(validate_backup_id("../pre-update-20260101-000000-deadbeef").is_err());
    assert!(validate_backup_id("pre-update-20260101-000000-deadbeef").is_ok());
    assert!(validate_stored_file_name("../accounts.json").is_err());
    assert!(validate_stored_file_name("accounts.json").is_ok());
  }

  #[test]
  fn utc_timestamp_has_expected_shape() {
    let stamp = compact_utc_timestamp(1_767_225_600_000);
    assert_eq!(stamp.len(), 15);
    assert_eq!(&stamp[8..9], "-");
  }
}
