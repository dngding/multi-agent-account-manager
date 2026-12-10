# Upstream v0.6.2 adaptation

## Baseline

- Upstream repository: `ldjx7/multi-agent-account-manager`
- Upstream tag: `v0.6.2`
- Upstream commit: `98695458e64e3d3cc73b8e2739f8d510c1cd836f`
- Adaptation branch: `integration/proxy-gate-v0.6.2`
- Platform policy: Windows uses the Proxy Gate adaptation; Android uses the upstream implementation.

## Merge policy

This adaptation keeps the v0.6.2 upstream architecture as the base. New upstream behavior is retained for dynamic proxy rotation, HTTPS proxies, IPv6 policy, mobile sing-box, cloud sync, custom proxy-pool ordering, and group chat fixes.

Proxy Gate is integrated at the account-routing boundary:

- A Gate account stores its loopback endpoint in `proxy_url`.
- Gate accounts must not also set `proxy_pool_id`, `proxy_pool_node_id`, or relay chaining.
- A Gate entry is exclusive to one account. Assignment failure, preflight failure, store-write failure, and account-creation rollback release the assignment.
- Existing subscription pools and the upstream `{session}` / `{rand}` dynamic rotation path remain available outside Gate mode.
- Android builds do not include Gate UI or Gate account routing.

## Preserved fork features

- PGCP/1 control-plane integration and bounded retries.
- Full-pool health probing with available entries sorted ahead of degraded entries.
- Proxy Gate setup wizard, manual health probe, weekly revision diagnostics, and pool-diff confirmation.
- Add-account and existing-account Gate selection with explicit entry-conflict prevention.
- Batch migration, orphan-binding cleanup, and account-level unassign.
- Static `dialer-proxy` chaining in the independent Gate service.
- Signed updater hardening, update backup verification, and startup restore.

## Verification

Required before installing over the production v0.5.0 build:

1. `npm run build`
2. `npm run test:proxy-pool-watch`
3. Windows Rust unit tests
4. Proxy Gate workspace tests
5. Windows NSIS build
6. Proxy Gate disconnect and recovery acceptance on Windows

The installed v0.5.0 application remains the production fallback until all checks pass.

## CI acceptance

- Windows validation run `48500645477` completed successfully on 2026-12-10.
- Verified commit: `69f52ae8bec0dcb9dc6690a92e62ccb0f03da75e`.
- Artifact: `windows-x64-nsis-acceptance`.
- Artifact ZIP SHA-256: `b91093363bd608900221f21d4891ae27d9c80bb2fcfd7426ec68aa800ff15f09`.
- Installer SHA-256: `bd100c650165a7ec8698940be2209ce068f011660c4fca42d60310038224bb4b`.
- Gate executable SHA-256: `3597f42e7bef7bec87d079da2d82f4176571459648699db7e64d1431f1e17d16`.
