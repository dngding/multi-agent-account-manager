# 上游 v0.5.0 适配与验收

## 1. 基线

| 项目 | 当前值 |
| --- | --- |
| 上游 | `ldjx7/multi-agent-account-manager` |
| 上游版本 | `v0.5.0` |
| 上游提交 | `567e763` |
| 用户 fork | `dngding/multi-agent-account-manager` |
| 适配分支 | `integration/proxy-gate-v0.5.0` |
| 许可 | Apache-2.0 |
| 主要平台 | Windows x64 |

本分支只修改用户 fork，不向原作者仓库直接推送。

平台策略固定为：Windows 由本 fork 维护 Proxy Gate 适配；Android 直接使用原作者
Release，本 fork 不修改 Android 源码、不构建 APK、不在 fork Release 中发布 Android
资产。上游同步时 Android 文件按作者版本原样接收。

## 2. 架构

Proxy Gate 继续作为独立 sidecar：

- 主程序负责账号、WebView profile、代理字段、revision 基线和用户操作；
- Gate 负责解析 `sidecar.yaml`、健康检测、固定本地端口和静态链；
- 双方通过带 token 校验的 PGCP/1 本机协议通信；
- 账号保存前执行 Gate 绑定和入口预检，失败即回滚；
- 所有代理读取路径 fail-closed，不允许解析错误变成直连。

主程序与 Gate 的配置、进程、备份和 revision 缓存都留在叠号应用数据目录。桌面启动流程不会
修改系统代理、TUN、防火墙、HKCU 自启动或用户现有的 Mihomo / Telegram Panel 配置。

## 3. 已完成功能

- [x] 上游 v0.5.0 的 Dot、Cue 多角色、中英文切换、字体缩放、提示音、额度展示及既有 Provider 能力保留
- [x] 独立 `proxy-gate.exe` 与固定 `127.0.0.1:191xx` 账号入口
- [x] 首次配置向导，自动发现 Gate、配置和代理池
- [x] 多个候选时强制用户选择
- [x] “仅保存配置”和“保存并启动”两种应用方式
- [x] PGCP/1 token 校验、版本和代理池预检
- [x] 无可用入口时 fail-closed
- [x] Gate 和上游 `proxyPoolId` / `proxyPoolNodeId` 模式互斥
- [x] 新账号绑定、预检、落盘和 Cookie 导入的事务回滚
- [x] 周更 revision、入口指纹和静态 `dialer-proxy` 差异摘要
- [x] 受影响账号清单和逐号条件原子重绑
- [x] 重绑使用旧入口、旧指纹、旧端口、旧端点、目标指纹、来源和 revision 作为前置条件
- [x] 重绑响应中断时区分旧绑定、完整目标绑定和未知状态
- [x] 受影响账号重绑后保持弹窗，避免未处理的编辑丢失
- [x] 诊断 Gate、控制面、代理池、绑定、孤立绑定和端口关系
- [x] 更新前备份、校验、跨文件恢复和待恢复计划
- [x] TypeScript、Windows Rust、Proxy Gate、Release 和 NSIS 的 v0.5.0 Windows CI
- [x] Windows Gate 代理上游断线后的 health=unavailable、新连接 503 和旧连接关闭
- [x] 启动、重新聚焦和最长每 6 小时的代理池周更自动巡检与持久提醒
- [x] 上游基线、漂移报告、隔离同步 worktree、本地验证和每周自动检查工具链
- [x] 旧账号批量预检、明确来源/入口选择、逐账号回滚与按 accountId 恢复

## 4. 关键入口

| 功能 | 代码入口 |
| --- | --- |
| Tauri 命令注册 | `src-tauri/src/lib.rs` |
| 账号代理事务和 fail-closed | `src-tauri/src/session_manager.rs` |
| Gate 控制、代理池和周更 | `src-tauri/src/proxy_gate_adapter.rs` |
| 更新备份与恢复 | `src-tauri/src/safe_updater.rs` |
| Dot OAuth 与会话协议 | `src-tauri/src/protocol_dot.rs` |
| 中英文资源 | `src/i18n.ts`、`src/locales/en.ts` |
| 前端向导、诊断和周更操作 | `src/main.ts` |
| 操作说明 | `docs/proxy-gate-operations.md` |

