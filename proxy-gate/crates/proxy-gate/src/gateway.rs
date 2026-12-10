use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use maam_proxy_core::{
    open_tunnel, probe_entries, EntryHealth, HealthStatus, PoolEntry, PoolSnapshot,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{watch, Mutex, RwLock};
use tokio::task::JoinHandle;
use tokio::time::timeout;

use crate::config::{atomic_write_json, Assignment, AssignmentConflictKind, GateConfig};

const MAX_PROXY_REQUEST_BYTES: usize = 16 * 1024;
const CLIENT_REQUEST_TIMEOUT: Duration = Duration::from_secs(8);
const HEALTH_CONCURRENCY: usize = 32;
const PG_POOL_001: &str = "PG-POOL-001";
const PG_POOL_002: &str = "PG-POOL-002";
const PG_POOL_003: &str = "PG-POOL-003";
const PG_ENTRY_001: &str = "PG-ENTRY-001";
const PG_BINDING_001: &str = "PG-BINDING-001";
const PG_BINDING_002: &str = "PG-BINDING-002";
const PG_BINDING_003: &str = "PG-BINDING-003";
const PG_BINDING_004: &str = "PG-BINDING-004";
const PG_PORT_001: &str = "PG-PORT-001";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GatewayError {
    code: &'static str,
    message: String,
}

impl GatewayError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn code(&self) -> &'static str {
        self.code
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for GatewayError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for GatewayError {}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GateStatus {
    pub updated_at_ms: u64,
    pub pool_path: Option<String>,
    pub pool_revision: Option<String>,
    pub error: Option<String>,
    pub assignments: Vec<AssignmentStatus>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssignmentStatus {
    pub account_id: String,
    pub entry_id: String,
    pub fingerprint: String,
    pub label: String,
    pub endpoint: String,
    pub upstream_proxy_url: Option<String>,
    pub allowed: bool,
    pub binding_valid: bool,
    pub health: Option<HealthStatus>,
    pub latency_ms: Option<u64>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssignmentPrecondition {
    pub pool: PoolPrecondition,
    pub assignment: Option<AssignmentExpectation>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PoolPrecondition {
    pub source_path: String,
    pub revision: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssignmentExpectation {
    pub entry_id: String,
    pub fingerprint: String,
    pub port: u16,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssignmentRemovalPrecondition {
    pub entry_id: String,
    pub fingerprint: String,
    pub port: u16,
    pub endpoint: String,
    pub instance_id: String,
}

#[derive(Debug, Clone)]
struct RuntimeAssignment {
    configured: Assignment,
    endpoint: String,
    upstream_proxy_url: Option<String>,
    allowed: bool,
    binding_valid: bool,
    health: Option<HealthStatus>,
    latency_ms: Option<u64>,
    error: Option<String>,
    generation: watch::Sender<u64>,
}

struct ListenerHandle {
    task: JoinHandle<()>,
}

impl ListenerHandle {
    async fn stop(self) {
        self.task.abort();
        let _ = self.task.await;
    }
}

struct GatewayState {
    assignments: HashMap<String, RuntimeAssignment>,
    listeners: HashMap<String, ListenerHandle>,
    pool_path: Option<PathBuf>,
    pool_revision: Option<String>,
    error: Option<String>,
    updated_at_ms: u64,
}

#[derive(Clone)]
pub struct Gateway {
    inner: Arc<RwLock<GatewayState>>,
    mutation_lock: Arc<Mutex<()>>,
    config_path: PathBuf,
    status_path: PathBuf,
    health_interval_seconds: u64,
    shutdown: watch::Sender<bool>,
}

impl Gateway {
    pub async fn start(config_path: PathBuf) -> Result<Self> {
        let mut config = GateConfig::load_or_create(&config_path)?;
        let pool_path = config.resolve_pool_path()?;
        config.save(&config_path)?;
        let pool = maam_proxy_core::load_pool(&pool_path)?;
        let entries = entries_by_id(&pool);

        let assignments = config
            .assignments
            .iter()
            .map(|assignment| {
                (
                    assignment.account_id.clone(),
                    runtime_from_assignment(
                        &config,
                        assignment,
                        entries.get(&assignment.entry_id).copied(),
                    ),
                )
            })
            .collect::<HashMap<_, _>>();
        let (shutdown, _) = watch::channel(false);
        let gateway = Self {
            inner: Arc::new(RwLock::new(GatewayState {
                assignments,
                listeners: HashMap::new(),
                pool_path: Some(pool_path),
                pool_revision: Some(pool.revision),
                error: None,
                updated_at_ms: now_ms(),
            })),
            mutation_lock: Arc::new(Mutex::new(())),
            status_path: status_path_for(&config_path),
            config_path,
            health_interval_seconds: config.health_interval_seconds,
            shutdown,
        };

        gateway.refresh_once().await?;
        gateway.bind_listeners().await?;

        let monitor = gateway.clone();
        tokio::spawn(async move {
            if let Err(error) = monitor.monitor_loop().await {
                eprintln!("Proxy Gate background monitor stopped: {error:#}");
            }
        });

        Ok(gateway)
    }

    pub async fn wait_forever(&self) -> Result<()> {
        let mut shutdown = self.shutdown.subscribe();
        tokio::select! {
            result = tokio::signal::ctrl_c() => {
                result.context("failed to listen for Ctrl+C")?;
            }
            changed = shutdown.changed() => {
                changed.context("shutdown channel closed")?;
            }
        }
        Ok(())
    }

    pub fn request_shutdown(&self) {
        let _ = self.shutdown.send(true);
    }

    pub async fn status(&self) -> GateStatus {
        let state = self.inner.read().await;
        status_from_state(&state)
    }

    pub async fn snapshot(&self) -> Value {
        json!({
            "status": self.status().await,
            "controlReady": true,
        })
    }

    pub async fn inspect_pool(&self) -> Result<PoolSnapshot, GatewayError> {
        let config = GateConfig::load(&self.config_path)
            .map_err(|error| GatewayError::new(PG_POOL_001, error.to_string()))?;
        let pool_path = config
            .pool_path
            .as_ref()
            .ok_or_else(|| GatewayError::new(PG_POOL_003, "proxy pool source is not configured"))?;
        maam_proxy_core::load_pool(pool_path)
            .map_err(|error| GatewayError::new(PG_POOL_001, error.to_string()))
    }

    pub async fn probe_pool(&self, entry_ids: Option<Vec<String>>) -> Result<Value, GatewayError> {
        let config = GateConfig::load(&self.config_path)
            .map_err(|error| GatewayError::new(PG_POOL_001, error.to_string()))?;
        let pool_path = config
            .pool_path
            .as_ref()
            .ok_or_else(|| GatewayError::new(PG_POOL_003, "proxy pool source is not configured"))?;
        let pool = maam_proxy_core::load_pool(pool_path)
            .map_err(|error| GatewayError::new(PG_POOL_001, error.to_string()))?;
        let entries = select_entries(&pool.entries, entry_ids.as_deref())?;
        let target = url::Url::parse(&config.health_target)
            .map_err(|error| GatewayError::new(PG_POOL_001, error.to_string()))?;
        let health = probe_entries(&entries, &target, HEALTH_CONCURRENCY)
            .await
            .map_err(|error| GatewayError::new(PG_POOL_001, error.to_string()))?;
        Ok(json!({
            "sourcePath": pool.source_path,
            "revision": pool.revision,
            "entries": entries,
            "health": health,
        }))
    }

    pub async fn set_pool_source(&self, source: String) -> Result<Value, GatewayError> {
        let _guard = self.mutation_lock.lock().await;
        let requested = PathBuf::from(source.trim());
        if source.trim().is_empty() || !requested.is_absolute() {
            return Err(GatewayError::new(
                PG_POOL_003,
                "pool source must be an absolute local file path",
            ));
        }
        let canonical = std::fs::canonicalize(&requested).map_err(|_| {
            GatewayError::new(PG_POOL_003, "pool source does not exist or is not readable")
        })?;
        if !canonical.is_file() {
            return Err(GatewayError::new(PG_POOL_003, "pool source must be a file"));
        }
        let pool = maam_proxy_core::load_pool(&canonical)
            .map_err(|error| GatewayError::new(PG_POOL_001, error.to_string()))?;

        let mut config = GateConfig::load(&self.config_path)
            .map_err(|error| GatewayError::new(PG_POOL_001, error.to_string()))?;
        config.pool_path = Some(canonical.clone());
        config
            .save(&self.config_path)
            .map_err(|error| GatewayError::new(PG_POOL_001, error.to_string()))?;

        let entries = entries_by_id(&pool);
        let statuses = {
            let mut state = self.inner.write().await;
            state.pool_path = Some(canonical.clone());
            state.pool_revision = Some(pool.revision.clone());
            state.error = None;
            for runtime in state.assignments.values_mut() {
                let entry = entries.get(&runtime.configured.entry_id).copied();
                runtime.upstream_proxy_url = entry.map(|entry| entry.proxy_url.clone());
                runtime.binding_valid =
                    entry.is_some_and(|entry| entry.fingerprint == runtime.configured.fingerprint);
                runtime.health = None;
                runtime.latency_ms = None;
                runtime.allowed = false;
                runtime.error = if entry.is_none() {
                    Some(format!(
                        "bound proxy entry {} is absent from the selected pool",
                        runtime.configured.entry_id
                    ))
                } else if !runtime.binding_valid {
                    Some("proxy entry changed; explicitly reassign this account".to_string())
                } else {
                    Some("pool source changed; waiting for health refresh".to_string())
                };
                invalidate_connections(runtime);
            }
            state.updated_at_ms = now_ms();
            status_from_state(&state)
        };
        self.write_status(&statuses)
            .map_err(|error| GatewayError::new(PG_POOL_001, error.to_string()))?;
        Ok(json!({
            "sourcePath": canonical,
            "revision": pool.revision,
            "assignments": statuses.assignments,
        }))
    }

    pub async fn assign(
        &self,
        account_id: String,
        entry_id: String,
        requested_port: Option<u16>,
        precondition: Option<AssignmentPrecondition>,
    ) -> Result<AssignmentStatus, GatewayError> {
        let account_id = account_id.trim().to_string();
        let entry_id = entry_id.trim().to_string();
        if account_id.is_empty() {
            return Err(GatewayError::new(
                "PG-PROTO-001",
                "accountId must not be empty",
            ));
        }
        if entry_id.is_empty() {
            return Err(GatewayError::new(
                "PG-PROTO-001",
                "entryId must not be empty",
            ));
        }

        let _guard = self.mutation_lock.lock().await;
        let mut config = GateConfig::load(&self.config_path)
            .map_err(|error| GatewayError::new(PG_POOL_001, error.to_string()))?;
        let pool_path = config.resolve_pool_path().map_err(|error| {
            GatewayError::new(
                PG_POOL_003,
                format!("failed to resolve pool source: {error}"),
            )
        })?;
        let pool = maam_proxy_core::load_pool(&pool_path)
            .map_err(|error| GatewayError::new(PG_POOL_001, error.to_string()))?;
        let existing_assignment = config
            .assignments
            .iter()
            .find(|assignment| assignment.account_id == account_id)
            .cloned();
        if let Some(precondition) = precondition.as_ref() {
            let expected_path = std::fs::canonicalize(precondition.pool.source_path.trim())
                .map_err(|_| {
                    GatewayError::new(
                        PG_POOL_003,
                        "assignment precondition pool source path is not readable",
                    )
                })?;
            if expected_path != pool.source_path
                || precondition.pool.revision.trim() != pool.revision
            {
                return Err(GatewayError::new(
                    PG_POOL_002,
                    "proxy pool source or revision changed since the assignment preview",
                ));
            }
            match (&precondition.assignment, existing_assignment.as_ref()) {
                (Some(expected), Some(current))
                    if expected.entry_id == current.entry_id
                        && expected.fingerprint == current.fingerprint
                        && expected.port == current.port => {}
                (Some(_), Some(_)) => {
                    return Err(GatewayError::new(
                        PG_BINDING_001,
                        "current assignment no longer matches the expected binding",
                    ))
                }
                (Some(_), None) => {
                    return Err(GatewayError::new(
                        PG_BINDING_002,
                        "an existing assignment is required for this rebind",
                    ))
                }
                (None, Some(_)) => {
                    return Err(GatewayError::new(
                        PG_BINDING_003,
                        "an assignment already exists for this account",
                    ))
                }
                (None, None) => {}
            }
        }
        let entry = pool
            .entries
            .iter()
            .find(|entry| entry.id == entry_id)
            .cloned()
            .ok_or_else(|| {
                GatewayError::new(
                    PG_ENTRY_001,
                    format!("proxy pool entry {entry_id} does not exist"),
                )
            })?;
        if let Some(conflict) =
            config.assignment_conflict(&account_id, &entry.id, &entry.fingerprint)
        {
            let reason = match conflict.kind {
                AssignmentConflictKind::EntryId => format!(
                    "proxy pool entry {} is already assigned to account {}; sharing an upstream listener is disabled",
                    entry.id, conflict.assignment.account_id
                ),
                AssignmentConflictKind::Fingerprint => format!(
                    "proxy pool entry {} uses a static proxy chain already assigned to account {}; sharing an identical upstream chain is disabled",
                    entry.id, conflict.assignment.account_id
                ),
            };
            return Err(GatewayError::new(PG_BINDING_004, reason));
        }

        let existing_port = existing_assignment
            .as_ref()
            .map(|assignment| assignment.port);
        let port = match existing_port {
            Some(port) => port,
            None => requested_port.unwrap_or_else(|| 0),
        };
        let port =
            if port == 0 {
                config
                    .allocate_port()
                    .map_err(|error| GatewayError::new(PG_PORT_001, error.to_string()))?
            } else {
                if port < config.port_start || port > config.port_end {
                    return Err(GatewayError::new(
                        PG_PORT_001,
                        format!(
                            "port {port} is outside the configured range {}..={}",
                            config.port_start, config.port_end
                        ),
                    ));
                }
                if config.assignments.iter().any(|assignment| {
                    assignment.account_id != account_id && assignment.port == port
                }) {
                    return Err(GatewayError::new(
                        PG_PORT_001,
                        format!("port {port} is already assigned to another account"),
                    ));
                }
                port
            };
        let replacement = Assignment {
            account_id: account_id.clone(),
            entry_id: entry.id.clone(),
            fingerprint: entry.fingerprint.clone(),
            label: entry.label.clone(),
            port,
        };
        if let Some(existing) = config
            .assignments
            .iter_mut()
            .find(|assignment| assignment.account_id == account_id)
        {
            *existing = replacement.clone();
        } else {
            config.assignments.push(replacement.clone());
        }
        config.assignments.sort_by(|left, right| {
            left.account_id
                .cmp(&right.account_id)
                .then(left.port.cmp(&right.port))
        });

        let listener_exists = self.inner.read().await.listeners.contains_key(&account_id);
        let candidate_listener = if listener_exists {
            None
        } else {
            let endpoint = endpoint(&config.listen_host, port);
            Some(TcpListener::bind(&endpoint).await.map_err(|error| {
                GatewayError::new(
                    PG_PORT_001,
                    format!("failed to bind account endpoint {endpoint}: {error}"),
                )
            })?)
        };

        if let Err(error) = config.save(&self.config_path) {
            drop(candidate_listener);
            return Err(GatewayError::new(PG_POOL_001, error.to_string()));
        }

        let status = {
            let mut state = self.inner.write().await;
            state.pool_path = Some(pool_path);
            state.pool_revision = Some(pool.revision.clone());
            state.error = None;
            let status = if let Some(runtime) = state.assignments.get_mut(&account_id) {
                let previous = runtime.configured.clone();
                runtime.configured = replacement;
                runtime.upstream_proxy_url = Some(entry.proxy_url);
                runtime.binding_valid = true;
                runtime.allowed = false;
                runtime.health = None;
                runtime.latency_ms = None;
                runtime.error = Some("assignment updated; waiting for health refresh".to_string());
                invalidate_connections(runtime);
                let mut status = status_from_runtime(runtime);
                status.error = Some(format!(
                    "assignment updated from {}; waiting for health refresh",
                    previous.entry_id
                ));
                status
            } else {
                let runtime = RuntimeAssignment {
                    configured: replacement,
                    endpoint: endpoint(&config.listen_host, port),
                    upstream_proxy_url: Some(entry.proxy_url),
                    allowed: false,
                    binding_valid: true,
                    health: None,
                    latency_ms: None,
                    error: Some("waiting for health refresh".to_string()),
                    generation: watch::channel(0).0,
                };
                let status = status_from_runtime(&runtime);
                state.assignments.insert(account_id.clone(), runtime);
                status
            };
            if let Some(listener) = candidate_listener {
                let state_handle = Arc::clone(&self.inner);
                let listener_account_id = account_id.clone();
                let task = tokio::spawn(async move {
                    serve_listener(listener, state_handle, listener_account_id).await;
                });
                state
                    .listeners
                    .insert(account_id.clone(), ListenerHandle { task });
            }
            state.updated_at_ms = now_ms();
            status
        };
        let full_status = {
            let state = self.inner.read().await;
            status_from_state(&state)
        };
        self.write_status(&full_status)
            .map_err(|error| GatewayError::new(PG_POOL_001, error.to_string()))?;
        Ok(status)
    }

    pub async fn unassign(
        &self,
        account_id: String,
        precondition: Option<AssignmentRemovalPrecondition>,
    ) -> Result<Value, GatewayError> {
        let account_id = account_id.trim().to_string();
        if account_id.is_empty() {
            return Err(GatewayError::new(
                "PG-PROTO-001",
                "accountId must not be empty",
            ));
        }

        let _guard = self.mutation_lock.lock().await;
        let mut config = GateConfig::load(&self.config_path)
            .map_err(|error| GatewayError::new(PG_POOL_001, error.to_string()))?;
        let current = config
            .assignments
            .iter()
            .find(|assignment| assignment.account_id == account_id)
            .cloned();
        if let Some(expected) = precondition.as_ref() {
            match current.as_ref() {
                Some(current)
                    if expected.entry_id == current.entry_id
                        && expected.fingerprint == current.fingerprint
                        && expected.port == current.port
                        && expected
                            .endpoint
                            .trim()
                            .trim_end_matches('/')
                            .eq_ignore_ascii_case(
                                format!("http://{}", endpoint(&config.listen_host, current.port))
                                    .trim_end_matches('/'),
                            ) => {}
                Some(_) => {
                    return Err(GatewayError::new(
                        PG_BINDING_001,
                        "current assignment no longer matches the expected orphan binding",
                    ))
                }
                None => {
                    let status = status_from_state(&*self.inner.read().await);
                    return Ok(json!({
                        "accountId": account_id,
                        "removed": false,
                        "outcome": "already_absent",
                        "status": status,
                    }));
                }
            }
        }
        let previous_len = config.assignments.len();
        config
            .assignments
            .retain(|assignment| assignment.account_id != account_id);
        if previous_len == config.assignments.len() {
            return Err(GatewayError::new(
                PG_ENTRY_001,
                format!("account {account_id} has no assignment"),
            ));
        }
        config
            .save(&self.config_path)
            .map_err(|error| GatewayError::new(PG_POOL_001, error.to_string()))?;

        let listener = {
            let mut state = self.inner.write().await;
            if let Some(mut runtime) = state.assignments.remove(&account_id) {
                invalidate_connections(&mut runtime);
            }
            let listener = state.listeners.remove(&account_id);
            state.updated_at_ms = now_ms();
            listener
        };
        if let Some(listener) = listener {
            listener.stop().await;
        }
        let status = status_from_state(&*self.inner.read().await);
        self.write_status(&status)
            .map_err(|error| GatewayError::new(PG_POOL_001, error.to_string()))?;
        Ok(json!({
            "accountId": account_id,
            "removed": true,
            "outcome": "cleaned",
            "status": status,
        }))
    }

    async fn bind_listeners(&self) -> Result<()> {
        let assignments = {
            let state = self.inner.read().await;
            state
                .assignments
                .values()
                .map(|runtime| {
                    (
                        runtime.configured.account_id.clone(),
                        runtime.endpoint.clone(),
                    )
                })
                .collect::<Vec<_>>()
        };

        let mut bound = Vec::with_capacity(assignments.len());
        for (account_id, endpoint) in assignments {
            let listener = TcpListener::bind(&endpoint)
                .await
                .with_context(|| format!("failed to bind account {account_id} at {endpoint}"))?;
            bound.push((account_id, endpoint, listener));
        }

        let mut state = self.inner.write().await;
        for (account_id, endpoint, listener) in bound {
            let state_handle = Arc::clone(&self.inner);
            let listener_account_id = account_id.clone();
            let task = tokio::spawn(async move {
                serve_listener(listener, state_handle, listener_account_id).await;
            });
            state
                .listeners
                .insert(account_id.clone(), ListenerHandle { task });
            println!("account {account_id} -> http://{endpoint}");
        }
        Ok(())
    }

    async fn monitor_loop(&self) -> Result<()> {
        loop {
            tokio::time::sleep(Duration::from_secs(self.health_interval_seconds)).await;
            let _ = self.refresh_now().await;
        }
    }

    pub async fn refresh_now(&self) -> Result<()> {
        if let Err(error) = self.refresh_once().await {
            self.block_all(&format!("failed to refresh proxy pool: {error:#}"))
                .await;
            return Err(error);
        }
        Ok(())
    }

    async fn refresh_once(&self) -> Result<()> {
        let _guard = self.mutation_lock.lock().await;
        let config = GateConfig::load(&self.config_path)?;
        let pool_path = config.pool_path.clone().context("pool path is empty")?;
        let pool = maam_proxy_core::load_pool(&pool_path)?;
        let entries = entries_by_id(&pool);
        let assigned_entry_ids = config
            .assignments
            .iter()
            .map(|assignment| assignment.entry_id.as_str())
            .collect::<HashSet<_>>();
        let assigned_entries = pool
            .entries
            .iter()
            .filter(|entry| assigned_entry_ids.contains(entry.id.as_str()))
            .cloned()
            .collect::<Vec<_>>();
        let target = url::Url::parse(&config.health_target)?;
        let health = if assigned_entries.is_empty() {
            Vec::new()
        } else {
            probe_entries(&assigned_entries, &target, HEALTH_CONCURRENCY).await?
        };
        let health_by_id = health
            .iter()
            .map(|health| (health.entry_id.as_str(), health))
            .collect::<HashMap<_, _>>();

        {
            let mut state = self.inner.write().await;
            state.pool_path = Some(pool_path.clone());
            state.pool_revision = Some(pool.revision.clone());
            state.error = None;
            let mut covered = HashSet::new();
            for assignment in &config.assignments {
                covered.insert(assignment.account_id.clone());
                let Some(runtime) = state.assignments.get_mut(&assignment.account_id) else {
                    continue;
                };
                if runtime.configured != *assignment {
                    runtime.allowed = false;
                    runtime.error = Some(
                        "configuration changed outside PGCP; use assignment.assign to reload it"
                            .to_string(),
                    );
                    invalidate_connections(runtime);
                    continue;
                }
                let entry = entries.get(&assignment.entry_id).copied();
                let entry_health = health_by_id.get(assignment.entry_id.as_str()).copied();
                runtime.binding_valid =
                    entry.is_some_and(|entry| entry.fingerprint == assignment.fingerprint);
                runtime.upstream_proxy_url = entry.map(|entry| entry.proxy_url.clone());
                runtime.health = entry_health.map(|health| health.status);
                runtime.latency_ms = entry_health.map(|health| health.latency_ms);
                let prior_allowed = runtime.allowed;
                let prior_error = runtime.error.clone();
                runtime.error = assignment_error(
                    assignment,
                    entry,
                    runtime.binding_valid,
                    entry_health,
                    config.allow_handshake_only,
                );
                runtime.allowed = runtime.error.is_none();
                if prior_allowed != runtime.allowed
                    || prior_error != runtime.error
                    || !runtime.allowed
                {
                    invalidate_connections(runtime);
                }
            }
            for (account_id, runtime) in &mut state.assignments {
                if !covered.contains(account_id) {
                    runtime.allowed = false;
                    runtime.error =
                        Some("assignment exists outside the current configuration".to_string());
                    invalidate_connections(runtime);
                }
            }
            state.updated_at_ms = now_ms();
        }
        let status = self.status().await;
        self.write_status(&status)?;
        Ok(())
    }

    async fn block_all(&self, reason: &str) {
        let status = {
            let mut state = self.inner.write().await;
            state.error = Some(reason.to_string());
            state.updated_at_ms = now_ms();
            for runtime in state.assignments.values_mut() {
                runtime.allowed = false;
                runtime.binding_valid = false;
                runtime.error = Some(reason.to_string());
                invalidate_connections(runtime);
            }
            status_from_state(&state)
        };
        let _ = self.write_status(&status);
    }

    fn write_status(&self, status: &GateStatus) -> Result<()> {
        atomic_write_json(&self.status_path, status)
    }
}

fn assignment_error(
    assignment: &Assignment,
    entry: Option<&PoolEntry>,
    binding_valid: bool,
    health: Option<&EntryHealth>,
    allow_handshake_only: bool,
) -> Option<String> {
    if entry.is_none() {
        Some(format!(
            "bound proxy entry {} is absent from the current pool",
            assignment.entry_id
        ))
    } else if !binding_valid {
        Some("proxy entry changed; explicitly reassign this account".to_string())
    } else if !health_allows(health, allow_handshake_only) {
        Some(
            health
                .and_then(|health| health.message.clone())
                .unwrap_or_else(|| "proxy entry is unavailable".to_string()),
        )
    } else {
        None
    }
}

fn runtime_from_assignment(
    config: &GateConfig,
    assignment: &Assignment,
    entry: Option<&PoolEntry>,
) -> RuntimeAssignment {
    let binding_valid = entry.is_some_and(|entry| entry.fingerprint == assignment.fingerprint);
    RuntimeAssignment {
        configured: assignment.clone(),
        endpoint: endpoint(&config.listen_host, assignment.port),
        upstream_proxy_url: entry.map(|entry| entry.proxy_url.clone()),
        allowed: false,
        binding_valid,
        health: None,
        latency_ms: None,
        error: assignment_error(
            assignment,
            entry,
            binding_valid,
            None,
            config.allow_handshake_only,
        ),
        generation: watch::channel(0).0,
    }
}

fn entries_by_id(pool: &PoolSnapshot) -> HashMap<String, &PoolEntry> {
    pool.entries
        .iter()
        .map(|entry| (entry.id.clone(), entry))
        .collect()
}

fn select_entries(
    entries: &[PoolEntry],
    requested: Option<&[String]>,
) -> Result<Vec<PoolEntry>, GatewayError> {
    let Some(requested) = requested else {
        return Ok(entries.to_vec());
    };
    if requested.is_empty() {
        return Ok(Vec::new());
    }
    let by_id = entries
        .iter()
        .map(|entry| (entry.id.as_str(), entry))
        .collect::<HashMap<_, _>>();
    requested
        .iter()
        .map(|entry_id| {
            by_id
                .get(entry_id.as_str())
                .map(|entry| (*entry).clone())
                .ok_or_else(|| {
                    GatewayError::new(
                        PG_ENTRY_001,
                        format!("proxy pool entry {entry_id} does not exist"),
                    )
                })
        })
        .collect()
}

async fn serve_listener(
    listener: TcpListener,
    state: Arc<RwLock<GatewayState>>,
    account_id: String,
) {
    loop {
        match listener.accept().await {
            Ok((socket, _peer)) => {
                let state = Arc::clone(&state);
                let account_id = account_id.clone();
                tokio::spawn(async move {
                    if let Err(error) = handle_client(socket, state, &account_id).await {
                        eprintln!("account {account_id} proxy connection ended: {error:#}");
                    }
                });
            }
            Err(error) => {
                eprintln!("account {account_id} listener failed: {error}");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }
}

async fn handle_client(
    mut client: TcpStream,
    state: Arc<RwLock<GatewayState>>,
    account_id: &str,
) -> Result<()> {
    let request = timeout(CLIENT_REQUEST_TIMEOUT, read_proxy_request(&mut client))
        .await
        .context("timed out reading browser proxy request")??;

    let (runtime, mut generation) = {
        let state = state.read().await;
        let runtime = state
            .assignments
            .get(account_id)
            .cloned()
            .context("account has no proxy assignment")?;
        let generation = runtime.generation.subscribe();
        (runtime, generation)
    };

    if !runtime.allowed {
        let reason = runtime
            .error
            .as_deref()
            .unwrap_or("proxy entry unavailable");
        write_gateway_error(&mut client, 503, reason).await?;
        return Ok(());
    }
    let Some(proxy_url) = runtime
        .upstream_proxy_url
        .as_deref()
        .and_then(|value| url::Url::parse(value).ok())
    else {
        write_gateway_error(&mut client, 503, "assignment has no valid upstream proxy").await?;
        return Ok(());
    };

    let target = parse_connect_target(&request)?;
    let upstream = match open_tunnel(&proxy_url, &target.0, target.1).await {
        Ok(stream) => stream,
        Err(error) => {
            write_gateway_error(
                &mut client,
                502,
                &format!("upstream proxy unavailable: {error}"),
            )
            .await?;
            return Ok(());
        }
    };

    client
        .write_all(b"HTTP/1.1 200 Connection Established\r\nProxy-Agent: Proxy-Gate\r\n\r\n")
        .await?;

    let mut upstream = upstream;
    tokio::select! {
        result = tokio::io::copy_bidirectional(&mut client, &mut upstream) => {
            result.context("proxy traffic forwarding failed")?;
        }
        changed = generation.changed() => {
            if changed.is_ok() {
                let _ = client.shutdown().await;
            }
        }
    }
    Ok(())
}

async fn read_proxy_request(stream: &mut TcpStream) -> Result<String> {
    let mut bytes = Vec::with_capacity(1024);
    let mut chunk = [0u8; 512];
    while bytes.len() < MAX_PROXY_REQUEST_BYTES {
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            bail!("browser disconnected before completing proxy request headers");
        }
        bytes.extend_from_slice(&chunk[..read]);
        if bytes.windows(4).any(|window| window == b"\r\n\r\n") {
            return String::from_utf8(bytes).context("proxy request headers are not UTF-8");
        }
    }
    bail!("proxy request headers are too large");
}

fn parse_connect_target(request: &str) -> Result<(String, u16)> {
    let first_line = request.lines().next().context("proxy request is empty")?;
    let mut parts = first_line.split_whitespace();
    let method = parts.next().context("proxy request has no method")?;
    let authority = parts.next().context("proxy request has no target")?;
    let version = parts.next().context("proxy request has no HTTP version")?;
    if method != "CONNECT" {
        bail!("only HTTP CONNECT requests are supported");
    }
    if !version.starts_with("HTTP/1.") {
        bail!("unsupported proxy HTTP version");
    }
    if authority.starts_with('[') {
        let closing = authority[1..]
            .find(']')
            .map(|index| index + 1)
            .context("IPv6 target is missing a closing bracket")?;
        let host = authority[1..closing].to_string();
        let port = authority[closing + 1..]
            .strip_prefix(':')
            .context("proxy target is missing a port")?
            .parse::<u16>()
            .context("proxy target port is invalid")?;
        return Ok((host, port));
    }
    let (host, port) = authority
        .rsplit_once(':')
        .context("proxy target is missing a port")?;
    if host.trim().is_empty() {
        bail!("proxy target host is empty");
    }
    Ok((
        host.to_string(),
        port.parse::<u16>()
            .context("proxy target port is invalid")?,
    ))
}

async fn write_gateway_error(stream: &mut TcpStream, status: u16, reason: &str) -> Result<()> {
    let reason = reason.replace(['\r', '\n'], " ");
    let body = format!("Proxy Gate: {reason}");
    let response = format!(
        "HTTP/1.1 {status} Proxy Gate\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes()).await?;
    let _ = stream.shutdown().await;
    Ok(())
}

fn health_allows(health: Option<&EntryHealth>, allow_handshake_only: bool) -> bool {
    match health.map(|health| &health.status) {
        Some(HealthStatus::Available) => true,
        Some(HealthStatus::HandshakeOnly) => allow_handshake_only,
        Some(HealthStatus::Unavailable) | None => false,
    }
}

fn invalidate_connections(runtime: &mut RuntimeAssignment) {
    let next = runtime.generation.borrow().saturating_add(1);
    let _ = runtime.generation.send(next);
}

fn status_from_state(state: &GatewayState) -> GateStatus {
    let mut assignments = state
        .assignments
        .values()
        .map(status_from_runtime)
        .collect::<Vec<_>>();
    assignments.sort_by(|left, right| left.account_id.cmp(&right.account_id));
    GateStatus {
        updated_at_ms: state.updated_at_ms,
        pool_path: state
            .pool_path
            .as_ref()
            .map(|path| path.display().to_string()),
        pool_revision: state.pool_revision.clone(),
        error: state.error.clone(),
        assignments,
    }
}

fn status_from_runtime(runtime: &RuntimeAssignment) -> AssignmentStatus {
    AssignmentStatus {
        account_id: runtime.configured.account_id.clone(),
        entry_id: runtime.configured.entry_id.clone(),
        fingerprint: runtime.configured.fingerprint.clone(),
        label: runtime.configured.label.clone(),
        endpoint: format!("http://{}", runtime.endpoint),
        upstream_proxy_url: runtime.upstream_proxy_url.clone(),
        allowed: runtime.allowed,
        binding_valid: runtime.binding_valid,
        health: runtime.health,
        latency_ms: runtime.latency_ms,
        error: runtime.error.clone(),
    }
}

fn endpoint(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

fn status_path_for(config_path: &Path) -> PathBuf {
    config_path.with_file_name("proxy-gate-status.json")
}

pub fn control_path_for(config_path: &Path) -> PathBuf {
    config_path.with_file_name("proxy-gate-control.json")
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::fs;
    use std::sync::Arc;
    use std::time::{SystemTime, UNIX_EPOCH};

    use maam_proxy_core::{EntryHealth, HealthStatus};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::{watch, RwLock};

    use super::{
        handle_client, health_allows, parse_connect_target, AssignmentExpectation,
        AssignmentPrecondition, AssignmentRemovalPrecondition, Gateway, GatewayState,
        PoolPrecondition, RuntimeAssignment,
    };
    use crate::config::{Assignment, GateConfig};

    #[test]
    fn parses_ipv4_and_ipv6_connect_targets() {
        assert_eq!(
            parse_connect_target("CONNECT muse.ai:443 HTTP/1.1\r\n\r\n").unwrap(),
            ("muse.ai".to_string(), 443)
        );
        assert_eq!(
            parse_connect_target("CONNECT [2606:4700::1111]:443 HTTP/1.1\r\n\r\n").unwrap(),
            ("2606:4700::1111".to_string(), 443)
        );
    }

    #[test]
    fn rejects_non_connect_requests() {
        assert!(parse_connect_target("GET / HTTP/1.1\r\n\r\n").is_err());
    }

    #[test]
    fn handshake_only_is_configurable() {
        let health = EntryHealth {
            entry_id: "entry".to_string(),
            status: HealthStatus::HandshakeOnly,
            latency_ms: 10,
            message: None,
        };
        assert!(health_allows(Some(&health), true));
        assert!(!health_allows(Some(&health), false));
    }

    fn runtime(
        allowed: bool,
        upstream_proxy_url: Option<String>,
        error: Option<&str>,
    ) -> RuntimeAssignment {
        RuntimeAssignment {
            configured: Assignment {
                account_id: "account-a".to_string(),
                entry_id: "entry-a".to_string(),
                fingerprint: "fingerprint".to_string(),
                label: "entry-a".to_string(),
                port: 19100,
            },
            endpoint: "127.0.0.1:19100".to_string(),
            upstream_proxy_url,
            allowed,
            binding_valid: true,
            health: Some(HealthStatus::Available),
            latency_ms: Some(1),
            error: error.map(str::to_string),
            generation: watch::channel(0).0,
        }
    }

    #[tokio::test]
    async fn blocked_gateway_returns_503_before_contacting_upstream() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (client, server) = tokio::join!(TcpStream::connect(address), async {
            listener.accept().await.unwrap().0
        });
        let mut client = client.unwrap();
        let mut assignments = HashMap::new();
        assignments.insert(
            "account-a".to_string(),
            runtime(false, None, Some("proxy entry unavailable")),
        );
        let state = Arc::new(RwLock::new(GatewayState {
            assignments,
            listeners: HashMap::new(),
            pool_path: None,
            pool_revision: None,
            error: None,
            updated_at_ms: 0,
        }));

        let handler = tokio::spawn(handle_client(server, state, "account-a"));
        client
            .write_all(b"CONNECT muse.ai:443 HTTP/1.1\r\nHost: muse.ai:443\r\n\r\n")
            .await
            .unwrap();
        let mut response = Vec::new();
        client.read_to_end(&mut response).await.unwrap();
        handler.await.unwrap().unwrap();
        let response = String::from_utf8_lossy(&response);
        assert!(response.starts_with("HTTP/1.1 503"));
        assert!(response.contains("proxy entry unavailable"));
    }

    #[tokio::test]
    async fn allowed_gateway_tunnels_through_http_upstream() {
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_address = upstream.local_addr().unwrap();
        let upstream_task = tokio::spawn(async move {
            let (mut stream, _) = upstream.accept().await.unwrap();
            let mut request = Vec::new();
            let mut byte = [0u8; 1];
            while !request.ends_with(b"\r\n\r\n") {
                stream.read_exact(&mut byte).await.unwrap();
                request.push(byte[0]);
            }
            assert!(String::from_utf8_lossy(&request).starts_with("CONNECT muse.ai:443"));
            stream
                .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                .await
                .unwrap();
            let mut payload = [0u8; 4];
            stream.read_exact(&mut payload).await.unwrap();
            assert_eq!(&payload, b"ping");
            stream.write_all(b"pong").await.unwrap();
        });

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (client, server) = tokio::join!(TcpStream::connect(address), async {
            listener.accept().await.unwrap().0
        });
        let mut client = client.unwrap();
        let mut assignments = HashMap::new();
        assignments.insert(
            "account-a".to_string(),
            runtime(true, Some(format!("http://{upstream_address}")), None),
        );
        let state = Arc::new(RwLock::new(GatewayState {
            assignments,
            listeners: HashMap::new(),
            pool_path: None,
            pool_revision: None,
            error: None,
            updated_at_ms: 0,
        }));
        let handler = tokio::spawn(handle_client(server, state, "account-a"));

        client
            .write_all(b"CONNECT muse.ai:443 HTTP/1.1\r\nHost: muse.ai:443\r\n\r\n")
            .await
            .unwrap();
        let mut header = Vec::new();
        let mut byte = [0u8; 1];
        while !header.ends_with(b"\r\n\r\n") {
            client.read_exact(&mut byte).await.unwrap();
            header.push(byte[0]);
        }
        assert!(String::from_utf8_lossy(&header).starts_with("HTTP/1.1 200"));

        client.write_all(b"ping").await.unwrap();
        let mut response = [0u8; 4];
        client.read_exact(&mut response).await.unwrap();
        assert_eq!(&response, b"pong");
        client.shutdown().await.unwrap();
        handler.await.unwrap().unwrap();
        upstream_task.await.unwrap();
    }

    #[tokio::test]
    async fn assignment_reuses_port_and_unassign_stops_only_target_listener() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!("proxy-gate-runtime-listeners-{nonce}"));
        fs::create_dir_all(&directory).unwrap();
        let pool_path = directory.join("sidecar.yaml");
        fs::write(
            &pool_path,
            r#"proxies:
  - {name: fixed-a, type: ss, server: a.example, port: 443, cipher: aes-128-gcm, password: one}
  - {name: fixed-b, type: ss, server: b.example, port: 443, cipher: aes-128-gcm, password: two}
  - {name: fixed-c, type: ss, server: c.example, port: 443, cipher: aes-128-gcm, password: three}
listeners:
  - {name: local-a, type: http, port: 18081, proxy: fixed-a}
  - {name: local-b, type: http, port: 18082, proxy: fixed-b}
  - {name: local-c, type: http, port: 18083, proxy: fixed-c}
  - {name: local-same-a, type: http, port: 18084, proxy: fixed-a}
"#,
        )
        .unwrap();
        let first_probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let second_probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let first_port = first_probe.local_addr().unwrap().port();
        let probe_port = second_probe.local_addr().unwrap().port();
        drop(first_probe);
        drop(second_probe);
        let (port_start, port_end) = if first_port < probe_port {
            (first_port, probe_port)
        } else {
            (probe_port, first_port)
        };
        let config_path = directory.join("proxy-gate.json");
        let config = GateConfig {
            pool_path: Some(pool_path.clone()),
            port_start,
            port_end,
            health_interval_seconds: 3600,
            ..GateConfig::default()
        };
        config.save(&config_path).unwrap();

        let gateway = Gateway::start(config_path.clone()).await.unwrap();
        let first = gateway
            .assign(
                "account-a".to_string(),
                "http:18081".to_string(),
                None,
                None,
            )
            .await
            .unwrap();
        let second = gateway
            .assign(
                "account-b".to_string(),
                "http:18082".to_string(),
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(first.endpoint, format!("http://127.0.0.1:{port_start}"));
        let second_port = second
            .endpoint
            .rsplit_once(':')
            .and_then(|(_, port)| port.parse::<u16>().ok())
            .unwrap();
        assert_eq!(second.endpoint, format!("http://127.0.0.1:{second_port}"));
        assert_eq!(
            TcpStream::connect(("127.0.0.1", port_start)).await.is_ok(),
            true
        );
        assert_eq!(
            TcpStream::connect(("127.0.0.1", second_port)).await.is_ok(),
            true
        );

        let pool = maam_proxy_core::load_pool(&pool_path).unwrap();
        let config = GateConfig::load(&config_path).unwrap();
        let current = config
            .assignments
            .iter()
            .find(|assignment| assignment.account_id == "account-a")
            .unwrap();
        let precondition = AssignmentPrecondition {
            pool: PoolPrecondition {
                source_path: pool.source_path.display().to_string(),
                revision: pool.revision.clone(),
            },
            assignment: Some(AssignmentExpectation {
                entry_id: current.entry_id.clone(),
                fingerprint: current.fingerprint.clone(),
                port: current.port,
            }),
        };
        let stale = gateway
            .assign(
                "account-a".to_string(),
                "http:18082".to_string(),
                None,
                Some(AssignmentPrecondition {
                    pool: PoolPrecondition {
                        source_path: pool.source_path.display().to_string(),
                        revision: "stale-revision".to_string(),
                    },
                    assignment: precondition.assignment.clone(),
                }),
            )
            .await
            .unwrap_err();
        assert_eq!(stale.code(), "PG-POOL-002");
        let unchanged = GateConfig::load(&config_path).unwrap();
        let unchanged_assignment = unchanged
            .assignments
            .iter()
            .find(|assignment| assignment.account_id == "account-a")
            .unwrap();
        assert_eq!(unchanged_assignment.entry_id, current.entry_id);
        assert_eq!(unchanged_assignment.fingerprint, current.fingerprint);
        assert_eq!(unchanged_assignment.port, current.port);

        let entry_mismatch = gateway
            .assign(
                "account-a".to_string(),
                "http:18082".to_string(),
                None,
                Some(AssignmentPrecondition {
                    pool: precondition.pool.clone(),
                    assignment: Some(AssignmentExpectation {
                        entry_id: "http:18082".to_string(),
                        fingerprint: current.fingerprint.clone(),
                        port: current.port,
                    }),
                }),
            )
            .await
            .unwrap_err();
        assert_eq!(entry_mismatch.code(), "PG-BINDING-001");

        let port_mismatch = gateway
            .assign(
                "account-a".to_string(),
                "http:18082".to_string(),
                None,
                Some(AssignmentPrecondition {
                    pool: precondition.pool.clone(),
                    assignment: Some(AssignmentExpectation {
                        entry_id: current.entry_id.clone(),
                        fingerprint: current.fingerprint.clone(),
                        port: second_port,
                    }),
                }),
            )
            .await
            .unwrap_err();
        assert_eq!(port_mismatch.code(), "PG-BINDING-001");

        let mismatched = gateway
            .assign(
                "account-a".to_string(),
                "http:18082".to_string(),
                None,
                Some(AssignmentPrecondition {
                    pool: precondition.pool.clone(),
                    assignment: Some(AssignmentExpectation {
                        entry_id: "http:18082".to_string(),
                        fingerprint: "wrong".to_string(),
                        port: port_start,
                    }),
                }),
            )
            .await
            .unwrap_err();
        assert_eq!(mismatched.code(), "PG-BINDING-001");

        let missing_assignment = gateway
            .assign(
                "account-missing".to_string(),
                "http:18082".to_string(),
                None,
                Some(precondition.clone()),
            )
            .await
            .unwrap_err();
        assert_eq!(missing_assignment.code(), "PG-BINDING-002");

        let unexpected_assignment = gateway
            .assign(
                "account-a".to_string(),
                "http:18082".to_string(),
                None,
                Some(AssignmentPrecondition {
                    pool: precondition.pool.clone(),
                    assignment: None,
                }),
            )
            .await
            .unwrap_err();
        assert_eq!(unexpected_assignment.code(), "PG-BINDING-003");

        let missing_target = gateway
            .assign(
                "account-a".to_string(),
                "http:does-not-exist".to_string(),
                None,
                Some(precondition.clone()),
            )
            .await
            .unwrap_err();
        assert_eq!(missing_target.code(), "PG-ENTRY-001");
        let unchanged_after_errors = GateConfig::load(&config_path).unwrap();
        let unchanged_after_errors = unchanged_after_errors
            .assignments
            .iter()
            .find(|assignment| assignment.account_id == "account-a")
            .unwrap();
        assert_eq!(unchanged_after_errors.entry_id, current.entry_id);
        assert_eq!(unchanged_after_errors.fingerprint, current.fingerprint);
        assert_eq!(unchanged_after_errors.port, current.port);

        let entry_conflict = gateway
            .assign(
                "account-conflict".to_string(),
                "http:18081".to_string(),
                None,
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(entry_conflict.code(), "PG-BINDING-004");
        assert!(entry_conflict.message().contains("account-a"));

        let fingerprint_conflict = gateway
            .assign(
                "account-conflict".to_string(),
                "http:18084".to_string(),
                None,
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(fingerprint_conflict.code(), "PG-BINDING-004");
        assert!(fingerprint_conflict.message().contains("account-a"));
        let unchanged_after_conflicts = GateConfig::load(&config_path).unwrap();
        assert_eq!(unchanged_after_conflicts.assignments.len(), 2);
        assert!(!unchanged_after_conflicts
            .assignments
            .iter()
            .any(|assignment| assignment.account_id == "account-conflict"));

        let updated = gateway
            .assign(
                "account-a".to_string(),
                "http:18083".to_string(),
                None,
                Some(precondition),
            )
            .await
            .unwrap();
        assert_eq!(updated.endpoint, first.endpoint);
        assert_eq!(updated.entry_id, "http:18083");
        assert_ne!(updated.fingerprint, current.fingerprint);

        let cleanup = AssignmentRemovalPrecondition {
            entry_id: updated.entry_id.clone(),
            fingerprint: updated.fingerprint.clone(),
            port: port_start,
            endpoint: updated.endpoint.clone(),
            instance_id: "test-instance".to_string(),
        };
        let stale_cleanup = gateway
            .unassign(
                "account-a".to_string(),
                Some(AssignmentRemovalPrecondition {
                    endpoint: "http://127.0.0.1:65000".to_string(),
                    ..cleanup.clone()
                }),
            )
            .await
            .unwrap_err();
        assert_eq!(stale_cleanup.code(), "PG-BINDING-001");
        assert_eq!(GateConfig::load(&config_path).unwrap().assignments.len(), 2);

        let removed = gateway
            .unassign("account-a".to_string(), Some(cleanup.clone()))
            .await
            .unwrap();
        assert_eq!(removed["outcome"], "cleaned");
        assert_eq!(removed["removed"], true);
        let repeated = gateway
            .unassign("account-a".to_string(), Some(cleanup))
            .await
            .unwrap();
        assert_eq!(repeated["outcome"], "already_absent");
        assert_eq!(repeated["removed"], false);
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        let stopped = TcpStream::connect(("127.0.0.1", first_port)).await;
        assert!(stopped.is_err());
        assert!(TcpStream::connect(("127.0.0.1", second_port)).await.is_ok());
        assert_eq!(
            GateConfig::load(&config_path)
                .unwrap()
                .assignments
                .iter()
                .map(|assignment| assignment.account_id.as_str())
                .collect::<Vec<_>>(),
            vec!["account-b"]
        );
        gateway.request_shutdown();
        fs::remove_dir_all(directory).unwrap();
    }
}
