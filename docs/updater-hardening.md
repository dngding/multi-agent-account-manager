# Windows 更新安全加固

## 已实现的防线

1. `latest.json` 使用 Ed25519 签名信封。应用只解析签名载荷，签名缺失、公钥缺失、签名错误或载荷篡改都会拒绝自动更新。
2. Windows 下载必须带有效 SHA-256。下载完成后再做一次完整文件校验。
3. 安装前生成更新前备份，备份包含主程序、账号索引、批量迁移状态、Proxy Gate 配置与数据目录内的 Gate 程序。外部 `PROXY_GATE_EXE` 只记录，不自动回滚。
4. 安装器不再由主进程直接启动。应用把自身复制为临时独立助手，助手等待主进程退出，停止仍在运行的 Proxy Gate，然后以 `/P /UPDATE` 运行 NSIS。助手不传 `/R`，避免安装器和 helper 同时启动两个新版实例。
5. 助手等待安装器真实退出码。非零退出码、超时或首次启动失败都会进入回滚。
6. 新版本启动完成后写入进程号、版本和 Gate 恢复结果。版本不匹配、进程提前退出或超时均视为体检失败。报告匹配后还会观察 750 ms 稳定窗口，避免“写出报告后立即崩溃”被误判为成功。
7. 回滚先恢复备份中的账号与 Gate 数据文件，再原子恢复旧主程序；成功后可重新启动旧版本并再次体检。

## 发布签名

发布工作流需要两个仓库 Secret：

| Secret | 内容 |
| --- | --- |
| `MAAM_UPDATE_PUBLIC_KEY` | Ed25519 公钥原始 32 字节的 Base64；构建时通过 `option_env!` 编译进应用 |
| `MAAM_UPDATE_SIGNING_KEY` | Ed25519 私钥 PKCS#8 PEM 的 Base64；仅发布任务读取 |

发布任务会拒绝任一缺失的 Secret，并验证私钥导出的公钥与
`MAAM_UPDATE_PUBLIC_KEY` 一致；生成 `latest.json` 后再次执行独立验签。

`latest.json` 格式：

```json
{
  "schemaVersion": 2,
  "signed": "<compact manifest JSON bytes, Base64>",
  "signature": "<Ed25519 signature over decoded signed bytes, Base64>"
}
```

签名载荷仍包含版本、说明、平台 URL、文件名、大小和每个包的 SHA-256。工作流先生成紧凑 JSON，再由 `openssl pkeyutl -rawin` 签名。公钥为空或签发时私钥缺失都会使发布失败或被客户端拒绝，不能静默降级到无签名安装。

## 独立助手状态机

```text
等待叠号退出
  -> 停止 Proxy Gate
  -> 运行 NSIS 并等待退出码
  -> 启动目标版本
  -> 检查版本/进程号/启动完成标记
  -> 成功：结束
  -> 安装失败、超时、启动失败或版本不符：
       恢复备份数据 -> 原子恢复旧主程序 -> 启动旧版本 -> 再次体检
```

助手本身来自当前主程序的临时副本，因此安装器覆盖正式安装目录时不会被一起替换。所有子进程使用绝对路径和参数数组，不拼接 shell 命令；后台助手使用 `CREATE_NO_WINDOW`。

## 本机验证

本轮只做静态和单元级验证，不运行真实安装器，不写生产账号、系统代理、防火墙或 TUN。

```powershell
npm run build
cargo fmt --check --manifest-path src-tauri/Cargo.toml
cargo test --manifest-path src-tauri/Cargo.toml safe_updater
cargo test --manifest-path src-tauri/Cargo.toml updater
cargo check --manifest-path src-tauri/Cargo.toml
```

是否真正完成 Windows UAC、NSIS 覆盖、WebView2 首次启动与旧版本自动重启，仍需隔离 `DIEHAO_DATA_DIR` 和专用测试安装目录的实机验收。