主要命令：

- `get_proxy_gate_setup`
- `probe_proxy_gate_setup`
- `apply_proxy_gate_setup`
- `diagnose_proxy_gate`
- `get_proxy_pool_diff`
- `confirm_proxy_pool_revision`
- `rebind_proxy_gate_account`
- `cleanup_orphan_proxy_gate_binding`
- `plan_proxy_gate_account_migration`
- `execute_proxy_gate_account_migration`
- `get_proxy_gate_account_migration`
- `list_update_backups`
- `verify_update_backup`
- `schedule_update_restore`

## 5. 功能与验收状态

- [x] 旧账号首次迁移到 Gate 时的批量预检报告和分批重绑工具
- [x] 孤立绑定的人工确认、实例/绑定前置条件校验和幂等清理操作
- [x] 更新 manifest 签名和独立更新助手的二进制自动回滚
- [ ] 安装器退出码、首次启动和新版本健康检查的自动化端到端测试
- [ ] 当前分支在隔离 Windows 数据目录中的完整实机验收
- [x] Android 源码与上游 v0.5.0 保持一致，由原作者 Release 独立发布和维护
- [x] fork Release 不构建、不签名、不发布 Android APK
- [ ] 后续上游同步后复核 Android 未被本 fork 修改

## 6. CI 与产物

本地已通过：

- `npm run build`
- `npm run test:proxy-pool-watch`
- `git diff --check`

当前集成分支状态（2026-12-05）：

- 本轮加固功能提交：`c3c7286`；其后的 `upstream-baseline.json` 更新只记录基线元数据。
- 用户 fork 的 GitHub Actions 当前被仓库设置禁用，手动 dispatch 返回 422；
  因此 `c3c7286` 之后的 Rust 单测、Rustfmt、Windows NSIS 和安装器构建尚未取得
  最终 CI 证据。
- 本机没有 Cargo/Rust/MSVC/Windows SDK，不能把前端构建通过替代 Rust 原生编译。
- 最终发布前必须在 GitHub Actions 重新启用后，对最终 HEAD 补跑 Windows CI；
  或安装完整 Rust/MSVC 工具链后在本机补跑。

最近一次可用的 Windows CI（历史基线，只覆盖 `fc3df0e`）：

- 代码提交：`fc3df0e`
- Run ID：`47377916058`
- 地址：<https://github.com/dngding/multi-agent-account-manager/actions/runs/47377916058>
- 状态：成功
- 耗时：11 分 42 秒
- 结果：TypeScript / Vite 构建、代理池巡检测试、Windows Rust 单元测试、
  Proxy Gate 测试与 Release、Tauri Windows NSIS 构建和 artifact 上传全部通过。
- 唯一 annotation：第 9 步 `Check changed Rust formatting (advisory)` 返回 1；
  该步骤不阻断后续 Rust 测试、Gate 构建和安装包构建。

历史 Artifact（对应 `fc3df0e`，不覆盖后续批量迁移、更新助手和本轮加固）：

- 名称：`windows-x64-nsis-acceptance`
- ID：`15863930806`
- 大小：18 MB
- 下载地址：<https://github.com/dngding/multi-agent-account-manager/actions/runs/47377916058/artifacts/15863930806>
- ZIP SHA-256：`f42d7bf3b0ce51ecbfb476d39937bd32880215f4def328534dda602bfee9aa30`

| 文件 | 大小（字节） | SHA-256 |
| --- | ---: | --- |
| `windows-x64-nsis-acceptance.zip` | 18,912,997 | `f42d7bf3b0ce51ecbfb476d39937bd32880215f4def328534dda602bfee9aa30` |
| `proxy-gate.exe` | 2,946,048 | `03d14ef0eae2ce5cf0d562343150ea68b49ec5ea4a02ff6bddb65a148d4eeda3` |
| `multi-agent-account-manager.exe` | 32,565,248 | `7348e5f7957d2f7cc638ffdb0c3fd87511aa197bbc6bad978a0ac65191c53961` |
| `叠号_0.5.0_x64-setup.exe` | 7,075,771 | `6c941020e7ffd3a6512d6c83ce8f99b2bb0c97371c7ebb1b2a2032f634af2818` |

