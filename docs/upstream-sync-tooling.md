# 上游同步工具链

## 目标

把原作者发布新版本后的手工排查变成固定流程：

1. 每周自动读取原作者稳定 tag 和 GitHub Release；
2. 与 `upstream-baseline.json` 中已验证的上游提交比较；
3. 生成提交、文件、diff 和高冲突文件报告；
4. 在隔离 Git worktree 中准备新版本和我们的适配补丁；
5. 只有人工处理冲突并完成 CI、实机验收后，才更新基线或推送。

工具链不自动推送、不自动合并到生产分支、不覆盖已安装程序。

Android 采用上游发布策略：同步时 Android 源码按原作者版本原样接收，本仓库不生成
Android 补丁、不构建 APK，也不在 fork Release 中发布 Android 资产。Proxy Gate 适配
只维护 Windows 侧。

## 基线文件

[`upstream-baseline.json`](../upstream-baseline.json) 记录：

- 已验证的原作者版本、tag 和提交；
- 用户 fork、适配分支和代码提交；
- 叠号、Proxy Gate 与 PGCP 协议版本；
- 历史冲突最多的文件列表。

完成一次适配后必须同时更新上游 tag/提交、适配提交和高冲突文件列表。

## 检查漂移

```powershell
.\scripts\check-upstream-drift.ps1
```

脚本会：

- 查找 URL 等于原作者仓库的现有 Git remote，找不到时只新增 `upstream` remote；
- fetch 原作者 tag，选择最新稳定 `vX.Y.Z`；
- 查询原作者 GitHub 最新 Release；
- 生成 `.upstream-drift/upstream-drift.json` 和同名 Markdown 报告；
- 默认发现漂移时仍返回成功，便于上传报告；需要 CI 强失败时加 `-FailOnDrift`。

离线验证当前基线：

```powershell
.\scripts\check-upstream-drift.ps1 -TargetTag v0.5.0 -SkipFetch -SkipRelease
```

## 准备新版本

```powershell
.\scripts\sync-upstream.ps1 -TargetTag latest
```

默认行为：

1. 要求当前工作树干净；
2. 生成 `.upstream-sync/proxy-gate-adaptation-vX.Y.Z.patch`；
3. 在仓库同级的 `upstream-sync-vX.Y.Z` 创建隔离 worktree；
4. 创建 `integration/proxy-gate-vX.Y.Z` 本地分支；
5. 不应用补丁、不提交、不推送。

在隔离 worktree 尝试三方应用适配补丁：

```powershell
.\scripts\sync-upstream.ps1 -TargetTag vX.Y.Z -ApplyPatch
```

补丁冲突时脚本返回退出码 `3`，保留隔离 worktree 和冲突现场。生产工作树与安装目录不受影响。

## 构建验证

本地完整验证：

```powershell
.\scripts\build-adapted-release.ps1
```

生成 Windows NSIS 安装包和本地哈希清单：

```powershell
.\scripts\build-adapted-release.ps1 -BuildInstaller
```

输出位于 `.release-artifacts/`。脚本不会上传 Release。

## 每周自动检查

[`upstream-drift.yml`](../.github/workflows/upstream-drift.yml) 每周一北京时间约
11:17 运行，也支持手动触发。发现新版本后：

- 上传 30 天保留期的报告 artifact；
- 写入 Actions job summary；
- 创建或更新一个固定标题的上游适配跟踪 issue。

基线重新追平后，下一次成功检查会自动关闭这个跟踪 issue。没有新版本时只保留成功
运行记录，不创建 issue。修改脚本、基线或 workflow 的推送也会立即触发一次检查。

如果 fork 被 GitHub 平台限制 Actions，API 会显示 422
`Actions has been disabled for this repository`。这种限制不能靠修改 workflow 或仓库
权限恢复。可以用本机 Windows 任务作为回退：

```powershell
.\scripts\install-upstream-drift-task.ps1 -Action Install
.\scripts\install-upstream-drift-task.ps1 -Action Status
.\scripts\install-upstream-drift-task.ps1 -Action RunNow
.\scripts\install-upstream-drift-task.ps1 -Action Uninstall
```

任务默认每周一本地时间 `11:17` 以隐藏窗口运行，报告写入
`.upstream-drift/latest/`。该辅助脚本只会在明确执行 `Install` 时创建当前用户任务。

## 安全边界

- 只 fetch 固定原作者 HTTPS 仓库，不执行上游代码；
- 默认不应用补丁、不提交、不推送；
- 不改系统代理、TUN、防火墙、HKCU 或生产安装目录；
- 不读取账号 Cookie、Muse Token 或代理认证；
- 高冲突列表只用于提示，最终仍需跑 Windows Rust、Proxy Gate、Release、NSIS 和实机断线验收。
