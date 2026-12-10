# Proxy Gate Control Protocol v1

PGCP/1 is the loopback control protocol for a running Proxy Gate instance. It
uses JSON-RPC 2.0 requests and responses encoded as one JSON object per line
over TCP.

## Discovery

`proxy-gate run` and `proxy-gate tray` bind a control listener on
`127.0.0.1:0`. After the listener is ready, the process atomically writes
`proxy-gate-control.json` next to the selected Gate configuration:

```json
{
  "schemaVersion": 1,
  "protocolVersion": 1,
  "transport": "tcp-jsonl",
  "host": "127.0.0.1",
  "port": 53271,
  "token": "<64 lowercase hexadecimal characters>",
  "instanceId": "<32 lowercase hexadecimal characters>",
  "pid": 12345,
  "startedAtMs": 1790000000000
}
```

The token is generated from at least 32 cryptographically random bytes. The
descriptor is written with a same-directory temporary file and an atomic
replacement. Normal process exit removes it only when its `instanceId` and
`pid` still identify this server.

The descriptor contains a bearer secret. Treat it as private control-plane
state.

## Framing and connection lifetime

- The server accepts only loopback peers.
- Each JSON-RPC request is one UTF-8 JSON object followed by `\n`.
- Frames are limited to 64 KiB.
- JSON-RPC batches, arrays, and non-object requests are rejected.
- A connection starts with exactly one `system.hello` request.
- After a successful hello, the same connection may execute at most one
  business command. The server returns both responses and closes the
  connection.
- A client may send hello and disconnect without issuing a business command.

Example request and response:

```json
{"jsonrpc":"2.0","id":1,"method":"system.hello","params":{"token":"...","instanceId":"...","protocolVersion":1}}
{"jsonrpc":"2.0","id":1,"result":{"protocol":"PGCP/1","protocolVersion":1,"instanceId":"...","pid":12345,"startedAtMs":1790000000000,"capabilities":["assignment.assign.precondition.v1","assignment.unassign.precondition.v1","assignment.unique.v1"]}}
```

The hello token can alternatively be supplied as
`"authorization":"Bearer <token>"`. A business command may repeat the auth
parameters directly or under `params.auth`; when supplied, they must still
match this instance.

## Methods

### `system.hello`

Required authentication parameters:

| Field | Type | Meaning |
| --- | --- | --- |
| `token` or `authorization` | string | Descriptor bearer secret |
| `instanceId` | string | Prevents commands crossing a restarted instance |
| `protocolVersion` | integer | Must be `1` |

Result:

```json
{
  "protocol": "PGCP/1",
  "protocolVersion": 1,
  "instanceId": "...",
  "pid": 12345,
  "startedAtMs": 1790000000000,
  "capabilities": [
    "assignment.assign.precondition.v1",
    "assignment.unassign.precondition.v1",
    "assignment.unique.v1"
  ]
}
```

`capabilities` is an extensible list. Clients must refuse a rebind when
`assignment.assign.precondition.v1` is absent instead of sending an older Gate
fields it may silently ignore.

Clients must require `assignment.unique.v1` before creating, updating, or
batch-allocating account bindings. Gate rejects attempts to share an existing
`entryId` or an identical static proxy-chain fingerprint with another account.
Legacy configurations that already contain duplicate assignments remain
loadable so they can be repaired, but no new sharing is accepted.

### `system.snapshot`

Returns protocol and process identity plus the current runtime status. This is
a read-only command.

### `status.get`

Returns the same status object persisted to `proxy-gate-status.json`:

```json
{
  "updatedAtMs": 1790000000000,
  "poolPath": "C:/path/to/sidecar.yaml",
  "poolRevision": "...",
  "error": null,
  "assignments": [
    {
      "accountId": "muse:account-uuid",
      "entryId": "socks5:7891",
      "fingerprint": "...",
      "label": "fixed · 7891",
      "endpoint": "http://127.0.0.1:19100",
      "upstreamProxyUrl": "socks5://127.0.0.1:7891",
      "allowed": true,
      "bindingValid": true,
      "health": "available",
      "latencyMs": 42,
      "error": null
    }
  ]
}
```

### `pool.inspect`

Loads the configured `sidecar.yaml` and returns:

```json
{
  "sourcePath": "C:/path/to/sidecar.yaml",
  "revision": "...",
  "entries": []
}
```

This command does not wait for health checks.

### `pool.probe`

Optional parameters:

| Field | Type | Meaning |
| --- | --- | --- |
| `entryIds` | string[] | Probe only these entries; omit to probe all |

Result contains `sourcePath`, `revision`, the selected `entries`, and
`health`. Health states are `available`, `handshake_only`, and `unavailable`.

### `pool.setSource`

Parameters:

| Field | Type | Meaning |
| --- | --- | --- |
| `sourcePath` | string | Absolute path to one local sidecar YAML file |

The new source is fully parsed and validated before the configuration is
atomically replaced. Existing assignments remain on their ports but are made
fail-closed until a health refresh verifies them against the new source.

### `assignment.assign`

Parameters:

| Field | Type | Meaning |
| --- | --- | --- |
| `accountId` | string | Stable provider-scoped account ID |
| `entryId` | string | Static proxy-pool entry ID |
| `port` | integer | Optional only for a new account; omitted means allocate |
| `precondition` | object | Optional guarded rebind precondition |