ZIP SHA-256 与 GitHub artifact digest 一致，压缩包内三个文件已重新计算 SHA-256。
验收产物只保存在本地 `acceptance-artifacts/`，不提交到源码仓库。

Gate 代理上游断线验收已使用上表中的 v0.5.0 历史打包产物完成，见
`proxy-gate/docs/windows-acceptance-2026-12-05.md`。验证覆盖初始 200、上游断线后的
新连接 503、已有连接关闭、Gate 保持运行和禁止直连回退。账号管理 UI 向导与事务、
真实机场订阅周更、生产指纹漂移、逐号重绑、重绑响应中断对账、更新备份恢复和登录态
Muse 场景仍需独立实机验收。

## 7. 实机验收矩阵

所有测试使用隔离 `DIEHAO_DATA_DIR`、显式 `PROXY_GATE_CONFIG` 和
`DIEHAO_PROXY_POOL_FILE`，不得读取生产 Cookie、账号、Token 或代理认证信息。

| 场景 | 预期 |
| --- | --- |
| 向导仅保存 | Gate 保持应用前运行状态 |
| 向导保存并启动 | Gate 运行且 PGCP/1 可读 |
| Gate 文件缺失 | 新账号和页面打开被拒绝，无直连回退 |
| 代理池入口全部不可用 | fail-closed 并显示诊断 |
| 新账号 Cookie 导入失败 | Gate 绑定和账号记录均回滚 |
| 周更新增入口 | revision 和新增摘要正确 |
| 周更删除入口 | 受影响账号列出，旧入口不再可用 |
| 静态 `dialer-proxy` 改变 | 入口指纹变化并列入受影响账号 |
| 同一入口健康变化 | 排序变化，不误报绑定漂移 |
| 逐号原子重绑成功 | 新指纹、端口和端点一致，剩余数下降 |
| 重绑响应中断 | 只接受完整旧或完整目标状态，未知则停止 |
| 双代理模式冲突 | 明确错误码，不覆盖账号字段 |
| 更新文件损坏 | SHA-256 校验失败并阻止安装 |
| 跨文件更新中断 | 下次启动完成回滚或恢复 |
| NSIS 安装 | 可安装、启动、生成正确 SHA-256 |

## 8. 上游后续更新流程

1. 运行 `scripts/check-upstream-drift.ps1`，核对上游 tag、Release、提交和高冲突文件；
2. 运行 `scripts/sync-upstream.ps1 -TargetTag latest`，生成补丁和隔离 worktree；
3. 仅在隔离分支中应用适配补丁并解决冲突，禁止直接在原作者 `main` 上提交；
4. 优先处理 `session_manager.rs`、`lib.rs`、`main.ts`、`types.ts`、更新器和 capability；
5. 运行 `scripts/build-adapted-release.ps1 -BuildInstaller` 或 Windows CI；
6. 在隔离数据目录做 Gate、代理池断线和周更重绑验收；
7. 通过后才更新 `upstream-baseline.json`、安装包、操作文档和来源基线。

高冲突文件：

- `src-tauri/src/session_manager.rs`
- `src-tauri/src/lib.rs`
- `src-tauri/src/protocol_dot.rs`
- `src-tauri/src/protocol_cue.rs`
- `src-tauri/src/proxy_gate_adapter.rs`
- `src-tauri/src/safe_updater.rs`
- `src/main.ts`
- `src/i18n.ts`
- `src/locales/en.ts`
- `src/types.ts`
- `src-tauri/capabilities/manager.json`
- `.github/workflows/windows-ci.yml`

## 9. 隔离边界

当前实现能隔离账号会话容器和账号级代理入口，但不能保证平台侧看到完全不同的设备、DNS、
WebRTC 或历史关系。10 多个 Muse 账号若要求更强的风险隔离，应按账号组分到不同 Windows 用户、
虚拟机或独立网络出口，并把 Gate 代理池固定关系作为第一层隔离。

Android 直接使用原作者版本及独立 WebView profile；本 fork 不提供 Android Proxy Gate
适配，也不宣称具备 Windows Proxy Gate 等价能力。
Gate 的本地代理断线 fail-closed 已完成隔离 Windows 环路验收，但这不等同于生产账号关系、
真实机场周更或更新恢复的完整验收。第 7 节其余场景仍应视为“实机验收待完成”。
