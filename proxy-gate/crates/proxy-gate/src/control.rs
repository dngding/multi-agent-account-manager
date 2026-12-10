use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::timeout;

use crate::config::atomic_write_json;
use crate::gateway::{
    control_path_for, AssignmentPrecondition, AssignmentRemovalPrecondition, AssignmentStatus,
    Gateway, GatewayError,
};

pub const PROTOCOL_NAME: &str = "PGCP/1";
pub const PROTOCOL_VERSION: u64 = 1;
pub const SCHEMA_VERSION: u64 = 1;
const ASSIGNMENT_PRECONDITION_V1: &str = "assignment.assign.precondition.v1";
const ASSIGNMENT_UNASSIGN_PRECONDITION_V1: &str = "assignment.unassign.precondition.v1";
const ASSIGNMENT_UNIQUE_V1: &str = "assignment.unique.v1";

const MAX_FRAME_BYTES: usize = 64 * 1024;
const IO_TIMEOUT: Duration = Duration::from_secs(10);
const PG_AUTH_001: &str = "PG-AUTH-001";
const PG_PROTO_001: &str = "PG-PROTO-001";
const PG_INSTANCE_001: &str = "PG-INSTANCE-001";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ControlDescriptor {
    pub schema_version: u64,
    pub protocol_version: u64,
    pub transport: String,
    pub host: String,
    pub port: u16,
    pub token: String,
    pub instance_id: String,
    pub pid: u32,
    pub started_at_ms: u64,
}

#[derive(Clone)]
struct ServerContext {
    gateway: Gateway,
    descriptor: ControlDescriptor,
}

pub struct ControlServer {
    descriptor: ControlDescriptor,
    descriptor_path: PathBuf,
    task: JoinHandle<()>,
}

impl ControlServer {
    pub async fn start(gateway: Gateway, config_path: &Path) -> Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .context("failed to bind PGCP control listener")?;
        let address = listener
            .local_addr()
            .context("failed to read PGCP control listener address")?;
        let descriptor = ControlDescriptor {
            schema_version: SCHEMA_VERSION,
            protocol_version: PROTOCOL_VERSION,
            transport: "tcp-jsonl".to_string(),
            host: "127.0.0.1".to_string(),
            port: address.port(),
            token: random_hex(32).context("failed to generate control token")?,
            instance_id: random_hex(16).context("failed to generate control instance ID")?,
            pid: std::process::id(),
            started_at_ms: now_ms(),
        };
        let descriptor_path = control_path_for(config_path);
        atomic_write_json(&descriptor_path, &descriptor)
            .context("failed to write PGCP control descriptor")?;

        let context = Arc::new(ServerContext {
            gateway,
            descriptor: descriptor.clone(),
        });
        let (stop, mut stop_rx) = watch::channel(false);
        let task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    changed = stop_rx.changed() => {
                        if changed.is_err() || *stop_rx.borrow() {
                            break;
                        }
                    }
                    accepted = listener.accept() => {
                        match accepted {
                            Ok((mut stream, peer)) => {
                                if !peer.ip().is_loopback() {
                                    let _ = write_error(
                                        &mut stream,
                                        Value::Null,
                                        -32001,
                                        PG_AUTH_001,
                                        "control peer must be loopback",
                                    ).await;
                                    continue;
                                }
                                let connection_context = Arc::clone(&context);
                                tokio::spawn(async move {
                                    if let Err(error) =
                                        handle_connection(stream, connection_context).await
                                    {
                                        eprintln!("PGCP connection ended: {error:#}");
                                    }
                                });
                            }
                            Err(error) => {
                                eprintln!("PGCP control accept failed: {error}");
                                tokio::time::sleep(Duration::from_millis(100)).await;
                            }
                        }
                    }
                }
            }
            let _ = stop.send(false);
        });

        Ok(Self {
            descriptor,
            descriptor_path,
            task,
        })
    }

    pub fn descriptor(&self) -> &ControlDescriptor {
        &self.descriptor
    }
}

impl Drop for ControlServer {
    fn drop(&mut self) {
        self.task.abort();
        let owned_by_this_instance = std::fs::read(&self.descriptor_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<ControlDescriptor>(&bytes).ok())
            .is_some_and(|descriptor| {
                descriptor.instance_id == self.descriptor.instance_id
                    && descriptor.pid == self.descriptor.pid
            });
        if owned_by_this_instance {
            let _ = std::fs::remove_file(&self.descriptor_path);
        }
    }
}

