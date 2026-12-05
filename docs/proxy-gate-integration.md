# Proxy Gate 接入说明

当前 Windows 版已适配 [ldjx7/multi-agent-account-manager](https://github.com/ldjx7/multi-agent-account-manager)
上游 **v0.5.0**，把代理池解析、静态链校验、健康检测和每账号固定端口拆到独立的
`proxy-gate.exe`。叠号通过稳定的 **PGCP/1** 本机控制协议管理 Gate，并在打开账号前
执行代理预检。代理池内部变化不会污染主程序，后续跟随上游版本时只需维护少量
Tauri 命令、前端入口和控制协议适配。

## 首次配置向导（推荐）

Windows 安装完成后，在叠号左下角打开 **设置 → Proxy Gate 账号网络隔离 → 打开配置向导**：

1. 向导会只读发现以下位置，并显示 Gate 版本、兼容状态、PGCP/1、代理池入口数、
   运行状态和最近检测时间：
   - `%APPDATA%\com.ldjx.accountmanager\proxy-gate.exe`；
   - 当前可执行文件或工作目录向上查找到的 `proxy-gate/target/...` 与
     `proxy-gate/dist/...`；
   - 已保存的代理池来源、`proxy-gate.json` 中的 `poolPath`；
   - Gate 固定参数 `discover` 找到的 `sidecar.yaml`。
2. 多个 Gate 或代理池候选时不会自动猜测，必须明确选择；也可输入
   `sidecar.yaml` 的绝对路径。
3. “检测并排序”使用临时配置执行健康检测，不改正式配置，结果按
   `available → handshake_only → unavailable → 未检测`、同状态延迟升序展示。
4. “仅保存配置”会先验证 PGCP/1 并写入配置，然后恢复 Gate 安装前的运行状态：
   原先运行则继续运行，原先停止则保持停止。“保存并启动”验证成功后保持 Gate
   运行。两者都会把选择的 Gate 原子复制为应用数据目录中的规范
   `proxy-gate.exe`，保留现有 `proxy-gate.json` 的端口范围和账号绑定。
5. 应用前会创建持久化事务目录，记录 Gate、配置和代理池来源的 SHA-256 与长度；
   所有备份和暂存文件同步落盘后才开始替换。进程崩溃或断电后，下次启动会校验
   备份并自动回滚未提交事务，或校准已提交事务的 Gate 运行状态。进程内操作锁与
   Windows named mutex 会阻止同一数据目录的多实例同时安装。

向导只写叠号应用数据目录，不修改系统代理、TUN、防火墙、HKCU 自启动或其他项目的
Mihomo / Telegram Panel 配置。若进程环境中存在 `PROXY_GATE_EXE`、
`PROXY_GATE_CONFIG` 或 `DIEHAO_PROXY_POOL_FILE`，向导会禁止应用并列出覆盖项，
避免出现“显示成功但实际仍使用旧路径”。请关闭叠号、移除覆盖后重试。

## 命令行安装（高级）

先在仓库内的 `proxy-gate` 子项目完成 Windows Release 构建，再在叠号源码目录运行：

```powershell
.\scripts\install-proxy-gate.ps1 -PoolPath "C:\path\to\sidecar.yaml"
```

如果本机只有一个可自动发现的 `sidecar.yaml`，可以省略 `-PoolPath`：

```powershell
.\scripts\install-proxy-gate.ps1
```

也可以显式指定 Gate 可执行文件：

```powershell
.\scripts\install-proxy-gate.ps1 `
  -GateExe "C:\path\to\proxy-gate.exe" `
  -PoolPath "C:\path\to\sidecar.yaml"
```

脚本会把程序复制到：

```text
%APPDATA%\com.ldjx.accountmanager\proxy-gate.exe
```

并创建同目录下的 `proxy-gate.json`。如果设置了 `DIEHAO_DATA_DIR`，叠号运行时的
数据目录也会随之改变；此时可改用环境变量显式指定：

```powershell
$env:PROXY_GATE_EXE = "C:\path\to\proxy-gate.exe"
$env:PROXY_GATE_CONFIG = "C:\path\to\proxy-gate.json"
```

## 在叠号中使用

新增账号：

1. 点击“新增账号”；Windows 版默认展开 Proxy Gate 选择器。
2. 点击“检测并排序”，等待自动健康检测完成。
3. 列表会按 `available`、`handshake_only`、`unavailable`、未检测排序，
   同一状态内按延迟排序。
4. 选择入口并点击“绑定并打开”。
5. 后端生成账号 UUID 后先执行 Gate 绑定和预检，再原子写入账号和固定本地端点，
   最后才打开 WebView2。
6. 绑定、预检、账号保存或 Cookie 导入任一步失败都会撤销绑定并回滚新账号；
   不会留下可直连打开的账号。页面打开失败时保留已经绑定 Gate 的安全账号，供稍后重试。

已有账号：

1. 打开账号的“修改代理”。
2. 选择 **Proxy Gate** 并点击“检测并排序”。
3. 选择固定入口并保存；之后打开账号时仍会重新预检。
4. Gate 不可用、上游断线或指纹变化都会阻断，不会直连回退。
5. Proxy Gate、上游“路由器代理池”和手动代理是三选一模式。启用 Gate 时会清空
   `proxy_pool_id` / `proxy_pool_node_id`；退出 Gate 后才可重新选择上游代理池或填写
   手动代理。若旧数据同时包含 Gate 本地端点和池 ID，打开账号会直接报冲突，不会
   静默绕过 Gate。

只读诊断：

1. 在账号代理区域点击“诊断 Proxy Gate”。
2. 诊断会检查 Gate 程序、配置、PGCP/1 控制面、代理池、入口、账号绑定、
   孤立绑定、端口范围、端口冲突和代理池 revision 差异。
3. 诊断不会修改 Gate、代理池或账号绑定；它会更新
   `%APPDATA%\com.ldjx.accountmanager\proxy-pool-revision.json` 中的最近成功观察，
   避免下一次检查失败时丢失上次可见状态。
4. 孤立绑定只报告，启动和普通诊断都不会自动解除。Gate 运行时，用户可以逐条点击
   “清理孤立绑定”并在系统确认框中再次确认；命令只接受已不在账号库的 `accountId`，
   并把诊断时的 Gate instance、`entryId`、fingerprint、port 和 endpoint 作为原子前置条件。
   任一项变化都会返回 stale 错误且不写入；删除成功只关闭该孤立 listener，其他绑定保留。
   再次提交同一目标会返回 `already_absent`，不会把正常缺失当成清理成功。

更新前备份：

1. Windows 更新弹窗会读取
   `%APPDATA%\com.ldjx.accountmanager\update-backups\pre-update-*`，并校验清单和 SHA-256。
2. 点击“安排恢复并退出”后，叠号记录 Gate 原先是否运行，停止 Proxy Gate，再写入待恢复计划并自动退出。
3. 下次启动时，恢复发生在 SessionManager 初始化之前。所有新文件先暂存并复验，
   当前文件另存快照，随后逐文件原子替换；中途失败会按相反顺序回滚。
4. 文件恢复后按计划还原 Gate 运行状态。只有 Gate 状态也处理成功才删除待恢复计划；失败时
   阻断应用启动并保留计划、恢复结果和事务现场，便于重试和人工排查。
5. 恢复范围包括账号索引、Gate 配置、代理池来源、代理池周更基线、站点适配和
   Gate 程序。控制 token、Gate 状态文件和 WebView2 profile 不恢复。

账号 ID 使用 `providerId:uuid`，因此 Muse 和其他服务的同名 UUID 不会串绑。
新增账号界面可以预先选择入口，但真正的 Gate 绑定在 UUID 生成后、账号落盘和页面
打开之前完成。因此界面上的“预选”不会向 Gate 预留临时账号，也不需要修改
PGCP/1 或在 `accounts.json` 中新增字段。

## 本机控制协议 PGCP/1

`proxy-gate.exe run` 与 Windows 托盘模式都会启动同一套 PGCP/1 控制服务：

- 控制面只监听 `127.0.0.1`，端口随机分配。
- 启动后在同目录原子写入 `proxy-gate-control.json`，内含 protocol 版本、动态端口、
  一次性实例 ID 和随机 bearer token。
- 每次连接先执行 `system.hello`，再执行至多一个业务命令。
- 绑定、解绑、代理池切换、状态读取和健康检测均通过该协议完成。
- 托盘版与叠号可以同时运行；叠号会复用已运行实例，不会另起重复 Gate。

协议、方法、错误码和并发语义见
[`proxy-gate/docs/control-protocol-v1.md`](../proxy-gate/docs/control-protocol-v1.md)。

## 每周代理池更新

Gate 按 `healthIntervalSeconds` 热重载 `sidecar.yaml`：

- 新入口会出现在下一次刷新/健康检测结果中。
- 已绑定入口的节点定义或任意静态 `dialer-proxy` 跳发生变化时，指纹漂移，
  该账号端点返回 HTTP 503，已有隧道立即关闭。
- 用户重新选择同一入口并确认后，新指纹才会写入绑定。
- 删除入口同样会被阻断。
- 从叠号切换代理由 Gate 热更新，不需要重启代理池或 Gate 进程。

叠号会在启动、窗口重新获得焦点以及最长每 6 小时检查一次代理池 revision。
周更摘要按入口 ID 对比已确认基线，显示：

- 新增、删除和保持相同 ID 但 fingerprint、端点或名称变化的入口。
- 当前 Gate assignment 中受删除或指纹漂移影响的账号。
- 当前 revision、已确认 revision、最近成功观察时间和确认时间。
- 代理池来源路径变化。切换来源后不会跨文件按入口 ID 误比较。

第一次使用需在账号代理诊断区域点击“建立周更基线”；之后只有没有受影响账号时，
才能把当前 revision“记录为已核对”。删除或 fingerprint 漂移的账号仍须在各自账号
代理设置中明确重新选择入口，摘要确认不会批量改绑，也不会把账号随机切换到新入口。

受影响账号会直接显示为可点击入口。账号弹窗不会自动选中第一个新入口；用户选择后，
叠号通过 `assignment.assign.precondition.v1` 能力协商发起原子重绑。Gate 在同一
mutation lock 内校验当前代理池来源、revision、旧 assignment 的
`entryId + fingerprint + port`，成功后复用原本地固定端口并一次性替换绑定。
能力与 instance 会在实际 mutation 的同一条控制连接中再次校验；旧 Gate 缺少
该能力时叠号拒绝重绑，不会发送可能被静默忽略的前置字段。

重绑成功后，弹窗继续显示剩余受影响账号并刷新 Gate 快照、账号快照、周更 diff 和诊断；
只有受影响账号清零后才允许“记录为已核对”。如果 Gate 已提交但响应中断，客户端会
重新读取快照：目标绑定已生效则按成功处理，仍是旧绑定才报告失败，第三种状态要求人工诊断。

如果 `accounts.json` 仍指向 Gate 本地端点，但 Gate 快照已经没有对应 assignment，
账号保持 fail-closed。用户必须在弹窗中明确选择入口后重建绑定；重建可能分配新端口，
叠号只在明确操作时更新账号端点，不会静默直连。

检查失败、代理池为空或 revision 文件损坏时，不会覆盖上一次成功观察和确认基线。
这是故意设计的 fail-closed 行为，避免每周更新后静默把账号切到未经确认的新链路。

## 托盘与叠号共存

`proxy-gate.exe tray` 适合不打开叠号时保持代理入口运行；HKCU 自启动也是
显式开启。叠号启动时若发现托盘实例的 PGCP/1 控制面仍有效，会直接复用它。

绑定账号、解除绑定和切换代理池会通过控制协议在运行中的 Gate 内原子完成：

- 新账号 listener 在配置提交后立即加入，不需要重启进程。
- 解绑只关闭目标账号 listener 和该账号的现有连接，其他账号继续工作。
- 代理池来源变化会让现有 assignment 暂时 fail-closed，健康刷新确认后才恢复。
- 叠号不会在正常路径通过 CLI 修改正在运行的配置文件。

如控制协议不可用，叠号不会静默退回 CLI 改写配置。只读展示可以回退到状态文件，
写操作则明确报错，以免出现两个配置写入者。

## 隔离边界

当前实现提供：

- 账号到固定本地代理端口的绑定。
- 代理链指纹和 revision 追踪。
- 上游不可用时的拒绝直连。
- 各账号独立 WebView2 数据目录。
- 代理漂移时关闭已有连接并阻断重开。
- Windows 托盘和叠号并行运行时，通过带 token/instance 校验的本机控制协议协调写入。

它不证明两个入口拥有不同的公网出口，也不等价于独立虚拟机、独立设备或系统级
沙箱。Android 在系统 WebView 支持 `PROXY_OVERRIDE` 时，会把当前账号的代理规则
应用到应用内 WebView，并且只在代理确认生效后加载或恢复页面；能力缺失、代理格式
错误或覆盖失败都会 emit session failed、清空页面并关闭会话。Android 仍使用单进程
WebView 代理覆盖，不能像 Windows Gate 一样为每个账号维护独立固定端口、持续健康
检查、断线关闭旧隧道或提供系统级拒绝直连，因此只属于条件式网络绑定。Android 实机
对 `PROXY_OVERRIDE + MULTI_PROFILE` 的组合仍需独立验收；需要已验证的完整链路隔离
时使用 Windows 版。
