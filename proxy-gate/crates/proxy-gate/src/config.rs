use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

pub const DEFAULT_PORT_START: u16 = 19100;
pub const DEFAULT_PORT_END: u16 = 19199;
static TEMP_FILE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GateConfig {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool_path: Option<PathBuf>,
    #[serde(default = "default_listen_host")]
    pub listen_host: String,
    #[serde(default = "default_port_start")]
    pub port_start: u16,
    #[serde(default = "default_port_end")]
    pub port_end: u16,
    #[serde(default = "default_health_target")]
    pub health_target: String,
    #[serde(default = "default_health_interval_seconds")]
    pub health_interval_seconds: u64,
    #[serde(default = "default_allow_handshake_only")]
    pub allow_handshake_only: bool,
    #[serde(default)]
    pub assignments: Vec<Assignment>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Assignment {
    pub account_id: String,
    pub entry_id: String,
    pub fingerprint: String,
    pub label: String,
    pub port: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssignmentConflictKind {
    EntryId,
    Fingerprint,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AssignmentConflict<'a> {
    pub kind: AssignmentConflictKind,
    pub assignment: &'a Assignment,
}

impl Default for GateConfig {
    fn default() -> Self {
        Self {
            version: default_version(),
            pool_path: None,
            listen_host: default_listen_host(),
            port_start: DEFAULT_PORT_START,
            port_end: DEFAULT_PORT_END,
            health_target: default_health_target(),
            health_interval_seconds: default_health_interval_seconds(),
            allow_handshake_only: default_allow_handshake_only(),
            assignments: Vec::new(),
        }
    }
}

impl GateConfig {
    pub fn load(path: &Path) -> Result<Self> {
        let bytes =
            fs::read(path).with_context(|| format!("无法读取配置文件 {}", path.display()))?;
        let config: Self = serde_json::from_slice(&bytes)
            .with_context(|| format!("配置文件格式无效 {}", path.display()))?;
        config.validate()?;
        Ok(config)
    }

    pub fn load_or_create(path: &Path) -> Result<Self> {
        if path.exists() {
            return Self::load(path);
        }
        let config = Self::default();
        config.save(path)?;
        Ok(config)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        self.validate()?;
        atomic_write_json(path, self)
    }

    pub fn validate(&self) -> Result<()> {
        if self.version != 1 {
            bail!("不支持的配置版本 {}，当前仅支持 1", self.version);
        }
        if self.listen_host != "127.0.0.1" && self.listen_host != "::1" {
            bail!("listenHost 只允许 127.0.0.1 或 ::1");
        }
        if self.port_start > self.port_end {
            bail!("portStart 不能大于 portEnd");
        }
        if self.health_interval_seconds == 0 {
            bail!("healthIntervalSeconds 必须大于 0");
        }
        url::Url::parse(&self.health_target).context("healthTarget 不是有效 URL")?;

        let mut accounts = std::collections::HashSet::new();
        let mut ports = std::collections::HashSet::new();
        for assignment in &self.assignments {
            if assignment.account_id.trim().is_empty() {
                bail!("accountId 不能为空");
            }
            if assignment.entry_id.trim().is_empty() {
                bail!("entryId 不能为空");
            }
            if assignment.fingerprint.trim().is_empty() {
                bail!("fingerprint 不能为空");
            }
            if assignment.port < self.port_start || assignment.port > self.port_end {
                bail!(
                    "账号 {} 的端口 {} 不在 {}..={} 范围内",
                    assignment.account_id,
                    assignment.port,
                    self.port_start,
                    self.port_end
                );
            }
            if !accounts.insert(assignment.account_id.clone()) {
                bail!("账号 {} 重复绑定", assignment.account_id);
            }
            if !ports.insert(assignment.port) {
                bail!("端口 {} 被多个账号重复使用", assignment.port);
            }
        }
        Ok(())
    }

    pub fn allocate_port(&self) -> Result<u16> {
        let used = self
            .assignments
            .iter()
            .map(|assignment| assignment.port)
            .collect::<std::collections::HashSet<_>>();
        (self.port_start..=self.port_end)
            .find(|port| !used.contains(port))
            .context("代理网关端口范围已用尽")
    }

    /// Reject sharing an upstream listener or an identical static proxy chain
    /// with another account. Existing duplicates remain loadable so a repaired
    /// Gate can safely start before those legacy bindings are migrated.
    pub fn assignment_conflict<'a>(
        &'a self,
        account_id: &str,
        entry_id: &str,
        fingerprint: &str,
    ) -> Option<AssignmentConflict<'a>> {
        if let Some(assignment) = self.assignments.iter().find(|assignment| {
            assignment.account_id != account_id && assignment.entry_id == entry_id
        }) {
            return Some(AssignmentConflict {
                kind: AssignmentConflictKind::EntryId,
                assignment,
            });
        }

        self.assignments
            .iter()
            .find(|assignment| {
                assignment.account_id != account_id && assignment.fingerprint == fingerprint
            })
            .map(|assignment| AssignmentConflict {
                kind: AssignmentConflictKind::Fingerprint,
                assignment,
            })
    }

    pub fn resolve_pool_path(&mut self) -> Result<PathBuf> {
        if let Some(path) = &self.pool_path {
            return Ok(path.clone());
        }
        let discovered = maam_proxy_core::discover_sources()?;
        match discovered.as_slice() {
            [] => bail!("未发现 sidecar.yaml，请使用 --pool 指定绝对路径，或设置配置中的 poolPath"),
            [path] => {
                self.pool_path = Some(path.clone());
                Ok(path.clone())
            }
            _ => bail!(
                "发现多个 sidecar.yaml，请显式选择：{}",
                discovered
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join(" | ")
            ),
        }
    }
}