#[derive(Debug)]
struct RpcFailure {
    rpc_code: i64,
    code: &'static str,
    message: String,
    id: Value,
}

impl RpcFailure {
    fn new(id: Value, rpc_code: i64, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            rpc_code,
            code,
            message: message.into(),
            id,
        }
    }

    fn protocol(message: impl Into<String>) -> Self {
        Self::new(Value::Null, -32600, PG_PROTO_001, message)
    }

    fn with_id(mut self, id: Value) -> Self {
        self.id = id;
        self
    }
}

#[derive(Debug)]
struct Auth {
    token: String,
    instance_id: String,
    protocol_version: u64,
}

#[derive(Debug)]
struct RpcRequest {
    id: Value,
    method: String,
    params: Map<String, Value>,
}

struct CommandOutcome {
    result: Value,
    shutdown: bool,
}

async fn handle_connection(stream: TcpStream, context: Arc<ServerContext>) -> Result<()> {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);

    let hello = match read_request(&mut reader).await {
        Ok(Some(request)) => request,
        Ok(None) => return Ok(()),
        Err(failure) => {
            write_failure(&mut write_half, failure).await?;
            return Ok(());
        }
    };
    if hello.method != "system.hello" {
        write_failure(
            &mut write_half,
            RpcFailure::new(
                hello.id,
                -32001,
                PG_AUTH_001,
                "the first command must be system.hello",
            ),
        )
        .await?;
        return Ok(());
    }
    if let Err(failure) = validate_auth(&hello.params, &context.descriptor) {
        write_failure(&mut write_half, failure.with_id(hello.id)).await?;
        return Ok(());
    }

    let hello_result = hello_result(&context).await;
    write_result(&mut write_half, hello.id, hello_result).await?;

    let command = match read_request(&mut reader).await {
        Ok(Some(request)) => request,
        Ok(None) => return Ok(()),
        Err(failure) => {
            write_failure(&mut write_half, failure).await?;
            return Ok(());
        }
    };
    if command.method == "system.hello" {
        write_failure(
            &mut write_half,
            RpcFailure::new(
                command.id,
                -32600,
                PG_PROTO_001,
                "only one business command is allowed after system.hello",
            ),
        )
        .await?;
        return Ok(());
    }
    if let Some(auth) = optional_auth(&command.params) {
        if let Err(failure) = validate_auth_value(&auth, &context.descriptor) {
            write_failure(&mut write_half, failure.with_id(command.id)).await?;
            return Ok(());
        }
    }

    match dispatch(&context, &command).await {
        Ok(outcome) => {
            write_result(&mut write_half, command.id, outcome.result).await?;
            if outcome.shutdown {
                context.gateway.request_shutdown();
            }
        }
        Err(failure) => write_failure(&mut write_half, failure.with_id(command.id)).await?,
    }
    Ok(())
}

async fn read_request(
    reader: &mut BufReader<OwnedReadHalf>,
) -> std::result::Result<Option<RpcRequest>, RpcFailure> {
    let mut frame = Vec::new();
    let read = read_frame_limited(reader, &mut frame).await?;
    if read == 0 {
        return Ok(None);
    }
    if !frame.ends_with(b"\n") {
        return Err(RpcFailure::new(
            Value::Null,
            -32700,
            PG_PROTO_001,
            "JSON Lines frame must end with a newline",
        ));
    }
    while frame
        .last()
        .is_some_and(|byte| *byte == b'\n' || *byte == b'\r')
    {
        frame.pop();
    }
    let value: Value = serde_json::from_slice(&frame).map_err(|error| {
        RpcFailure::new(
            Value::Null,
            -32700,
            PG_PROTO_001,
            format!("invalid JSON: {error}"),
        )
    })?;
    parse_request(value)
}

