#![allow(dead_code)]

#[path = "../../../src-tauri/src/proxy_gate_adapter.rs"]
mod proxy_gate_adapter;

#[cfg(test)]
mod tests {
  use std::fs;
  use std::os::unix::fs::PermissionsExt;
  use std::path::PathBuf;
  use std::time::{SystemTime, UNIX_EPOCH};

  use crate::proxy_gate_adapter::ProxyGateAdapter;

  #[test]
  fn adapter_uses_pgcp_for_assign_snapshot_and_unassign() {
    let nonce = SystemTime::now()
      .duration_since(UNIX_EPOCH)
      .unwrap()
      .as_nanos();
    let root = std::env::temp_dir().join(format!("proxy-gate-adapter-{nonce}"));
    fs::create_dir_all(&root).unwrap();

    let exe = root.join("proxy-gate.exe");
    let config = root.join("proxy-gate.json");
    let pool = root.join("sidecar.yaml");
    fs::write(&pool, "proxies: []\nlisteners: []\n").unwrap();
    fs::write(
      &config,
      serde_json::to_vec_pretty(&serde_json::json!({
          "version": 1,
          "poolPath": pool,
          "listenHost": "127.0.0.1",
          "portStart": 19100,
          "portEnd": 19199,
          "healthTarget": "https://muse.ai/",
          "healthIntervalSeconds": 60,
          "allowHandshakeOnly": true,
          "assignments": []
      }))
      .unwrap(),
    )
    .unwrap();
    fs::write(
      &exe,
      r#"#!/usr/bin/env python3
import json
import os
import socket
import sys
import time

args = sys.argv[1:]
config_path = args[args.index("--config") + 1]
with open(config_path, "r", encoding="utf-8") as handle:
    config = json.load(handle)

token = "ab" * 32
instance_id = "cd" * 16
server = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
server.bind(("127.0.0.1", 0))
server.listen()
server.settimeout(0.2)
descriptor_path = os.path.join(os.path.dirname(config_path), "proxy-gate-control.json")
descriptor = {
    "schemaVersion": 1,
    "protocolVersion": 1,
    "transport": "tcp-jsonl",
    "host": "127.0.0.1",
    "port": server.getsockname()[1],
    "token": token,
    "instanceId": instance_id,
    "pid": os.getpid(),
    "startedAtMs": int(time.time() * 1000),
}
temporary = descriptor_path + ".tmp"
with open(temporary, "w", encoding="utf-8") as handle:
    json.dump(descriptor, handle)
os.replace(temporary, descriptor_path)

def status():
    return {
        "updatedAtMs": int(time.time() * 1000),
        "poolPath": config.get("poolPath"),
        "poolRevision": "revision-1",
        "error": None,
        "assignments": [
            {
                "accountId": item["accountId"],
                "entryId": item["entryId"],
                "fingerprint": item["fingerprint"],
                "label": item["label"],
                "endpoint": "http://127.0.0.1:%d" % item["port"],
                "upstreamProxyUrl": "socks5://127.0.0.1:7891",
                "allowed": True,
                "bindingValid": True,
                "health": "available",
                "latencyMs": 42,
                "error": None,
            }
            for item in config["assignments"]
        ],
    }

def entry():
    return {
        "id": "socks5:7891",
        "label": "fixed 7891",
        "proxyUrl": "socks5://127.0.0.1:7891",
        "fingerprint": "fingerprint-1",
        "duplicateCount": 1,
    }

def send(connection, payload):
    connection.sendall(json.dumps(payload).encode("utf-8") + b"\n")

shutdown = False
while not shutdown:
    try:
        connection, _ = server.accept()
    except socket.timeout:
        continue
    with connection:
        stream = connection.makefile("rwb")
        hello = json.loads(stream.readline())
        params = hello.get("params", {})
        if (
            hello.get("method") != "system.hello"
            or params.get("token") != token
            or params.get("instanceId") != instance_id
        ):
            send(connection, {
                "jsonrpc": "2.0",
                "id": hello.get("id"),
                "error": {
                    "code": -32001,
                    "message": "invalid hello",
                    "data": {"code": "PG-AUTH-001"},
                },
            })
            continue
        send(connection, {
            "jsonrpc": "2.0",
            "id": hello.get("id"),
            "result": {
                "protocol": "PGCP/1",
                "protocolVersion": 1,
                "instanceId": instance_id,
                "pid": os.getpid(),
                "startedAtMs": descriptor["startedAtMs"],
                "capabilities": [
                    "assignment.assign.precondition.v1",
                    "assignment.unique.v1",
                ],
            },
        })
        line = stream.readline()
        if not line:
            continue
        request = json.loads(line)
        method = request.get("method")
        request_params = request.get("params", {})
        if method == "assignment.assign":
            account_id = request_params["accountId"]
            requested_entry = request_params["entryId"]
            conflict = next(
                (
                    item
                    for item in config["assignments"]
                    if item["accountId"] != account_id
                    and (
                        item["entryId"] == requested_entry
                        or item["fingerprint"] == "fingerprint-1"
                    )
                ),
                None,
            )
            if conflict is not None:
                send(connection, {
                    "jsonrpc": "2.0",
                    "id": request.get("id"),
                    "error": {
                        "code": -32003,
                        "message": "assignment already uses this entry or fingerprint",
                        "data": {"code": "PG-BINDING-004"},
                    },
                })
                continue
            assignment = {
                "accountId": account_id,
                "entryId": requested_entry,
                "fingerprint": "fingerprint-1",
                "label": "fixed 7891",
                "port": 19100,
            }
            config["assignments"] = [
                item for item in config["assignments"] if item["accountId"] != account_id
            ]
            config["assignments"].append(assignment)
            with open(config_path, "w", encoding="utf-8") as handle:
                json.dump(config, handle)
            result = {
                "assignment": next(
                    item
                    for item in status()["assignments"]
                    if item["accountId"] == account_id
                )
            }
        elif method == "assignment.unassign":
            account_id = request_params["accountId"]
            config["assignments"] = [
                item for item in config["assignments"] if item["accountId"] != account_id
            ]
            with open(config_path, "w", encoding="utf-8") as handle:
                json.dump(config, handle)
            result = {"accountId": account_id, "removed": True, "status": status()}
        elif method == "system.snapshot":
            result = {
                "protocol": "PGCP/1",
                "protocolVersion": 1,
                "instanceId": instance_id,
                "pid": os.getpid(),
                "startedAtMs": descriptor["startedAtMs"],
                "status": status(),
            }
        elif method == "status.get":
            result = status()
        elif method == "pool.inspect":
            result = {
                "sourcePath": config.get("poolPath"),
                "revision": "revision-1",
                "entries": [entry()],
            }
        elif method == "pool.probe":
            result = {
                "sourcePath": config.get("poolPath"),
                "revision": "revision-1",
                "entries": [entry()],
                "health": [{
                    "entryId": "socks5:7891",
                    "status": "available",
                    "latencyMs": 42,
                    "message": None,
                }],
            }
        elif method == "system.shutdown":
            result = {"accepted": True, "instanceId": instance_id}
            shutdown = True
        else:
            send(connection, {
                "jsonrpc": "2.0",
                "id": request.get("id"),
                "error": {
                    "code": -32601,
                    "message": "unknown method",
                    "data": {"code": "PG-PROTO-001"},
                },
            })
            continue
        send(connection, {"jsonrpc": "2.0", "id": request.get("id"), "result": result})

try:
    os.remove(descriptor_path)
except FileNotFoundError:
    pass
"#,
    )
    .unwrap();
    let mut permissions = fs::metadata(&exe).unwrap().permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&exe, permissions).unwrap();