When an account already has an assignment, its existing port is always reused.
For a new account, a candidate listener is bound before configuration is
committed. If configuration persistence fails, the candidate socket is
dropped without changing runtime state.

An assignment mutation is rejected with `PG-BINDING-004` when another account
already uses the same pool entry or the same static proxy-chain fingerprint.
The comparison and write happen under the shared mutation lock. Historical
duplicates are not rejected during configuration load; rebinding one of those
accounts to a distinct entry repairs the relationship.

Guard rebind calls require the `assignment.assign.precondition.v1` capability:

```json
{
  "accountId": "muse:account-uuid",
  "entryId": "http:18082",
  "precondition": {
    "pool": {
      "sourcePath": "C:/proxy-pools/current.yaml",
      "revision": "sha256:..."
    },
    "assignment": {
      "entryId": "http:18081",
      "fingerprint": "sha256:...",
      "port": 19100
    }
  }
}
```

The source path and revision, old assignment entry ID, old fingerprint, and
old port are checked while Gate holds its mutation lock and before any
configuration write. The rebind reuses the old port and replaces the
assignment in one atomic write. A mismatch leaves the old assignment,
runtime listener, and port unchanged.

The listener is added while Gate keeps running. No process restart is needed.
The command performs an immediate health refresh before returning, and the
result reflects that allow/deny decision. If the refresh itself fails, the
assignment remains persisted and fail-closed and the status carries the error.

Result:

```json
{"assignment":{"accountId":"...","entryId":"...","endpoint":"http://127.0.0.1:19100"}}
```

### `assignment.unassign`

Parameters:

| Field | Type | Meaning |
| --- | --- | --- |
| `accountId` | string | Stable provider-scoped account ID |
| `precondition` | object | Optional guarded orphan cleanup |

Without `precondition`, an absent account returns `PG-ENTRY-001`.

Guarded cleanup requires the `assignment.unassign.precondition.v1`
capability:

```json
{
  "accountId": "muse:account-uuid",
  "precondition": {
    "entryId": "http:18081",
    "fingerprint": "sha256:...",
    "port": 19100,
    "endpoint": "http://127.0.0.1:19100",
    "instanceId": "<32 lowercase hexadecimal characters>"
  }
}
```

The control instance ID and all assignment fields are checked before the
configuration mutation. A mismatch returns `PG-BINDING-001` and leaves the
assignment and listener unchanged. If the target is already absent, the
result has `removed: false` and `outcome: already_absent`; this makes a repeated
cleanup idempotent without modifying other assignments.

The command atomically removes the assignment from configuration, removes the
target runtime assignment, increments its generation to close in-flight
connections, and stops only that account's listener. Other account listeners
remain active. A successful removal returns
`{"removed":true,"outcome":"cleaned","status":{...}}`.

### `system.shutdown`

The result response is written and flushed before the Gate shutdown signal is
published. Foreground mode then exits. Tray mode posts a close message to the
tray window, removes the control descriptor, and exits.

## Errors

PGCP/1 uses standard JSON-RPC error envelope fields. The stable application
code is always in `error.data.code`.

| Code | Typical use |
| --- | --- |
| `PG-AUTH-001` | Missing or invalid token; non-loopback peer |
| `PG-PROTO-001` | Malformed JSON/frame, invalid JSON-RPC, bad params/version, unknown method |
| `PG-INSTANCE-001` | Missing or stale `instanceId` |
| `PG-POOL-001` | Pool cannot be read or parsed |
| `PG-POOL-002` | Pool source path or revision changed before a guarded rebind |
| `PG-POOL-003` | Pool source is absent, non-absolute, or not a file |
| `PG-ENTRY-001` | Unknown pool entry or unassigned account |
| `PG-PORT-001` | Port allocation, range, conflict, or listener bind failure |
| `PG-BINDING-001` | Existing assignment entry, fingerprint, or port mismatch |
| `PG-BINDING-002` | Guarded rebind requires an existing assignment |
| `PG-BINDING-003` | A precondition excludes an assignment that already exists |
| `PG-BINDING-004` | Target entry or static proxy-chain fingerprint is already assigned to another account |

Example:

```json
{
  "jsonrpc": "2.0",
  "id": 2,
  "error": {
    "code": -32001,
    "message": "control token is invalid",
    "data": {
      "code": "PG-AUTH-001"
    }
  }
}
```

Standard JSON-RPC codes are used for parse errors (`-32700`), invalid requests
(`-32600`), unknown methods (`-32601`), invalid parameters (`-32602`), and
internal encoding failures (`-32603`).

## Atomicity and concurrency

`pool.setSource`, `assignment.assign`, and `assignment.unassign` share one
Tokio mutex. Configuration mutations are committed with an atomic JSON file
replacement. Periodic sidecar reloads acquire the same mutex so stale health
results cannot overwrite a control mutation.

For a guarded rebind, the client validates the required capability and
instance identity from the hello response on the same connection before it
sends `assignment.assign`. A Gate restart or capability downgrade between a
separate probe and the mutation therefore fails before the business command.

All account endpoints remain fail-closed when the pool is malformed, an entry
disappears, an entry fingerprint changes, or health is not acceptable. There
is no direct-network fallback.