async fn read_frame_limited(
    reader: &mut BufReader<OwnedReadHalf>,
    frame: &mut Vec<u8>,
) -> std::result::Result<usize, RpcFailure> {
    loop {
        let available = timeout(IO_TIMEOUT, reader.fill_buf())
            .await
            .map_err(|_| {
                RpcFailure::new(
                    Value::Null,
                    -32700,
                    PG_PROTO_001,
                    "timed out waiting for JSON Line",
                )
            })?
            .map_err(|error| {
                RpcFailure::new(
                    Value::Null,
                    -32700,
                    PG_PROTO_001,
                    format!("failed to read JSON Line: {error}"),
                )
            })?;
        if available.is_empty() {
            return Ok(frame.len());
        }
        let take = available
            .iter()
            .position(|byte| *byte == b'\n')
            .map(|position| position + 1)
            .unwrap_or(available.len());
        if frame.len() + take > MAX_FRAME_BYTES {
            return Err(RpcFailure::new(
                Value::Null,
                -32700,
                PG_PROTO_001,
                "JSON Line exceeds 64 KiB",
            ));
        }
        let has_newline = available.get(take.saturating_sub(1)) == Some(&b'\n');
        frame.extend_from_slice(&available[..take]);
        reader.consume(take);
        if has_newline {
            return Ok(frame.len());
        }
    }
}

fn parse_request(value: Value) -> std::result::Result<Option<RpcRequest>, RpcFailure> {
    let object = value.as_object().ok_or_else(|| {
        RpcFailure::new(
            Value::Null,
            -32600,
            PG_PROTO_001,
            "JSON-RPC request must be an object",
        )
    })?;
    let id = object.get("id").cloned().ok_or_else(|| {
        RpcFailure::new(Value::Null, -32600, PG_PROTO_001, "JSON-RPC id is required")
    })?;
    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err(RpcFailure::new(
            id,
            -32600,
            PG_PROTO_001,
            "jsonrpc must be exactly 2.0",
        ));
    }
    let method = object
        .get("method")
        .and_then(Value::as_str)
        .filter(|method| !method.trim().is_empty())
        .ok_or_else(|| {
            RpcFailure::new(
                id.clone(),
                -32600,
                PG_PROTO_001,
                "method must be a non-empty string",
            )
        })?;
    let params = match object.get("params") {
        None => Map::new(),
        Some(Value::Object(params)) => params.clone(),
        Some(_) => {
            return Err(RpcFailure::new(
                id,
                -32602,
                PG_PROTO_001,
                "params must be an object",
            ))
        }
    };
    Ok(Some(RpcRequest {
        id,
        method: method.to_string(),
        params,
    }))
}

fn optional_auth(params: &Map<String, Value>) -> Option<Value> {
    params.get("auth").cloned().or_else(|| {
        params
            .contains_key("token")
            .then(|| Value::Object(params.clone()))
    })
}

fn validate_auth(
    params: &Map<String, Value>,
    descriptor: &ControlDescriptor,
) -> std::result::Result<(), RpcFailure> {
    let auth = parse_auth(params)?;
    validate_auth_parts(&auth, descriptor)
}

fn validate_auth_value(
    value: &Value,
    descriptor: &ControlDescriptor,
) -> std::result::Result<(), RpcFailure> {
    let params = value.as_object().ok_or_else(|| {
        RpcFailure::protocol("auth must be an object with token, instanceId, and protocolVersion")
    })?;
    let auth = parse_auth(params)?;
    validate_auth_parts(&auth, descriptor)
}

fn validate_auth_parts(
    auth: &Auth,
    descriptor: &ControlDescriptor,
) -> std::result::Result<(), RpcFailure> {
    if !constant_time_eq(auth.token.as_bytes(), descriptor.token.as_bytes()) {
        return Err(RpcFailure::new(
            Value::Null,
            -32001,
            PG_AUTH_001,
            "control token is invalid",
        ));
    }
    if auth.instance_id != descriptor.instance_id {
        return Err(RpcFailure::new(
            Value::Null,
            -32002,
            PG_INSTANCE_001,
            "control instanceId does not match",
        ));
    }
    if auth.protocol_version != descriptor.protocol_version {
        return Err(RpcFailure::new(
            Value::Null,
            -32600,
            PG_PROTO_001,
            format!("protocolVersion must be {}", descriptor.protocol_version),
        ));
    }
    Ok(())
}

