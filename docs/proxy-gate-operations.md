# Proxy Gate 操作手册

本文适用于 `integration/proxy-gate-v0.5.0` 分支的 Windows 桌面版。上游基线为
[ldjx7/multi-agent-account-manager](https://github.com/ldjx7/multi-agent-account-manager)
`v0.5.0`（`567e763`）。Proxy Gate 是可选组件；Android、iOS 和 macOS 不具备等价的
按账号本地代理入口隔离能力。

## 1. 能力边界与旧账号批量迁移

设置 → Proxy Gate 本地隔离网关 → **批量迁移**。

1. 明确选择一个当前已生效的 `sidecar.yaml` 来源。代理池来源不会自动选择；首选入口默认选健康且未被其他账号占用的入口，也可手动改选。
2. 点击 **生成预检报告**。报告逐账号列出 `unassigned`、`manual`、`pool` 候选，以及已有 Gate 绑定、缺失/孤立绑定、模式冲突等不可迁移原因。已有 Gate 或孤立绑定的账号不会在本次计划中自动改绑，避免复用未知出口。
3. 计划会先锁定首选空闲入口，再为其余账号分配不同的 `entryId` 和静态代理链 fingerprint。候选不足的账号会明确列入不可迁移列表，不会静默共用入口。
4. 点击 **执行全部可迁移账号**。每个账号按 Gate 绑定、入口 fingerprint/revision 校验、账号预检、原子保存和失败回滚处理；单个账号失败不会中止其他账号。
5. 迁移状态保存在应用数据目录的 `proxy-gate-batch-migration.json`。重新打开工具可读取最近计划，并按稳定 `accountId` 只重试失败账号。

同一应用数据目录的批量任务使用跨进程锁；更新安装和更新恢复在迁移运行期间也会拒绝执行，避免账号、Gate 配置和迁移报告跨事务回退。若结果出现 `RECONCILE_REQUIRED`，说明补偿解除绑定失败，应重新诊断并生成新计划，不得直接手改 Gate 配置。

工具只迁移账号代理设置，不读取 Cookie/token，不修改系统代理、TUN、防火墙或注册表。代理池周更基线始终需要人工确认；受影响账号清空前不会自动确认。

Proxy Gate 为每个账号分配独立的本地 HTTP 入口，例如
`http://127.0.0.1:19123`。入口背后对应代理池中的固定上游节点或静态
`dialer-proxy` 链。

这套隔离覆盖：

- 账号 WebView profile 和 Cookie 存储；
- 每个账号使用的本地代理入口；
- Gate 启动、代理池加载、入口预检和失败关闭；
- 周更后入口增删、指纹漂移和受影响账号识别；
- 代理池 revision 基线和逐号原子重绑。

这套隔离不覆盖：

- Windows 系统代理、TUN、DNS 或 WebRTC 强制；
- 浏览器设备指纹、Canvas、WebGL、时区和语言的一致性；
- 同一设备上的账号历史关系隔离；
- 虚拟机、独立公网出口或蜂窝网络级别的网络隔离。

需要更强隔离时，应按“账号组”拆到不同的 Windows 用户、虚拟机或独立网络环境。

## 2. 首次配置

1. 安装叠号，并准备好 Windows 版 `proxy-gate.exe`、`proxy-gate.json` 和
   `sidecar.yaml` 代理池。
2. 打开 **设置 → Proxy Gate 账号网络隔离 → 打开配置向导**。
3. 向导只读发现 Gate、配置和代理池候选。存在多个候选时，必须明确选择，不会自动猜测。
4. 点击 **检测并排序**。健康检测使用临时配置，不修改正式绑定；结果按可用性、握手状态、
   不可用状态和延迟排序。
5. 选择 **仅保存配置** 或 **保存并启动**：
   - 仅保存：应用成功后恢复 Gate 原有运行状态；
   - 保存并启动：应用成功后保持 Gate 运行。
6. 确认向导显示 PGCP/1 兼容、代理池 revision、入口数量和检测时间。

向导只写叠号应用数据目录，不修改系统代理、TUN、防火墙或其他项目的 Mihomo 配置。
如果存在 `PROXY_GATE_EXE`、`PROXY_GATE_CONFIG` 或
`DIEHAO_PROXY_POOL_FILE` 环境变量覆盖，向导会拒绝应用并列出冲突项。

### 命令行安装

高级用户可在源码目录运行：

```powershell
.\scripts\install-proxy-gate.ps1 `
  -GateExe "C:\path\to\proxy-gate.exe" `
  -PoolPath "C:\path\to\sidecar.yaml"
```

仅有唯一可发现的代理池时可省略 `-PoolPath`。脚本和设备日志不得包含 Cookie、Token、
邮箱密码或代理认证信息。

## 3. 三种代理模式

| 模式 | 使用字段 | 适用场景 |
| --- | --- | --- |
| Proxy Gate | `proxyUrl=http://127.0.0.1:191xx` | 每个账号需要固定本地入口和周更重绑 |
| 上游订阅代理池 | `proxyPoolId` / `proxyPoolNodeId` | 直接使用上游内置代理池 |
| 手动代理 | `proxyUrl=http://` 或 `socks5://` | 验证、临时或外部控制 |

Gate 与上游订阅代理池互斥。启用 Gate 时会清空
`proxyPoolId` / `proxyPoolNodeId`；退出 Gate 后才可重新选择订阅池或手动代理。
冲突分别由 `ACCOUNT_PROXY_MODE_CONFLICT` 和
`ACCOUNT_PROXY_POOL_UNAVAILABLE` 拒绝。

## 4. 新增和编辑账号

### 新增账号

1. 在新增账号弹窗展开 Proxy Gate，点击 **检测并排序**。
2. 从现有代理池选择一个入口。入口按健康、是否已被其他账号占用、同链重复数和延迟排序；已被其他账号占用的入口会禁用，全部候选都被占用时不会静默选择首项。
3. 保存时依次执行 Gate 绑定、入口预检、账号落盘、页面配置和可选 Cookie 导入。
4. 任一步失败都会回滚 Gate 绑定和账号记录。不会把代理解析失败静默降级为直连。

### 编辑已绑定账号

如果 Gate 快照仍显示原绑定有效，可直接修改备注、时区和轻量单聊设置。

如果绑定已失效、入口指纹漂移或周更摘要把账号列为受影响账号，保存时会调用条件原子重绑。
请求会携带旧入口、旧指纹、旧端口、旧端点、目标指纹、代理池来源和 revision。以下任一条件
变化都会拒绝操作并要求刷新：

- 账号当前端点已变化；
- 代理池来源或 revision 已变化；
- Gate 中不再存在旧绑定；
- Gate 提交结果无法与旧绑定或完整目标绑定对上。

受影响账号重绑成功后弹窗保持打开，方便继续核对剩余账号。摘要归零后点击
**记录为已核对**，将当前 revision 设置为新基线。

## 5. 代理池周日更新

叠号在启动、窗口重新获得焦点和最长每 6 小时一次检查中比较代理池：

1. 计算 `sidecar.yaml` 的 revision 和入口指纹；
2. 显示新增、删除、代理 URL 变化、静态 `dialer-proxy` 变化和指纹漂移；
3. 把绑定受影响入口的账号列为一个 `provider:uuid` 清单；
4. 由用户逐号重新检测、确认目标入口并原子重绑；
5. 全部处理后再确认新 revision 基线。

比较和基线只写叠号应用数据目录，不修改账号绑定。入口被删除、静态链变化或上游断线时
Gate fail-closed，账号页面保持不可打开，不回退直连。

同一入口因健康状态或延迟变化导致的排序变化不会被视为账号绑定漂移。

自动巡检只在已经存在 Proxy Gate 账号时启用：

- 应用启动并完成首屏渲染后检查一次；
- 窗口重新聚焦、恢复可见或网络恢复时检查，最短间隔 60 秒；
- 应用持续运行时最长每 6 小时检查一次。

检测到新增、删除、来源变化、入口指纹漂移、受影响账号或代理池读取失败时，主界面显示
持久提醒。提醒可直接打开首个受影响账号；关闭提醒只作用于当前 revision/差异，下一次
内容变化后会再次出现。

## 6. 诊断

账号代理区域提供 **运行诊断**，检查：

- Gate 可执行文件、配置和 PGCP/1；
- 控制面是否可达；
- 代理池文件、revision、入口数和可用入口数；
- 周更摘要和受影响账号；
- 账号本地端点与 Gate 绑定的关系；
- 孤立绑定、缺失绑定和 `19100-19199` 端口问题。

诊断不触发完整测速，也不自动修改绑定。孤立绑定列表只在 Gate 控制面可用时开放逐条清理：

1. 点击“诊断 Proxy Gate”，确认目标 `accountId` 已不在账号库。
2. 点击该行的“清理孤立绑定”，阅读并确认只解除此账号的提示。
3. 叠号提交诊断时的 Gate instance、入口、fingerprint、端口和端点。Gate 在同一 mutation
   lock 内比对，任一状态变化都会拒绝，且不修改其他 assignment。
4. 清理成功后界面自动重跑诊断；重复提交会显示“已不存在”，不会再次写配置。

常见错误码：

| 错误码 | 处理 |
| --- | --- |
| `PROXY_GATE_BINDING_EXISTS` | 刷新账号，改用条件原子重绑 |
| `PROXY_GATE_REBIND_PRECONDITION_MISSING` | 重新检测，补齐旧绑定和目标入口 |
| `PROXY_GATE_ACCOUNT_ENDPOINT_CHANGED` | 账号端点已变化，刷新后重新诊断 |
| `PROXY_GATE_REBIND_RECONCILE_PENDING` | Gate 已提交但快照未同步，停止重试并重新诊断 |
| `PROXY_GATE_REBIND_RECONCILE_UNKNOWN` | 绑定既不是完整旧状态也不是完整新状态，人工核对 |
| `PROXY_GATE_ORPHAN_STALE` | Gate 实例或目标绑定已变化，重新诊断后再确认 |
| `PROXY_GATE_ORPHAN_ACCOUNT_EXISTS` | accountId 已重新出现在账号库，拒绝清理并刷新账号 |
| `PROXY_GATE_ORPHAN_CONFIRMATION_REQUIRED` | 未收到明确确认，拒绝写入 |
| `ACCOUNT_PROXY_MODE_CONFLICT` | 清除代理池字段或退出 Gate，保留一种模式 |
| `ACCOUNT_PROXY_POOL_UNAVAILABLE` | 重新同步或选择可用代理池 |

## 7. 更新、备份与恢复

Windows 安装适配版更新前会校验 SHA-256，并备份：

- 当前程序和账号索引；
- `proxy-gate.exe`、`proxy-gate.json` 和绑定；
- 代理池来源路径和 revision 基线；
- 尚未完成的跨文件更新事务。

可在界面中列出和校验备份。若检测到待恢复计划，下一次更新会先完成恢复。该流程保护配置与
程序文件，不替代 Windows 系统还原点，也不会自动回滚 Gate 上游代理的可达性。

## 8. 故障排查

1. **找不到可用代理**：确认周更已完成、`sidecar.yaml` 非空，再运行向导健康检测。
2. **账号页面打不开**：检查 Gate 进程、代理池文件、入口健康和诊断错误。失败关闭是预期行为。
3. **周更后大量账号受影响**：先确认基线，再逐号重绑；不要在摘要变化时批量强写数据库。
4. **切换代理模式报冲突**：Gate 与上游代理池只能保留一种，手动代理也不能与订阅池节点并存。
5. **重启后端口被占用**：检查诊断中的端口关系，停止占用进程或重新应用向导；不要修改生产
   `proxy-gate.json` 的端口范围。

## 9. 验收清单

使用隔离数据目录，禁止直接读取生产 Cookie、账号或代理认证信息：

```powershell
$env:DIEHAO_DATA_DIR = "C:\temp\diehao-acceptance"
$env:PROXY_GATE_CONFIG = "C:\temp\proxy-gate-acceptance.json"
$env:DIEHAO_PROXY_POOL_FILE = "C:\temp\sidecar-acceptance.yaml"
```

- 向导的仅保存和保存并启动行为正确；
- 新增账号任一阶段失败都不会留下直连账号；
- Gate、代理池或静态链断线时页面 fail-closed；
- 周更新增、删除和指纹漂移生成正确摘要；
- 启动后自动出现周更提醒，同一 revision 关闭后不再重复；
- 60 秒内重复聚焦不会重复请求，超过间隔后恢复检查；
- 提醒中的入口按钮能打开受影响账号并继续原子重绑；
- 受影响账号逐号重绑，成功后剩余数下降；
- 孤立绑定必须明确确认后逐条清理，changed instance/entry/fingerprint/port/endpoint 均拒绝；
- 重复清理返回 `already_absent`，其他 assignment 和 listener 保持；
- Gate 已提交但响应中断时能识别目标、旧绑定和未知状态；
- 更新备份、跨文件恢复、待恢复计划阻断均正常；
- NSIS 安装包能安装、启动并通过 SHA-256 校验。
2026-12-04 已使用 CI 产物在隔离 Windows 环路完成 Gate 上游断线验收：停止合成 SOCKS5
上游后，健康状态变为 `unavailable`，新 CONNECT 返回 503，旧隧道关闭，Gate 保持运行且
没有直连回退。详见
[`proxy-gate/docs/windows-acceptance-2026-12-04.md`](../proxy-gate/docs/windows-acceptance-2026-12-04.md)。
账号管理 UI、真实机场订阅周更、生产指纹漂移重绑、中断对账和更新恢复仍需独立实机验收。
