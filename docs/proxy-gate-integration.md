# Proxy Gate 接入说明

当前 Windows 版已适配 [ldjx7/multi-agent-account-manager](https://github.com/ldjx7/multi-agent-account-manager)
上游 **v0.2.4**，把代理池解析、静态链校验、健康检测和每账号固定端口拆到独立的
`proxy-gate.exe`。叠号通过稳定的 **PGCP/1** 本机控制协议管理 Gate，并在打开账号前
执行代理预检。代理池内部变化不会污染主程序，后续跟随上游版本时只需维护少量
Tauri 命令、前端入口和控制协议适配。

## 安装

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
沙箱。Android 的系统 WebView 不支持 WebView2 的按账号代理参数，因此 Android
版本没有这套“网络入口 + 账号 + Windows WebView2 数据目录”的联动隔离；它只保留
Android 自身的独立 WebView profile 会话隔离。需要代理链路与账号绑定同时隔离时，
当前应使用 Windows 版。