fn parse_auth(params: &Map<String, Value>) -> std::result::Result<Auth, RpcFailure> {
    let nested = params
        .get("auth")
        .and_then(Value::as_object)
        .unwrap_or(params);
    let token = nested
        .get("token")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| {
            nested
                .get("authorization")
                .and_then(Value::as_str)
                .and_then(|value| value.strip_prefix("Bearer "))
                .map(str::to_string)
        })
        .ok_or_else(|| {
            RpcFailure::new(
                Value::Null,
                -32001,
                PG_AUTH_001,
                "system.hello.params.token is required",
            )
        })?;
    let instance_id = nested
        .get("instanceId")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| {
            RpcFailure::new(
                Value::Null,
                -32002,
                PG_INSTANCE_001,
                "system.hello.params.instanceId is required",
            )
        })?;
    let protocol_version = nested
        .get("protocolVersion")
        .and_then(Value::as_u64)
        .ok_or_else(|| {
            RpcFailure::new(
                Value::Null,
                -32602,
                PG_PROTO_001,
                "system.hello.params.protocolVersion is required",
            )
        })?;
    Ok(Auth {
        token,
        instance_id,
        protocol_version,
    })
}

async fn dispatch(
    context: &ServerContext,
    request: &RpcRequest,
) -> std::result::Result<CommandOutcome, RpcFailure> {
    let result = match request.method.as_str() {
        "system.hello" => hello_result(context).await,
        "system.snapshot" => {
            let mut snapshot = hello_result(context).await;
            if let Value::Object(object) = &mut snapshot {
                object.insert(
                    "status".to_string(),
                    serde_json::to_value(context.gateway.status().await)
                        .map_err(internal_failure)?,
                );
            }
            snapshot
        }
        "status.get" => {
            serde_json::to_value(context.gateway.status().await).map_err(internal_failure)?
        }
        "pool.inspect" => map_gateway_result(context.gateway.inspect_pool().await)?,
        "pool.probe" => {
            let entry_ids = optional_string_array(&request.params, "entryIds")?;
            map_gateway_result(context.gateway.probe_pool(entry_ids).await)?
        }
        "pool.setSource" => {
            let source = required_string(&request.params, "sourcePath")?;
            map_gateway_result(context.gateway.set_pool_source(source).await)?
        }
        "assignment.assign" => {
            let account_id = required_string(&request.params, "accountId")?;
            let entry_id = required_string(&request.params, "entryId")?;
            let port = optional_port(&request.params)?;
            let precondition = optional_assignment_precondition(&request.params)?;
            let assignment = serde_json::from_value::<AssignmentStatus>(map_gateway_result(
                context
                    .gateway
                    .assign(account_id, entry_id, port, precondition)
                    .await,
            )?)
            .map_err(internal_failure)?;
            // Refresh immediately so the account manager receives a usable
            // allow/deny decision instead of waiting for the periodic interval.
            // The assignment remains persisted and fail-closed if this refresh
            // fails; the next status result carries that reason.
            let _ = context.gateway.refresh_now().await;
            let refreshed = context
                .gateway
                .status()
                .await
                .assignments
                .into_iter()
                .find(|item| item.account_id == assignment.account_id)
                .unwrap_or(assignment);
            json!({"assignment": refreshed})
        }
        "assignment.unassign" => {
            let account_id = required_string(&request.params, "accountId")?;
            let precondition = optional_assignment_removal_precondition(&request.params)?;
            if precondition.as_ref().is_some_and(|expected| {
                expected.instance_id != context.descriptor.instance_id
            }) {
                return Err(RpcFailure::new(
                    Value::Null,
                    -32002,
                    PG_INSTANCE_001,
                    "assignment cleanup instanceId does not match this Gate instance",
                ));
            }
            map_gateway_result(context.gateway.unassign(account_id, precondition).await)?
        }
        "system.shutdown" => {
            return Ok(CommandOutcome {
                result: json!({
                    "accepted": true,
                    "instanceId": context.descriptor.instance_id,
                }),
                shutdown: true,
            })
        }
        _ => {
            return Err(RpcFailure::new(
                Value::Null,
                -32601,
                PG_PROTO_001,
                format!("unknown method {}", request.method),
            ))
        }
    };
    Ok(CommandOutcome {
        result,
        shutdown: false,
    })
}

