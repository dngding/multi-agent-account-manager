# Windows acceptance - 2026-12-05

## Scope

This acceptance runs the CI-built Windows x86-64 `proxy-gate.exe` from the
v0.5.0 artifact `windows-x64-nsis-acceptance` against a deterministic local
SOCKS5 upstream. It validates runtime behavior after the upstream disappears.
It does not use a production airport subscription, a logged-in Muse account,
or production credentials.

## Command

```powershell
.\proxy-gate\scripts\smoke_disconnect.ps1 `
  -Exe ".\acceptance-artifacts\windows-x64-nsis-acceptance-fc3df0e\proxy-gate\target\x86_64-pc-windows-msvc\release\proxy-gate.exe" `
  -MockPort 37983 `
  -GatePort 19101
```

The script now writes the requested `GatePort` into both `portStart` and
`portEnd`. This ensures a custom test port is the port actually allocated to
the generated assignment instead of relying on the default `19100` range.

## Result

```text
PASS initial=200 disconnect=503 active_connection=closed gate=running pgcp=1 no_direct_fallback=true
```

Verified behavior:

1. Proxy Gate started and published a PGCP/1 `tcp-jsonl` descriptor.
2. The initial assignment was `allowed=true` with health `available` and was
   bound to `127.0.0.1:19101`.
3. An HTTP CONNECT request reached the synthetic SOCKS5 upstream with HTTP
   200, and a `ping`/`pong` payload round trip succeeded.
4. A second tunnel was left open while the synthetic upstream was stopped.
5. The health refresh changed the assignment to `allowed=false` and health
   `unavailable`.
6. A new CONNECT request received HTTP 503.
7. The previously open tunnel was closed.
8. Proxy Gate remained running after the upstream disappeared.
9. Cleanup stopped both test processes and removed the temporary PGCP control
   descriptor containing its bearer token.

Final persisted evidence in the ignored acceptance directory:

```text
assignment.allowed: false
assignment.health:  unavailable
assignment.error:   代理握手失败：代理服务器当前无法连接
gate processes:      0
mock processes:      0
control descriptor:  absent
```

## Safety boundary

The test used only loopback ports `37983` and `19101`, plus a dynamic loopback
PGCP control port. It did not modify the system proxy, TUN, firewall, HKCU
autostart, or another project's Mihomo configuration. It did not read account
cookies, Muse tokens, or production proxy credentials.

The acceptance script did not stop or modify Sunflower, `GameViewerService`,
`gvinput`, or `gvinputmf`.

## Remaining environment-dependent acceptance

The following still require a separate, explicitly scoped acceptance run:

- the account-manager UI wizard and account transaction flow;
- the automatic weekly pool toast, dismissal identity, and focus throttle in the
  packaged Windows UI;
- a real airport subscription and its weekly Sunday update;
- per-account rebind after production fingerprint drift;
- interrupted rebind reconciliation;
- update backup and cross-file restore;
- a logged-in production Muse session.

## Artifact

```text
source commit: fc3df0e
workflow run:  47377916058
artifact id:   15863930806

proxy-gate.exe
size:          2,946,048 bytes
sha256:        03d14ef0eae2ce5cf0d562343150ea68b49ec5ea4a02ff6bddb65a148d4eeda3
```