    std::env::set_var("PROXY_GATE_EXE", &exe);
    std::env::set_var("PROXY_GATE_CONFIG", &config);
    let adapter = ProxyGateAdapter::new(PathBuf::from(&root));

    let assigned = adapter
      .assign("muse", "account-uuid", "socks5:7891")
      .unwrap();
    assert_eq!(assigned.account_id, "muse:account-uuid");
    assert_eq!(assigned.port, 19100);
    assert_eq!(assigned.endpoint, "http://127.0.0.1:19100");
    assert!(assigned.binding_valid);
    assert_eq!(assigned.allowed, Some(true));

    let snapshot = adapter.snapshot();
    assert!(snapshot.available);
    assert!(snapshot.running);
    assert_eq!(snapshot.entries.len(), 1);
    assert_eq!(snapshot.assignments.len(), 1);

    let probe = adapter.probe_pool();
    assert!(probe.available);
    assert_eq!(probe.entries[0].health, "available");

    adapter.unassign("muse", "account-uuid").unwrap();
    assert!(adapter.snapshot().assignments.is_empty());
    adapter.stop().unwrap();

    std::env::remove_var("PROXY_GATE_EXE");
    std::env::remove_var("PROXY_GATE_CONFIG");
    fs::remove_dir_all(root).unwrap();
  }
}