async fn hello_result(context: &ServerContext) -> Value {
    json!({
        "protocol": PROTOCOL_NAME,
        "protocolVersion": context.descriptor.protocol_version,
        "instanceId": context.descriptor.instance_id,
        "pid": context.descriptor.pid,
        "startedAtMs": context.descriptor.started_at_ms,
        "capabilities": [
            ASSIGNMENT_PRECONDITION_V1,
            ASSIGNMENT_UNASSIGN_PRECONDITION_V1,
            ASSIGNMENT_UNIQUE_V1,
        ],
    })
}

fn required_string(
    params: &Map<String, Value>,
    field: &str,
) -> std::result::Result<String, RpcFailure> {
    let nested = params.get("auth").and_then(Value::as_object);
    params
        .get(field)
        .or_else(|| nested.and_then(|nested| nested.get(field)))
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(str::to_string)
        .ok_or_else(|| {
            RpcFailure::new(
                Value::Null,
                -32602,
                PG_PROTO_001,
                format!("params.{field} must be a non-empty string"),
            )
        })
}

fn optional_string_array(
    params: &Map<String, Value>,
    field: &str,
) -> std::result::Result<Option<Vec<String>>, RpcFailure> {
    let Some(value) = params.get(field) else {
        return Ok(None);
    };
    let values = value.as_array().ok_or_else(|| {
        RpcFailure::new(
            Value::Null,
            -32602,
            PG_PROTO_001,
            format!("params.{field} must be an array of strings"),
        )
    })?;
    values
        .iter()
        .map(|value| {
            value.as_str().map(str::to_string).ok_or_else(|| {
                RpcFailure::new(
                    Value::Null,
                    -32602,
                    PG_PROTO_001,
                    format!("params.{field} must contain only strings"),
                )
            })
        })
        .collect::<std::result::Result<Vec<_>, _>>()
        .map(Some)
}

fn optional_port(params: &Map<String, Value>) -> std::result::Result<Option<u16>, RpcFailure> {
    let Some(value) = params.get("port") else {
        return Ok(None);
    };
    let port = value.as_u64().ok_or_else(|| {
        RpcFailure::new(
            Value::Null,
            -32602,
            PG_PROTO_001,
            "params.port must be an integer",
        )
    })?;
    u16::try_from(port)
        .ok()
        .filter(|port| *port > 0)
        .map(Some)
        .ok_or_else(|| {
            RpcFailure::new(
                Value::Null,
                -32602,
                PG_PROTO_001,
                "params.port must be between 1 and 65535",
            )
        })
}

fn optional_assignment_precondition(
    params: &Map<String, Value>,
) -> std::result::Result<Option<AssignmentPrecondition>, RpcFailure> {
    let Some(value) = params.get("precondition") else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    serde_json::from_value(value.clone())
        .map(Some)
        .map_err(|error| {
            RpcFailure::new(
                Value::Null,
                -32602,
                PG_PROTO_001,
                format!("params.precondition is invalid: {error}"),
            )
        })
}

fn optional_assignment_removal_precondition(
    params: &Map<String, Value>,
) -> std::result::Result<Option<AssignmentRemovalPrecondition>, RpcFailure> {
    let Some(value) = params.get("precondition") else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    serde_json::from_value(value.clone())
        .map(Some)
        .map_err(|error| {
            RpcFailure::new(
                Value::Null,
                -32602,
                PG_PROTO_001,
                format!("params.precondition is invalid: {error}"),
            )
        })
}

fn map_gateway_result<T: Serialize>(
    result: std::result::Result<T, GatewayError>,
) -> std::result::Result<Value, RpcFailure> {
    let value = result.map_err(gateway_failure)?;
    serde_json::to_value(value).map_err(internal_failure)
}

