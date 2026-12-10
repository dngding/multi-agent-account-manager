# Android 上游发布策略

## 决定

Android 直接使用原作者仓库发布的安装包，本 fork 不再修改、构建、签名或发布 Android
版本。

原作者 Releases：

<https://github.com/ldjx7/multi-agent-account-manager/releases>

## 维护规则

1. Android 源码与当前锁定的上游版本保持一致；上游同步时原样接收 Android 改动。
2. 不为 Android 编写 Proxy Gate、代理池周更、批量迁移或代理生命周期补丁。
3. 本 fork 的 Release 工作流只发布 macOS、Windows 和 iOS，不发布 APK。
4. 本 fork 的 `latest.json` 不包含 Android 平台条目。
5. 用户从原作者 Releases 安装和更新 Android，避免混用 fork 旧 APK 造成签名不一致
   或账号数据异常。
6. Windows Proxy Gate 仍是本 fork 唯一持续维护的平台定制。

## 原因

- Android 的真实网络隔离能力受系统 WebView `PROXY_OVERRIDE` 和 `MULTI_PROFILE`
  能力限制，无法提供与 Windows Gate 等价的固定端口和隧道级 fail-closed。
- 跟随原作者 Android 版本可以减少高冲突维护面，避免每次上游更新重复移植。
- 原作者负责 Android 的界面、协议、同步和更新链路，本 fork 只增加 Windows 代理隔离。