pub fn atomic_write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("无法创建配置目录 {}", parent.display()))?;
    }
    let payload = serde_json::to_vec_pretty(value)?;
    let sequence = TEMP_FILE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("proxy-gate.json");
    let temp = path.with_file_name(format!(
        ".{file_name}.{}.{}.{}.tmp",
        std::process::id(),
        timestamp,
        sequence
    ));

    let write_result = (|| -> Result<()> {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temp)
            .with_context(|| format!("无法创建临时配置文件 {}", temp.display()))?;
        file.write_all(&payload)
            .with_context(|| format!("无法写入临时配置文件 {}", temp.display()))?;
        file.sync_all()
            .with_context(|| format!("无法同步临时配置文件 {}", temp.display()))?;
        replace_file(&temp, path)
            .with_context(|| format!("无法原子替换配置文件 {}", path.display()))?;
        Ok(())
    })();

    if write_result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    write_result
}

#[cfg(not(windows))]
fn replace_file(source: &Path, destination: &Path) -> std::io::Result<()> {
    fs::rename(source, destination)
}

#[cfg(windows)]
fn replace_file(source: &Path, destination: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;

    use windows_sys::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };

    let source = source
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    let destination = destination
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    let result = unsafe {
        MoveFileExW(
            source.as_ptr(),
            destination.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if result == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn default_version() -> u32 {
    1
}

fn default_listen_host() -> String {
    "127.0.0.1".to_string()
}

fn default_port_start() -> u16 {
    DEFAULT_PORT_START
}

fn default_port_end() -> u16 {
    DEFAULT_PORT_END
}

fn default_health_target() -> String {
    "https://muse.ai/".to_string()
}

fn default_health_interval_seconds() -> u64 {
    60
}

fn default_allow_handshake_only() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::{atomic_write_json, Assignment, AssignmentConflictKind, GateConfig};

    fn assignment(account: &str, port: u16) -> Assignment {
        Assignment {
            account_id: account.to_string(),
            entry_id: "entry".to_string(),
            fingerprint: "fingerprint".to_string(),
            label: "entry".to_string(),
            port,
        }
    }

    #[test]
    fn allocates_first_unused_port() {
        let config = GateConfig {
            assignments: vec![assignment("a", 19100), assignment("b", 19102)],
            ..GateConfig::default()
        };
        assert_eq!(config.allocate_port().unwrap(), 19101);
    }

    #[test]
    fn rejects_duplicate_accounts_and_ports() {
        let mut config = GateConfig {
            assignments: vec![assignment("a", 19100), assignment("a", 19101)],
            ..GateConfig::default()
        };
        assert!(config.validate().is_err());

        config.assignments = vec![assignment("a", 19100), assignment("b", 19100)];
        assert!(config.validate().is_err());
    }

    #[test]
    fn assignment_conflicts_detect_entry_and_fingerprint_without_self_conflict() {
        let config = GateConfig {
            assignments: vec![
                Assignment {
                    account_id: "a".to_string(),
                    entry_id: "entry-a".to_string(),
                    fingerprint: "fingerprint-a".to_string(),
                    label: "entry-a".to_string(),
                    port: 19100,
                },
                Assignment {
                    account_id: "b".to_string(),
                    entry_id: "entry-b".to_string(),
                    fingerprint: "fingerprint-b".to_string(),
                    label: "entry-b".to_string(),
                    port: 19101,
                },
            ],
            ..GateConfig::default()
        };

        let entry_conflict = config
            .assignment_conflict("new", "entry-a", "fingerprint-new")
            .unwrap();
        assert_eq!(entry_conflict.kind, AssignmentConflictKind::EntryId);
        assert_eq!(entry_conflict.assignment.account_id, "a");

        let fingerprint_conflict = config
            .assignment_conflict("new", "entry-new", "fingerprint-b")
            .unwrap();
        assert_eq!(
            fingerprint_conflict.kind,
            AssignmentConflictKind::Fingerprint
        );
        assert_eq!(fingerprint_conflict.assignment.account_id, "b");

        assert!(config
            .assignment_conflict("a", "entry-a", "fingerprint-a")
            .is_none());
    }

    #[test]
    fn historical_duplicate_assignments_still_load_for_repair() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory =
            std::env::temp_dir().join(format!("proxy-gate-config-legacy-duplicate-{nonce}"));
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("proxy-gate.json");
        let config = GateConfig {
            assignments: vec![assignment("a", 19100), assignment("b", 19101)],
            ..GateConfig::default()
        };

        config.save(&path).unwrap();
        let loaded = GateConfig::load(&path).unwrap();

        assert_eq!(loaded.assignments.len(), 2);
        assert_eq!(
            loaded.assignments[0].entry_id,
            loaded.assignments[1].entry_id
        );
        assert_eq!(
            loaded.assignments[0].fingerprint,
            loaded.assignments[1].fingerprint
        );
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn atomically_replaces_json_file() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!("proxy-gate-config-atomic-{nonce}"));
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("proxy-gate.json");
        fs::write(&path, br#"{"old":true}"#).unwrap();

        atomic_write_json(&path, &serde_json::json!({"new": true})).unwrap();

        let value: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(value, serde_json::json!({"new": true}));
        assert_eq!(
            fs::read_dir(&directory).unwrap().count(),
            1,
            "temporary file must not remain after replacement"
        );
        fs::remove_dir_all(directory).unwrap();
    }
}