fn gateway_failure(error: GatewayError) -> RpcFailure {
    let rpc_code = match error.code() {
        PG_AUTH_001 => -32001,
        PG_INSTANCE_001 => -32002,
        PG_PROTO_001 => -32602,
        _ => -32003,
    };
    RpcFailure::new(
        Value::Null,
        rpc_code,
        match error.code() {
            PG_AUTH_001 => PG_AUTH_001,
            PG_INSTANCE_001 => PG_INSTANCE_001,
            PG_PROTO_001 => PG_PROTO_001,
            "PG-POOL-001" => "PG-POOL-001",
            "PG-POOL-002" => "PG-POOL-002",
            "PG-POOL-003" => "PG-POOL-003",
            "PG-ENTRY-001" => "PG-ENTRY-001",
            "PG-BINDING-001" => "PG-BINDING-001",
            "PG-BINDING-002" => "PG-BINDING-002",
            "PG-BINDING-003" => "PG-BINDING-003",
            "PG-BINDING-004" => "PG-BINDING-004",
            "PG-PORT-001" => "PG-PORT-001",
            _ => PG_PROTO_001,
        },
        error.message(),
    )
}

fn internal_failure(error: serde_json::Error) -> RpcFailure {
    RpcFailure::new(
        Value::Null,
        -32603,
        "PG-PROTO-001",
        format!("failed to encode JSON-RPC result: {error}"),
    )
}

async fn write_result(writer: &mut OwnedWriteHalf, id: Value, result: Value) -> Result<()> {
    write_value(
        writer,
        &json!({"jsonrpc": "2.0", "id": id, "result": result}),
    )
    .await
}

async fn write_failure(writer: &mut OwnedWriteHalf, failure: RpcFailure) -> Result<()> {
    let response = json!({
        "jsonrpc": "2.0",
        "id": failure.id,
        "error": {
            "code": failure.rpc_code,
            "message": failure.message,
            "data": {
                "code": failure.code,
            }
        }
    });
    write_value(writer, &response).await
}

async fn write_error(
    stream: &mut TcpStream,
    id: Value,
    rpc_code: i64,
    code: &'static str,
    message: &str,
) -> Result<()> {
    let response = json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": rpc_code,
            "message": message,
            "data": {"code": code},
        }
    });
    let payload = serde_json::to_vec(&response)?;
    stream.write_all(&payload).await?;
    stream.write_all(b"\n").await?;
    stream.shutdown().await?;
    Ok(())
}

async fn write_value(writer: &mut OwnedWriteHalf, value: &Value) -> Result<()> {
    let mut payload = serde_json::to_vec(value)?;
    payload.push(b'\n');
    timeout(IO_TIMEOUT, writer.write_all(&payload))
        .await
        .context("timed out writing JSON-RPC response")??;
    timeout(IO_TIMEOUT, writer.flush())
        .await
        .context("timed out flushing JSON-RPC response")??;
    Ok(())
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    let mut difference = left.len() ^ right.len();
    let length = left.len().max(right.len());
    for index in 0..length {
        let left = left.get(index).copied().unwrap_or(0);
        let right = right.get(index).copied().unwrap_or(0);
        difference |= (left ^ right) as usize;
    }
    difference == 0
}

