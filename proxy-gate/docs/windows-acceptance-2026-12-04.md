# Windows acceptance - 2026-12-04

## Scope

This acceptance runs the CI-built Windows x86-64 `proxy-gate.exe` from artifact
`windows-x64-nsis-acceptance` against a deterministic local SOCKS5 upstream.
It validates runtime behavior after the upstream disappears. It does not use a
production airport subscription, a logged-in Muse account, or production
credentials.

## Command

```powershell
.\proxy-gate\scripts\smoke_disconnect.ps1 `
  -Exe ".\acceptance-artifacts\windows-x64-nsis-acceptance\proxy-gate\target\x86_64-pc-windows-msvc\release\proxy-gate.exe"
```

## Result

```text
PASS initial=200 disconnect=503 active_connection=closed gate=running pgcp=1 no_direct_fallback=true
```

Verified behavior:

1. Proxy Gate started and published a PGCP/1 `tcp-jsonl` descriptor.
2. The initial assignment was `allowed=true` with health `available`.
3. An HTTP CONNECT request reached the synthetic SOCKS5 upstream with HTTP
   200, and a `ping`/`pong` payload round trip succeeded.
4. A second tunnel was left open while the synthetic upstream was stopped.
5. The health refresh changed the assignment to `allowed=false`, health
   `unavailable`, with the expected proxy connection error.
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

The test used only loopback ports `37982` and `19100`, plus a dynamic loopback
PGCP control port. It did not modify the system proxy, TUN, firewall, HKCU
autostart, or another project's Mihomo configuration. It did not read account
cookies, Muse tokens, or production proxy credentials.

The test machine did not expose the documented Sunflower service or `gvinput`
processes during verification; the acceptance script did not stop or modify
any such service.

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
proxy-gate.exe
size:   2,946,048 bytes
sha256: 26c6e02c6269d7cce68126d53d606539594e3a05341445ef2f19cbcdb3f27a5d
```