fn random_hex(bytes: usize) -> Result<String> {
    let mut random = vec![0u8; bytes];
    getrandom::fill(&mut random).context("operating-system randomness is unavailable")?;
    Ok(random.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpStream;

    use super::{
        constant_time_eq, gateway_failure, read_frame_limited, ControlDescriptor, ControlServer,
        MAX_FRAME_BYTES,
    };
    use crate::config::GateConfig;
    use crate::gateway::{Gateway, GatewayError};

    #[test]
    fn constant_time_comparison_matches_regular_comparison() {
        assert!(constant_time_eq(b"secret", b"secret"));
        assert!(!constant_time_eq(b"secret", b"secreu"));
        assert!(!constant_time_eq(b"secret", b"secret-longer"));
    }

    #[test]
    fn assignment_uniqueness_error_keeps_pg_code() {
        let failure = gateway_failure(GatewayError::new(
            "PG-BINDING-004",
            "upstream assignment conflict",
        ));
        assert_eq!(failure.rpc_code, -32003);
        assert_eq!(failure.code, "PG-BINDING-004");
    }

    #[tokio::test]
    async fn frame_limit_is_enforced_while_bytes_are_read() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (client, server) = tokio::join!(TcpStream::connect(address), async {
            listener.accept().await.unwrap().0
        });
        let mut client = client.unwrap();
        let payload = vec![b'x'; MAX_FRAME_BYTES + 1];
        let writer = tokio::spawn(async move {
            let _ = client.write_all(&payload).await;
        });
        let (read_half, _) = server.into_split();
        let mut reader = BufReader::new(read_half);
        let mut frame = Vec::new();
        let error = read_frame_limited(&mut reader, &mut frame)
            .await
            .unwrap_err();
        assert!(error.message.contains("64 KiB"));
        assert!(frame.len() <= MAX_FRAME_BYTES);
        writer.await.unwrap();
    }

    #[tokio::test]
    async fn hello_and_one_business_command_work_and_descriptor_is_removed() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!("proxy-gate-control-{nonce}"));
        fs::create_dir_all(&directory).unwrap();
        let pool = directory.join("sidecar.yaml");
        fs::write(&pool, "proxies: []\nlisteners: []\n").unwrap();
        let config_path = directory.join("proxy-gate.json");
        GateConfig {
            pool_path: Some(pool),
            health_interval_seconds: 3600,
            ..GateConfig::default()
        }
        .save(&config_path)
        .unwrap();
        let gateway = Gateway::start(config_path.clone()).await.unwrap();
        let control = ControlServer::start(gateway.clone(), &config_path)
            .await
            .unwrap();
        let descriptor = control.descriptor().clone();
        let descriptor_path = config_path.with_file_name("proxy-gate-control.json");
        let persisted: ControlDescriptor =
            serde_json::from_slice(&fs::read(&descriptor_path).unwrap()).unwrap();
        assert_eq!(persisted, descriptor);
        assert_eq!(descriptor.token.len(), 64);

        let mut stream = TcpStream::connect(("127.0.0.1", descriptor.port))
            .await
            .unwrap();
        stream
            .write_all(
                format!(
                    "{}\n{}\n",
                    json!({
                        "jsonrpc": "2.0",
                        "id": 1,
                        "method": "system.hello",
                        "params": {
                            "token": descriptor.token,
                            "instanceId": descriptor.instance_id,
                            "protocolVersion": 1
                        }
                    }),
                    json!({"jsonrpc": "2.0", "id": 2, "method": "status.get", "params": {}})
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        let mut reader = BufReader::new(stream);
        let mut first = String::new();
        let mut second = String::new();
        reader.read_line(&mut first).await.unwrap();
        reader.read_line(&mut second).await.unwrap();
        let first: Value = serde_json::from_str(&first).unwrap();
        let second: Value = serde_json::from_str(&second).unwrap();
        assert_eq!(first["result"]["protocol"], "PGCP/1");
        assert_eq!(
            first["result"]["capabilities"],
            json!([
                "assignment.assign.precondition.v1",
                "assignment.unassign.precondition.v1",
                "assignment.unique.v1"
            ])
        );
        assert!(second["result"].get("assignments").is_some());

        drop(control);
        assert!(!descriptor_path.exists());
        gateway.request_shutdown();
        fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    async fn wrong_token_returns_standard_error_with_pg_code() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!("proxy-gate-control-auth-{nonce}"));
        fs::create_dir_all(&directory).unwrap();
        let pool = directory.join("sidecar.yaml");
        fs::write(&pool, "proxies: []\nlisteners: []\n").unwrap();
        let config_path = directory.join("proxy-gate.json");
        GateConfig {
            pool_path: Some(pool),
            health_interval_seconds: 3600,
            ..GateConfig::default()
        }
        .save(&config_path)
        .unwrap();
        let gateway = Gateway::start(config_path.clone()).await.unwrap();
        let control = ControlServer::start(gateway.clone(), &config_path)
            .await
            .unwrap();
        let descriptor = control.descriptor();
        let mut stream = TcpStream::connect(("127.0.0.1", descriptor.port))
            .await
            .unwrap();
        stream
            .write_all(
                format!(
                    "{}\n",
                    json!({
                        "jsonrpc": "2.0",
                        "id": 7,
                        "method": "system.hello",
                        "params": {
                            "token": "wrong",
                            "instanceId": descriptor.instance_id,
                            "protocolVersion": 1
                        }
                    })
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        let mut reader = BufReader::new(stream);
        let mut response = String::new();
        reader.read_line(&mut response).await.unwrap();
        let response: Value = serde_json::from_str(&response).unwrap();
        assert_eq!(response["error"]["data"]["code"], "PG-AUTH-001");

        drop(control);
        gateway.request_shutdown();
        fs::remove_dir_all(directory).unwrap();
    }
}
