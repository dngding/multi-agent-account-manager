#[cfg(desktop)]
mod browser_bridge;
mod group_orchestrator;
mod group_transport;
#[cfg(desktop)]
mod im_channel;
mod note_agent;
mod platform;
mod protocol_client;
mod protocol_cue;
mod protocol_dot;
mod protocol_hark;
mod protocol_muse;
mod protocol_xiaodou;
mod providers;
mod proxy_bridge;
mod self_hosted_sync;
mod proxy_gate_adapter;
mod proxy_gate_migration;
mod safe_updater;
mod session_manager;
mod singbox_sidecar;
mod site_adapters;
mod storage;
mod sync_bundle;
mod update_helper;
mod updater;

use platform::ProxyTestResult;
use proxy_gate_adapter::{
  ProxyGateAccountRef, ProxyGateAdapter, ProxyGateDiagnostics, ProxyGateProbeSnapshot,
  ProxyGateOrphanCleanupExpectation, ProxyGateOrphanCleanupResult, ProxyGateReassignPrecondition,
  ProxyGateSetupSnapshot, ProxyGateSnapshot, ProxyGateStatus, ProxyPoolRevisionDiff,
};
use proxy_gate_migration::{
  ProxyGateMigrationReport, ProxyGateMigrationResult,
};
use safe_updater::{SafeUpdater, UpdateBackupInfo};
use session_manager::{
  CachedMediaPayload, ImportSyncBundleResponse, ManagerSnapshot, ScanQrResult, SessionManager,
  APP_TITLE,
};
use site_adapters::SiteAdaptersSnapshot;
#[cfg(desktop)]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use storage::{
  AccountKey, BrowserBridgeStatus, ExternalAgentKind, GroupMemberRole, GroupSharedSkill,
  GroupWorkflowMode, ImChannelConfig, ImChannelRuntimeStatus, ImWechatQrPollResult,
  ImWechatQrStartResult, SubscriptionNode,
};
use sync_bundle::{
  CloudSyncConfigQrResult, CloudSyncPushResult, CloudSyncRequestConfig, CloudSyncTestResult,
  ExportSyncBundleResponse, LanSyncShareInfo, WebDavPushResult, WebDavTestResult,
};
use tauri::{AppHandle, Manager, State};
use updater::{InstallUpdateOutcome, InstallUpdateRequest, UpdateCheckResult};

#[cfg(desktop)]
static QUIT_REQUESTED: AtomicBool = AtomicBool::new(false);

#[cfg(desktop)]
struct TrayItems {
  toggle: tauri::menu::MenuItem<tauri::Wry>,
  quit: tauri::menu::MenuItem<tauri::Wry>,
}

fn normalized_loopback_http_endpoint(raw: &str) -> Option<String> {
  let parsed = url::Url::parse(raw.trim()).ok()?;
  if parsed.scheme() != "http"
    || !matches!(parsed.path(), "" | "/")
    || parsed.query().is_some()
    || parsed.fragment().is_some()
  {
    return None;
  }
  let port = parsed.port()?;
  match parsed.host()? {
    url::Host::Ipv4(host) if host == std::net::Ipv4Addr::LOCALHOST => {
      Some(format!("http://{host}:{port}"))
    }
    url::Host::Ipv6(host) if host.is_loopback() => Some(format!("http://[{host}]:{port}")),
    _ => None,
  }
}

fn is_proxy_gate_endpoint(raw: Option<&str>) -> bool {
  let Some(raw) = raw else {
    return false;
  };
  normalized_loopback_http_endpoint(raw).is_some_and(|endpoint| {
    endpoint
      .rsplit_once(':')
      .and_then(|(_, port)| port.parse::<u16>().ok())
      .is_some_and(|port| (19100..=19199).contains(&port))
  })
}

fn proxy_gate_assignment_matches(
  snapshot: &ProxyGateSnapshot,
  provider_id: &str,
  uuid: &str,
  entry_id: &str,
  fingerprint: &str,
  port: u16,
  endpoint: &str,
) -> bool {
  snapshot.assignments.iter().any(|assignment| {
    assignment.provider_id == provider_id
      && assignment.uuid == uuid
      && assignment.entry_id == entry_id
      && assignment.fingerprint == fingerprint
      && assignment.port == port
      && assignment.endpoint.trim_end_matches('/') == endpoint.trim_end_matches('/')
      && assignment.binding_valid
  })
}

fn proxy_gate_assignment_fields_match(
  snapshot: &ProxyGateSnapshot,
  provider_id: &str,
  uuid: &str,
  entry_id: &str,
  fingerprint: &str,
  port: u16,
  endpoint: &str,
) -> bool {
  snapshot.assignments.iter().any(|assignment| {
    assignment.provider_id == provider_id
      && assignment.uuid == uuid
      && assignment.entry_id == entry_id
      && assignment.fingerprint == fingerprint
      && assignment.port == port
      && assignment.endpoint.trim_end_matches('/') == endpoint.trim_end_matches('/')
  })
}

fn is_proxy_gate_pool_conflict(account: &storage::AccountRecord) -> bool {
  is_proxy_gate_endpoint(account.proxy_url.as_deref()) && account.proxy_pool_id.is_some()
}

#[tauri::command]
async fn get_manager_state(mgr: State<'_, Arc<SessionManager>>) -> Result<ManagerSnapshot, String> {
  Ok(mgr.get_snapshot().await)
}

#[tauri::command]
async fn select_provider(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  provider_id: String,
) -> Result<ManagerSnapshot, String> {
  mgr.select_provider(&app, &provider_id).await
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn add_account(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  provider_id: String,
  alias: String,
  proxy_url: Option<String>,
  timezone: Option<String>,
  raw_cookies: Option<String>,
  proxy_pool_id: Option<String>,
  proxy_pool_node_id: Option<String>,
  proxy_via_relay: Option<bool>,
) -> Result<ManagerSnapshot, String> {
  mgr
    .add_account(
      &app,
      &provider_id,
      &alias,
      proxy_url.as_deref(),
      timezone.as_deref(),
      raw_cookies.as_deref(),
      proxy_pool_id.as_deref(),
      proxy_pool_node_id.as_deref(),
      proxy_via_relay,
    )
    .await
}

#[tauri::command]
async fn add_account_with_proxy_gate(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  adapter: State<'_, ProxyGateAdapter>,
  provider_id: String,
  alias: String,
  timezone: Option<String>,
  raw_cookies: Option<String>,
  entry_id: String,
  webview: tauri::Webview,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以创建并绑定 Proxy Gate".to_string());
  }
  if !cfg!(windows) {
    return Err("Proxy Gate 目前仅支持 Windows 桌面版".to_string());
  }
  #[cfg(windows)]
  {
    mgr
      .add_account_with_proxy_gate(
        &app,
        &provider_id,
        &alias,
        timezone.as_deref(),
        raw_cookies.as_deref(),
        &adapter,
        &entry_id,
      )
      .await
  }
  #[cfg(not(windows))]
  {
    let _ = (
      app,
      mgr,
      adapter,
      provider_id,
      alias,
      timezone,
      raw_cookies,
      entry_id,
      webview,
    );
    Err("Proxy Gate 目前仅支持 Windows 桌面版".to_string())
  }
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn rename_account(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  provider_id: String,
  uuid: String,
  alias: String,
  proxy_url: Option<String>,
  timezone: Option<String>,
  proxy_pool_id: Option<String>,
  proxy_pool_node_id: Option<String>,
  proxy_via_relay: Option<bool>,
) -> Result<ManagerSnapshot, String> {
  mgr
    .update_account_settings(
      &app,
      &provider_id,
      &uuid,
      &alias,
      proxy_url.as_deref(),
      timezone.as_deref(),
      proxy_pool_id.as_deref(),
      proxy_pool_node_id.as_deref(),
      proxy_via_relay,
    )
    .await
}

#[tauri::command]
async fn copy_account_cookie(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  provider_id: String,
  uuid: String,
) -> Result<(), String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以复制 Cookie".to_string());
  }
  mgr.copy_account_cookie(&app, &provider_id, &uuid).await
}

#[tauri::command]
async fn import_account_cookies(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  provider_id: String,
  uuid: String,
  raw_cookies: String,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以导入 Cookie".to_string());
  }
  mgr
    .import_account_cookies(&app, &provider_id, &uuid, &raw_cookies)
    .await
}

#[tauri::command]
async fn start_cue_browser_login(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  uuid: String,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以发起 Cue 登录".to_string());
  }
  mgr.start_cue_browser_login(&app, &uuid).await
}

#[tauri::command]
async fn import_cue_token_or_cookies(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  uuid: String,
  raw_input: String,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以导入 Cue 凭据".to_string());
  }
  mgr
    .import_cue_token_or_cookies(&app, &uuid, &raw_input)
    .await
}

#[tauri::command]
async fn refresh_cue_account_status(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  uuid: String,
) -> Result<ManagerSnapshot, String> {
  mgr.refresh_cue_account_status(&app, &uuid).await
}

#[tauri::command]
async fn sync_cue_agents(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  uuid: String,
) -> Result<ManagerSnapshot, String> {
  mgr.sync_cue_agents(&app, &uuid).await
}

#[tauri::command]
async fn select_cue_agent(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  uuid: String,
  agent_uid: String,
) -> Result<ManagerSnapshot, String> {
  mgr.select_cue_agent(&app, &uuid, &agent_uid).await
}

#[tauri::command]
async fn save_cue_custom_role(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  uuid: String,
  role_id: Option<String>,
  name: String,
  session_uid: Option<String>,
  role_prompt: Option<String>,
) -> Result<ManagerSnapshot, String> {
  mgr
    .save_cue_custom_role(
      &app,
      &uuid,
      role_id.as_deref(),
      &name,
      session_uid.as_deref(),
      role_prompt.as_deref(),
    )
    .await
}

#[tauri::command]
async fn delete_cue_custom_role(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  uuid: String,
  role_id: String,
) -> Result<ManagerSnapshot, String> {
  mgr.delete_cue_custom_role(&app, &uuid, &role_id).await
}

#[tauri::command]
async fn logout_cue_account(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  uuid: String,
) -> Result<ManagerSnapshot, String> {
  mgr.logout_cue_account(&app, &uuid).await
}

#[tauri::command]
async fn start_xiaodou_qr_login(
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  uuid: String,
) -> Result<session_manager::XiaodouQrStartResult, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以发起小豆扫码登录".to_string());
  }
  mgr.start_xiaodou_qr_login(&uuid).await
}

#[tauri::command]
async fn poll_xiaodou_qr_login(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  uuid: String,
  token: String,
) -> Result<session_manager::XiaodouQrPollResult, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以轮询小豆扫码状态".to_string());
  }
  mgr.poll_xiaodou_qr_login(&app, &uuid, &token).await
}

#[tauri::command]
async fn logout_xiaodou_account(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  uuid: String,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以退出小豆账号".to_string());
  }
  mgr.logout_xiaodou_account(&app, &uuid).await
}

#[tauri::command]
async fn start_dot_browser_login(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  uuid: String,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以发起 ChatGPT Dot 授权登录".to_string());
  }
  mgr.start_dot_browser_login(&app, &uuid).await
}

#[tauri::command]
async fn cancel_dot_browser_login(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  uuid: String,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以取消 ChatGPT Dot 登录等待".to_string());
  }
  mgr.cancel_dot_browser_login(&app, &uuid).await
}

#[tauri::command]
async fn complete_dot_oauth_callback(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  uuid: String,
  input: String,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以导入 ChatGPT Dot 授权凭据".to_string());
  }
  mgr.complete_dot_oauth_callback(&app, &uuid, &input).await
}

#[tauri::command]
async fn logout_dot_account(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  uuid: String,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以退出 ChatGPT Dot 账号".to_string());
  }
  mgr.logout_dot_account(&app, &uuid).await
}

#[tauri::command]
async fn send_xiaodou_sms_code(
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  uuid: String,
  mobile: String,
) -> Result<session_manager::XiaodouSmsSendResponse, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以发送小豆短信验证码".to_string());
  }
  mgr.send_xiaodou_sms_code(&uuid, &mobile).await
}

#[tauri::command]
async fn login_xiaodou_sms_code(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  uuid: String,
  mobile: String,
  code: String,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以登录小豆账号".to_string());
  }
  mgr
    .login_xiaodou_sms_code(&app, &uuid, &mobile, &code)
    .await
}

#[tauri::command]
async fn open_xiaodou_sso_login(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  uuid: String,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以打开小豆认证窗口".to_string());
  }
  mgr.open_xiaodou_sso_login(&app, &uuid).await
}

#[tauri::command]
async fn check_xiaodou_login_status(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  uuid: String,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以同步小豆登录态".to_string());
  }
  mgr.check_xiaodou_login_status(&app, &uuid).await
}

#[tauri::command]
async fn cancel_cue_browser_waiting(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  uuid: String,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以取消浏览器等待".to_string());
  }
  mgr.cancel_cue_browser_waiting(&app, &uuid).await
}

#[tauri::command]
async fn reopen_hark_browser_login(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  uuid: String,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以拉起 Hark 登录".to_string());
  }
  mgr.reopen_hark_browser_login(&app, &uuid).await
}

#[tauri::command]
async fn cancel_hark_browser_waiting(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  uuid: String,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以取消浏览器等待".to_string());
  }
  mgr.cancel_hark_browser_waiting(&app, &uuid).await
}

#[tauri::command]
async fn send_cue_direct_message(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  uuid: String,
  content: String,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以发送 Cue 单聊消息".to_string());
  }
  mgr.send_cue_direct_message(&app, &uuid, &content).await
}

#[tauri::command]
async fn clear_cue_direct_chat(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  uuid: String,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以开启 Cue 新对话".to_string());
  }
  mgr.clear_cue_direct_chat(&app, &uuid).await
}

#[tauri::command]
async fn set_account_lightweight_chat(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  provider_id: String,
  uuid: String,
  enabled: bool,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以切换轻量单聊模式".to_string());
  }
  mgr
    .set_account_lightweight_chat(&app, &provider_id, &uuid, enabled)
    .await
}

#[tauri::command]
async fn prewarm_account(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  provider_id: String,
  uuid: String,
) -> Result<(), String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以预热账号".to_string());
  }
  mgr.prewarm_account(&app, &provider_id, &uuid).await
}

#[tauri::command]
async fn batch_set_lightweight_chat(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  enabled: bool,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以批量切换轻量模式".to_string());
  }
  mgr.batch_set_lightweight_chat(&app, enabled).await
}

#[tauri::command]
async fn send_direct_message(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  provider_id: String,
  uuid: String,
  content: String,
  attachments: Option<Vec<crate::protocol_client::DirectUploadAttachment>>,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以发送单聊消息".to_string());
  }
  mgr
    .send_direct_message(&app, &provider_id, &uuid, &content, attachments)
    .await
}

#[tauri::command]
async fn resolve_direct_approval(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  provider_id: String,
  uuid: String,
  msg_id: String,
  decision: String,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以处理单聊授权".to_string());
  }
  mgr
    .resolve_direct_approval(&app, &provider_id, &uuid, &msg_id, &decision)
    .await
}

#[tauri::command]
async fn clear_direct_chat(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  provider_id: String,
  uuid: String,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以开启新对话".to_string());
  }
  mgr.clear_direct_chat(&app, &provider_id, &uuid).await
}

#[tauri::command]
async fn cancel_direct_message(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  provider_id: String,
  uuid: String,
  msg_id: String,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以停止单聊回复".to_string());
  }
  mgr
    .cancel_direct_message(&app, &provider_id, &uuid, &msg_id)
    .await
}

#[tauri::command]
async fn retry_direct_message(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  provider_id: String,
  uuid: String,
  msg_id: String,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以重试单聊回复".to_string());
  }
  mgr
    .retry_direct_message(&app, &provider_id, &uuid, &msg_id)
    .await
}

#[tauri::command]
async fn export_chat_markdown(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  filename: String,
  content: String,
) -> Result<session_manager::ExportChatMarkdownResponse, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以导出对话记录".to_string());
  }
  mgr.export_chat_markdown(&app, &filename, &content).await
}

#[tauri::command]
async fn set_protocol_capture_enabled(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  enabled: bool,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以切换协议抓包诊断".to_string());
  }
  mgr.set_protocol_capture_enabled(&app, enabled).await
}

#[tauri::command]
async fn export_protocol_capture(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
) -> Result<session_manager::ExportProtocolCaptureResponse, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以导出协议抓包日志".to_string());
  }
  mgr.export_protocol_capture(&app).await
}

#[tauri::command]
async fn remove_account(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  provider_id: String,
  uuid: String,
) -> Result<ManagerSnapshot, String> {
  mgr.remove_account(&app, &provider_id, &uuid).await
}

#[tauri::command]
async fn reorder_accounts(
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  provider_id: String,
  ordered_uuids: Vec<String>,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以调整账号顺序".to_string());
  }
  mgr.reorder_accounts(&provider_id, ordered_uuids).await
}

#[tauri::command]
async fn reorder_providers(
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  ordered_provider_ids: Vec<String>,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以调整服务顺序".to_string());
  }
  mgr.reorder_providers(ordered_provider_ids).await
}

#[tauri::command]
async fn reorder_group_chats(
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  ordered_group_ids: Vec<String>,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以调整群聊顺序".to_string());
  }
  mgr.reorder_group_chats(ordered_group_ids).await
}

#[tauri::command]
async fn reveal_downloaded_file(
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  download_id: u64,
) -> Result<(), String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以打开下载文件夹".to_string());
  }
  mgr.reveal_downloaded_file(download_id).await
}

#[tauri::command]
async fn pick_download_directory(
  app: AppHandle,
  webview: tauri::Webview,
  current_directory: Option<std::path::PathBuf>,
) -> Result<Option<String>, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以选择下载目录".to_string());
  }
  #[cfg(desktop)]
  {
    use tauri_plugin_dialog::DialogExt;

    let mut dialog = app.dialog().file().set_parent(&webview.window());
    if let Some(directory) = current_directory
      .filter(|path| path.is_absolute() && path.is_dir())
      .or_else(|| app.path().download_dir().ok())
    {
      dialog = dialog.set_directory(directory);
    }
    let (sender, receiver) = tokio::sync::oneshot::channel();
    dialog.pick_folder(move |path| {
      let _ = sender.send(path);
    });
    receiver
      .await
      .map_err(|_| "无法打开目录选择器".to_string())?
      .map(|path| {
        path.into_path()
          .map_err(|err| err.to_string())?
          .into_os_string()
          .into_string()
          .map_err(|_| "下载目录路径包含不支持的字符".to_string())
      })
      .transpose()
  }
  #[cfg(not(desktop))]
  {
    let _ = (app, current_directory);
    Err("当前平台不支持选择下载目录".to_string())
  }
}

#[tauri::command]
async fn switch_account(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  adapter: State<'_, ProxyGateAdapter>,
  provider_id: String,
  uuid: String,
) -> Result<ManagerSnapshot, String> {
  let account = mgr
    .get_snapshot()
    .await
    .accounts
    .into_iter()
    .find(|item| item.provider_id.as_str() == provider_id && item.uuid == uuid);
  if account.as_ref().is_some_and(is_proxy_gate_pool_conflict) {
    return Err(
      "账号同时配置了订阅代理池和 Proxy Gate；已阻止打开。请先解除其中一种代理模式。".to_string(),
    );
  }
  if account
    .as_ref()
    .is_some_and(|item| is_proxy_gate_endpoint(item.proxy_url.as_deref()))
  {
    #[cfg(windows)]
    adapter.preflight(&provider_id, &uuid)?;
    #[cfg(not(windows))]
    let _ = adapter;
  }
  mgr.switch_account(&app, &provider_id, &uuid).await
}

#[tauri::command]
async fn set_modal_active(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  active: bool,
) -> Result<ManagerSnapshot, String> {
  mgr.set_modal_active(&app, active).await
}

#[tauri::command]
async fn set_ui_zoom(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  zoom_percent: u16,
  persist: Option<bool>,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以修改缩放比例".to_string());
  }
  mgr
    .set_ui_zoom(&app, zoom_percent, persist.unwrap_or(true))
    .await
}

#[tauri::command]
async fn set_desktop_drawer_open(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  open: bool,
) -> Result<(), String> {
  mgr.set_desktop_drawer_open(&app, open).await
}

#[tauri::command]
async fn set_desktop_left_pane_width(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  width: f64,
  top_offset: Option<f64>,
  viewport_width: Option<f64>,
  viewport_height: Option<f64>,
) -> Result<(), String> {
  mgr
    .set_desktop_left_pane_width(&app, width, top_offset, viewport_width, viewport_height)
    .await
}

#[tauri::command]
async fn set_app_theme(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  mode: String,
  effective_dark: bool,
) -> Result<(), String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以切换应用主题".to_string());
  }
  mgr.set_app_theme(&app, &mode, effective_dark).await
}

#[tauri::command]
async fn set_app_language(
  app: AppHandle,
  webview: tauri::Webview,
  language: String,
) -> Result<(), String> {
  if webview.label() != "manager" {
    return Err("Only the account manager can change the app language".to_string());
  }
  let english = match language.as_str() {
    "en" => true,
    "zh-CN" => false,
    _ => return Err("Unsupported app language".to_string()),
  };
  app.state::<Arc<SessionManager>>().set_ui_language(english);

  #[cfg(desktop)]
  {
    let (toggle, quit, tooltip) = if english {
      ("Show / Hide Window", "Quit 叠号", "叠号 · AI Account Manager")
    } else {
      ("显示 / 隐藏窗口", "退出叠号", "叠号 · AI 助手账号切换器")
    };
    let items = app.state::<TrayItems>();
    items.toggle.set_text(toggle).map_err(|err| err.to_string())?;
    items.quit.set_text(quit).map_err(|err| err.to_string())?;
    if let Some(tray) = app.tray_by_id("main-tray") {
      tray.set_tooltip(Some(tooltip)).map_err(|err| err.to_string())?;
    }
  }

  #[cfg(mobile)]
  platform::mobile::set_ui_language(&app, english).await?;

  Ok(())
}

#[tauri::command]
async fn open_official_site(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  provider_id: String,
) -> Result<ManagerSnapshot, String> {
  mgr.open_official_site(&app, &provider_id).await
}

#[tauri::command]
async fn resolve_uuid_conflict(
  mgr: State<'_, Arc<SessionManager>>,
  keep_provider_id: String,
  uuid: String,
) -> Result<ManagerSnapshot, String> {
  mgr.resolve_uuid_conflict(&keep_provider_id, &uuid).await
}

#[tauri::command]
async fn dismiss_notice(mgr: State<'_, Arc<SessionManager>>) -> Result<ManagerSnapshot, String> {
  Ok(mgr.dismiss_notice().await)
}

#[tauri::command]
async fn trigger_quota_sync(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
) -> Result<ManagerSnapshot, String> {
  mgr.trigger_silent_sync(&app, true).await;
  Ok(mgr.get_snapshot().await)
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn test_account_proxy(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  provider_id: String,
  proxy_url: String,
  account_uuid: Option<String>,
  proxy_pool_id: Option<String>,
  proxy_pool_node_id: Option<String>,
  proxy_via_relay: Option<bool>,
) -> Result<ProxyTestResult, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以测试代理连接".to_string());
  }
  mgr
    .test_account_proxy(
      &app,
      &provider_id,
      &proxy_url,
      account_uuid.as_deref(),
      proxy_pool_id.as_deref(),
      proxy_pool_node_id.as_deref(),
      proxy_via_relay,
    )
    .await
}

#[tauri::command]
async fn update_relay_proxy_settings(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  enabled: bool,
  pool_id: Option<String>,
  node_id: Option<String>,
  manual_url: Option<String>,
  bypass_tun: Option<bool>,
  enable_ipv6: Option<bool>,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以配置全局前置线路代理".to_string());
  }
  mgr
    .update_relay_proxy_settings(
      &app,
      enabled,
      pool_id.as_deref(),
      node_id.as_deref(),
      manual_url.as_deref(),
      bypass_tun,
      enable_ipv6,
    )
    .await
}

#[tauri::command]
async fn fetch_subscription_nodes(
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  source: String,
) -> Result<Vec<SubscriptionNode>, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以拉取订阅节点".to_string());
  }
  mgr.fetch_subscription_nodes(&source).await
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn save_proxy_pool(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  id: Option<String>,
  name: String,
  raw_proxies: Vec<String>,
  timezone: Option<String>,
  account_keys: Vec<AccountKey>,
  subscription_url: Option<String>,
  node_filter: Option<String>,
  subscription_nodes: Option<Vec<SubscriptionNode>>,
  bypass_tun: Option<bool>,
  dynamic_rotating: Option<bool>,
  enable_ipv6: Option<bool>,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以配置代理池".to_string());
  }
  mgr
    .save_proxy_pool(
      &app,
      id.as_deref(),
      &name,
      &raw_proxies,
      timezone.as_deref(),
      &account_keys,
      subscription_url.as_deref(),
      node_filter.as_deref(),
      subscription_nodes,
      bypass_tun.unwrap_or(true),
      dynamic_rotating.unwrap_or(false),
      enable_ipv6,
    )
    .await
}

#[tauri::command]
async fn rotate_account_proxy_session(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  provider_id: String,
  uuid: String,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以刷新代理会话".to_string());
  }
  mgr
    .rotate_account_proxy_session(&app, &provider_id, &uuid)
    .await
}

#[tauri::command]
async fn delete_proxy_pool(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  pool_id: String,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以删除代理池".to_string());
  }
  mgr.delete_proxy_pool(&app, &pool_id).await
}

#[tauri::command]
async fn test_proxy_pool(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  provider_id: String,
  raw_proxies: Vec<String>,
  subscription_nodes: Option<Vec<SubscriptionNode>>,
  bypass_tun: Option<bool>,
  enable_ipv6: Option<bool>,
) -> Result<Vec<session_manager::ProxyPoolNodeTestResult>, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以测速代理池".to_string());
  }
  mgr
    .test_proxy_pool(
      &app,
      &provider_id,
      &raw_proxies,
      subscription_nodes,
      bypass_tun.unwrap_or(true),
      enable_ipv6,
    )
    .await
}

#[tauri::command]
async fn check_accounts_proxy_health(
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  provider_id: String,
) -> Result<Vec<session_manager::AccountProxyHealthResult>, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以检测代理延迟".to_string());
  }
  mgr.check_accounts_proxy_health(&provider_id).await
}

#[tauri::command]
async fn get_proxy_gate_snapshot(
  adapter: State<'_, ProxyGateAdapter>,
  webview: tauri::Webview,
) -> Result<ProxyGateSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以读取 Proxy Gate 状态".to_string());
  }
  if !cfg!(windows) {
    return Err("Proxy Gate 目前仅支持 Windows 桌面版".to_string());
  }
  Ok(adapter.snapshot())
}

#[tauri::command]
async fn get_proxy_gate_setup(
  adapter: State<'_, ProxyGateAdapter>,
  webview: tauri::Webview,
) -> Result<ProxyGateSetupSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以读取 Proxy Gate 配置向导".to_string());
  }
  if !cfg!(windows) {
    return Err("Proxy Gate 配置向导目前仅支持 Windows 桌面版".to_string());
  }
  let adapter = adapter.inner().clone();
  tokio::task::spawn_blocking(move || adapter.setup_snapshot())
    .await
    .map_err(|error| format!("Proxy Gate 配置发现任务中断: {error}"))
}

#[tauri::command]
async fn probe_proxy_gate_setup(
  adapter: State<'_, ProxyGateAdapter>,
  exe_path: String,
  pool_path: String,
  webview: tauri::Webview,
) -> Result<ProxyGateProbeSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以检测 Proxy Gate 配置".to_string());
  }
  if !cfg!(windows) {
    return Err("Proxy Gate 检测目前仅支持 Windows 桌面版".to_string());
  }
  let adapter = adapter.inner().clone();
  tokio::task::spawn_blocking(move || adapter.probe_setup(&exe_path, &pool_path))
    .await
    .map_err(|error| format!("Proxy Gate 配置检测任务中断: {error}"))
}

#[tauri::command]
async fn apply_proxy_gate_setup(
  adapter: State<'_, ProxyGateAdapter>,
  exe_path: String,
  pool_path: String,
  keep_running: bool,
  webview: tauri::Webview,
) -> Result<ProxyGateSetupSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以应用 Proxy Gate 配置".to_string());
  }
  if !cfg!(windows) {
    return Err("Proxy Gate 配置向导目前仅支持 Windows 桌面版".to_string());
  }
  let adapter = adapter.inner().clone();
  tokio::task::spawn_blocking(move || adapter.apply_setup(&exe_path, &pool_path, keep_running))
    .await
    .map_err(|error| format!("Proxy Gate 配置应用任务中断: {error}"))?
}

#[tauri::command]
async fn diagnose_proxy_gate(
  adapter: State<'_, ProxyGateAdapter>,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
) -> Result<ProxyGateDiagnostics, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以诊断 Proxy Gate".to_string());
  }
  if !cfg!(windows) {
    return Err("Proxy Gate 目前仅支持 Windows 桌面版".to_string());
  }
  let accounts = mgr
    .get_snapshot()
    .await
    .accounts
    .into_iter()
    .map(|account| ProxyGateAccountRef {
      account_id: format!("{}:{}", account.provider_id.as_str(), account.uuid),
      proxy_url: account.proxy_url,
    })
    .collect::<Vec<_>>();
  let adapter = adapter.inner().clone();
  tokio::task::spawn_blocking(move || adapter.diagnose(&accounts))
    .await
    .map_err(|error| format!("诊断任务中断: {error}"))
}

#[tauri::command]
async fn plan_proxy_gate_account_migration(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  adapter: State<'_, ProxyGateAdapter>,
  pool_source_path: String,
  entry_id: String,
  webview: tauri::Webview,
) -> Result<ProxyGateMigrationReport, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以生成 Proxy Gate 批量迁移计划".to_string());
  }
  if !cfg!(windows) {
    return Err("Proxy Gate 目前仅支持 Windows 桌面版".to_string());
  }
  let data_dir = safe_updater::resolve_data_dir(&app)?;
  let _operation = proxy_gate_migration::try_acquire_operation(&data_dir)?;
  if pool_source_path.trim().is_empty() || entry_id.trim().is_empty() {
    return Err("必须明确选择代理池来源和目标 Gate 入口".to_string());
  }
  let manager = mgr.get_snapshot().await;
  if !manager.conflicts.is_empty() {
    return Err("请先处理 UUID 归属冲突后再生成批量迁移计划".to_string());
  }
  let adapter = adapter.inner().clone();
  let source = pool_source_path.trim().to_string();
  let entry_id = entry_id.trim().to_string();
  let probe_adapter = adapter.clone();
  let probe_source = source.clone();
  let probe = tokio::task::spawn_blocking(move || {
    probe_adapter.probe_selected_pool_source(&probe_source)
  })
  .await
  .map_err(|error| format!("批量迁移预检任务中断：{error}"))??;
  let preferred_target = probe
    .entries
    .iter()
    .find(|entry| entry.entry_id == entry_id)
    .cloned()
    .ok_or_else(|| "PROXY_GATE_ENTRY_MISSING: 所选入口不在明确选择的代理池中".to_string())?;
  let snapshot = adapter.snapshot();
  if snapshot.assignments.iter().any(|assignment| {
    assignment.entry_id == preferred_target.entry_id
      || assignment.fingerprint == preferred_target.fingerprint
  }) {
    return Err(
      "PROXY_GATE_PREFERRED_ENTRY_IN_USE: 首选入口或相同静态代理链已被现有账号占用，请选择其他入口"
        .to_string(),
    );
  }
  let mut candidate_accounts = Vec::new();
  let mut ineligible_accounts = Vec::new();
  for account in manager.accounts.iter().cloned() {
    let is_gate = is_proxy_gate_endpoint(account.proxy_url.as_deref());
    match proxy_gate_migration::classify_account(&account, &snapshot.assignments, is_gate) {
      Ok(candidate) => candidate_accounts.push(candidate),
      Err(issue) => ineligible_accounts.push(issue),
    }
  }
  let candidate_ids = candidate_accounts
    .iter()
    .map(|account| account.account_id.clone())
    .collect::<Vec<_>>();
  let candidate_entries = probe
    .entries
    .iter()
    .map(|entry| proxy_gate_migration::ProxyGateMigrationEntry {
      entry_id: entry.entry_id.clone(),
      fingerprint: entry.fingerprint.clone(),
      display_name: entry.display_name.clone(),
      health: Some(entry.health.clone()),
      latency_ms: Some(entry.latency_ms),
      duplicate_count: entry.duplicate_count,
    })
    .collect::<Vec<_>>();
  let occupied_entry_ids = snapshot
    .assignments
    .iter()
    .map(|assignment| assignment.entry_id.clone())
    .collect::<Vec<_>>();
  let occupied_fingerprints = snapshot
    .assignments
    .iter()
    .map(|assignment| assignment.fingerprint.clone())
    .collect::<Vec<_>>();
  let allocation_result = proxy_gate_migration::allocate_unique_entries(
    &candidate_ids,
    &candidate_entries,
    &occupied_entry_ids,
    &occupied_fingerprints,
    &preferred_target.entry_id,
  );
  if !candidate_ids.is_empty() && !allocation_result.preferred_entry_available {
    return Err(
      "PROXY_GATE_PREFERRED_ENTRY_UNAVAILABLE: 首选入口当前不可用于新绑定，请重新检测并选择其他入口"
        .to_string(),
    );
  }
  let mut allocations_by_account = allocation_result
    .allocations
    .into_iter()
    .map(|allocation| (allocation.account_id, allocation.entry))
    .collect::<std::collections::HashMap<_, _>>();
  let mut eligible_accounts = Vec::new();
  for mut account in candidate_accounts {
    match allocations_by_account.remove(&account.account_id) {
      Some(entry) => {
        account.allocated_entry = Some(entry);
        eligible_accounts.push(account);
      }
      None => ineligible_accounts.push(proxy_gate_migration::ProxyGateMigrationIssue {
        account_id: account.account_id,
        provider_id: account.provider_id,
        uuid: account.uuid,
        alias: account.alias,
        code: "PROXY_GATE_ENTRY_POOL_EXHAUSTED".to_string(),
        detail: "没有剩余的不重复可用入口；该账号未加入本次迁移计划。".to_string(),
      }),
    }
  }
  let all_account_refs = manager
    .accounts
    .iter()
    .map(|account| ProxyGateAccountRef {
      account_id: proxy_gate_migration::account_id(account.provider_id.as_str(), &account.uuid),
      proxy_url: account.proxy_url.clone(),
    })
    .collect::<Vec<_>>();
  let all_diff = adapter.proxy_pool_diff(&all_account_refs);
  let baseline_confirmation_blocked = !all_diff.affected_account_ids.is_empty();
  let now = proxy_gate_migration::now_ms();
  let results = eligible_accounts
    .iter()
    .map(|account| ProxyGateMigrationResult {
      account_id: account.account_id.clone(),
      provider_id: account.provider_id.clone(),
      uuid: account.uuid.clone(),
      alias: account.alias.clone(),
      status: "pending".to_string(),
      endpoint: None,
      allocated_entry: account.allocated_entry.clone(),
      error: None,
    })
    .collect::<Vec<_>>();
  let exhausted_count = candidate_ids.len().saturating_sub(eligible_accounts.len());
  let report = ProxyGateMigrationReport {
    schema_version: proxy_gate_migration::MIGRATION_SCHEMA_VERSION,
    plan_id: uuid::Uuid::new_v4().hyphenated().to_string(),
    created_at_ms: now,
    updated_at_ms: now,
    status: if eligible_accounts.is_empty() {
      "blocked".to_string()
    } else {
      "ready".to_string()
    },
    pool_source_path: source,
    pool_revision: probe.revision,
    entry_id: preferred_target.entry_id,
    entry_fingerprint: preferred_target.fingerprint,
    entry_display_name: preferred_target.display_name,
    entry_health: Some(preferred_target.health),
    eligible_accounts,
    ineligible_accounts,
    results,
    affected_account_ids: all_diff.affected_account_ids,
    baseline_confirmation_blocked,
    error: (exhausted_count > 0).then(|| {
      format!("{exhausted_count} 个账号因没有不重复入口而未加入本次迁移计划。")
    }),
  };
  proxy_gate_migration::save_report(&data_dir, &report)?;
  Ok(report)
}

#[tauri::command]
async fn execute_proxy_gate_account_migration(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  adapter: State<'_, ProxyGateAdapter>,
  plan_id: String,
  account_ids: Vec<String>,
  webview: tauri::Webview,
) -> Result<ProxyGateMigrationReport, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以执行 Proxy Gate 批量迁移".to_string());
  }
  if !cfg!(windows) {
    return Err("Proxy Gate 目前仅支持 Windows 桌面版".to_string());
  }
  let data_dir = safe_updater::resolve_data_dir(&app)?;
  let _operation = proxy_gate_migration::try_acquire_operation(&data_dir)?;
  let mut report = proxy_gate_migration::load_report(&data_dir, Some(&plan_id))?
    .ok_or_else(|| "MIGRATION_PLAN_NOT_FOUND: 批量迁移计划不存在或已失效".to_string())?;
  let requested = proxy_gate_migration::validate_requested_account_ids(&report, &account_ids)?;
  if requested.is_empty() {
    return Err("当前计划没有待处理账号".to_string());
  }
  let adapter = adapter.inner().clone();
  let probe_adapter = adapter.clone();
  let source = report.pool_source_path.clone();
  let probe = tokio::task::spawn_blocking(move || {
    probe_adapter.probe_selected_pool_source(&source)
  })
  .await
  .map_err(|error| format!("批量迁移计划校验任务中断：{error}"))??;
  let preferred_target = probe
    .entries
    .iter()
    .find(|entry| entry.entry_id == report.entry_id)
    .ok_or_else(|| {
      "MIGRATION_PLAN_INVALID: 目标入口已不在代理池，请重新生成预检计划".to_string()
    })?;
  let entries_by_id = probe
    .entries
    .iter()
    .map(|entry| (entry.entry_id.as_str(), entry))
    .collect::<std::collections::HashMap<_, _>>();
  let invalid_plan = probe.revision != report.pool_revision
    || preferred_target.fingerprint != report.entry_fingerprint
    || report.eligible_accounts.iter().any(|account| {
      account.allocated_entry.as_ref().map_or(true, |planned| {
        entries_by_id
          .get(planned.entry_id.as_str())
          .map_or(true, |current| current.fingerprint != planned.fingerprint)
      })
    });
  if invalid_plan {
    report.status = "invalid".to_string();
    report.updated_at_ms = proxy_gate_migration::now_ms();
    report.error =
      Some("代理池或账号分配入口在计划生成后发生变化；未执行任何账号。".to_string());
    proxy_gate_migration::save_report(&data_dir, &report)?;
    return Err(
      "MIGRATION_PLAN_INVALID: 代理池或账号分配入口已变化，请重新生成预检计划".to_string(),
    );
  }
  let manager = mgr.get_snapshot().await;
  if !manager.conflicts.is_empty() {
    return Err("MIGRATION_PLAN_INVALID: 出现 UUID 归属冲突，已停止批量迁移".to_string());
  }
  report.status = "running".to_string();
  report.updated_at_ms = proxy_gate_migration::now_ms();
  report.error = None;
  proxy_gate_migration::save_report(&data_dir, &report)?;

  for id in requested {
    let Some(plan_account) = report
      .eligible_accounts
      .iter()
      .find(|account| account.account_id == id)
      .cloned()
    else {
      continue;
    };
    let planned_entry = plan_account.allocated_entry.clone().ok_or_else(|| {
      format!(
        "MIGRATION_PLAN_INVALID: 账号 {} 缺少逐账号入口分配",
        plan_account.account_id
      )
    })?;
    let result_index = report
      .results
      .iter()
      .position(|result| result.account_id == id)
      .ok_or_else(|| format!("MIGRATION_PLAN_INVALID: 缺少账号结果槽位：{id}"))?;
    report.results[result_index].status = "running".to_string();
    report.results[result_index].allocated_entry = Some(planned_entry.clone());
    report.results[result_index].error = None;
    proxy_gate_migration::save_report(&data_dir, &report)?;
    let current_manager = mgr.get_snapshot().await;
    let Some(account) = current_manager.accounts.into_iter().find(|account| {
      account.provider_id.as_str() == plan_account.provider_id && account.uuid == plan_account.uuid
    }) else {
      report.results[result_index].status = "failed".to_string();
      report.results[result_index].error = Some("账号在计划生成后已不存在".to_string());
      report.updated_at_ms = proxy_gate_migration::now_ms();
      proxy_gate_migration::save_report(&data_dir, &report)?;
      continue;
    };
    let working_snapshot = adapter.snapshot();
    let existing_assignment = working_snapshot
      .assignments
      .iter()
      .find(|assignment| {
        assignment.provider_id == plan_account.provider_id
          && assignment.uuid == plan_account.uuid
      })
      .cloned();
    if let Some(assignment) = existing_assignment.as_ref() {
      if assignment.entry_id != planned_entry.entry_id
        || assignment.fingerprint != planned_entry.fingerprint
        || !assignment.binding_valid
      {
        report.results[result_index].status = "failed".to_string();
        report.results[result_index].error =
          Some("账号在计划生成后出现其他或无效 Gate 绑定，已跳过".to_string());
        report.updated_at_ms = proxy_gate_migration::now_ms();
        proxy_gate_migration::save_report(&data_dir, &report)?;
        continue;
      }
    }
    if proxy_gate_migration::baseline_fingerprint(&account) != plan_account.baseline_fingerprint
      && (existing_assignment.is_none() || !is_proxy_gate_endpoint(account.proxy_url.as_deref()))
    {
      report.results[result_index].status = "failed".to_string();
      report.results[result_index].error =
        Some("账号代理设置在计划生成后已变化，已跳过".to_string());
      report.updated_at_ms = proxy_gate_migration::now_ms();
      proxy_gate_migration::save_report(&data_dir, &report)?;
      continue;
    }

    let assignment = if let Some(assignment) = existing_assignment {
      assignment
    } else {
      let assign_adapter = adapter.clone();
      let provider_id = plan_account.provider_id.clone();
      let uuid = plan_account.uuid.clone();
      let entry_id = planned_entry.entry_id.clone();
      let source = report.pool_source_path.clone();
      let revision = report.pool_revision.clone();
      let fingerprint = planned_entry.fingerprint.clone();
      let assignment = tokio::task::spawn_blocking(move || {
        assign_adapter.assign_for_migration(
          &provider_id,
          &uuid,
          &entry_id,
          &source,
          &revision,
          &fingerprint,
        )
      })
      .await;
      match assignment {
        Ok(Ok(assignment)) => assignment,
        Ok(Err(error)) => {
          report.results[result_index].status = "failed".to_string();
          report.results[result_index].error = Some(error);
          report.updated_at_ms = proxy_gate_migration::now_ms();
          proxy_gate_migration::save_report(&data_dir, &report)?;
          continue;
        }
        Err(error) => {
          report.results[result_index].status = "failed".to_string();
          report.results[result_index].error =
            Some(format!("批量迁移绑定任务中断：{error}"));
          report.updated_at_ms = proxy_gate_migration::now_ms();
          proxy_gate_migration::save_report(&data_dir, &report)?;
          continue;
        }
      }
    };
    if assignment.entry_id != planned_entry.entry_id
      || assignment.fingerprint != planned_entry.fingerprint
    {
      let _ = adapter.unassign(&plan_account.provider_id, &plan_account.uuid);
      report.results[result_index].status = "failed".to_string();
      report.results[result_index].error =
        Some("Gate 返回的入口与预检目标不一致，已回滚绑定".to_string());
      report.updated_at_ms = proxy_gate_migration::now_ms();
      proxy_gate_migration::save_report(&data_dir, &report)?;
      continue;
    }
    if let Err(error) = adapter.preflight(&plan_account.provider_id, &plan_account.uuid) {
      let rollback = adapter.unassign(&plan_account.provider_id, &plan_account.uuid);
      report.results[result_index].status = "failed".to_string();
      report.results[result_index].error = Some(match rollback {
        Ok(()) => format!("Gate 预检失败，已回滚绑定：{error}"),
        Err(rollback_error) => {
          format!(
            "RECONCILE_REQUIRED: Gate 预检失败：{error}；绑定回滚失败：{rollback_error}"
          )
        }
      });
      report.updated_at_ms = proxy_gate_migration::now_ms();
      proxy_gate_migration::save_report(&data_dir, &report)?;
      continue;
    }
    if let Err(error) = mgr
      .update_account_settings(
        &app,
        &plan_account.provider_id,
        &plan_account.uuid,
        "",
        Some(&assignment.endpoint),
        None,
        Some(""),
        Some(""),
        Some(false),
      )
      .await
    {
      let rollback = adapter.unassign(&plan_account.provider_id, &plan_account.uuid);
      report.results[result_index].status = "failed".to_string();
      report.results[result_index].error = Some(match rollback {
        Ok(()) => format!("账号原子保存失败，已回滚 Gate 绑定：{error}"),
        Err(rollback_error) => {
          format!(
            "RECONCILE_REQUIRED: 账号原子保存失败：{error}；Gate 绑定回滚失败：{rollback_error}"
          )
        }
      });
      report.updated_at_ms = proxy_gate_migration::now_ms();
      proxy_gate_migration::save_report(&data_dir, &report)?;
      continue;
    }
    report.results[result_index].status = "migrated".to_string();
    report.results[result_index].endpoint = Some(assignment.endpoint);
    report.results[result_index].error = None;
    report.updated_at_ms = proxy_gate_migration::now_ms();
    proxy_gate_migration::save_report(&data_dir, &report)?;
  }

  let manager = mgr.get_snapshot().await;
  let refs = manager
    .accounts
    .iter()
    .map(|account| ProxyGateAccountRef {
      account_id: proxy_gate_migration::account_id(account.provider_id.as_str(), &account.uuid),
      proxy_url: account.proxy_url.clone(),
    })
    .collect::<Vec<_>>();
  let diff = adapter.proxy_pool_diff(&refs);
  report.affected_account_ids = diff.affected_account_ids;
  report.baseline_confirmation_blocked = !report.affected_account_ids.is_empty();
  report.status = proxy_gate_migration::refreshed_status(&report);
  report.updated_at_ms = proxy_gate_migration::now_ms();
  proxy_gate_migration::save_report(&data_dir, &report)?;
  Ok(report)
}

#[tauri::command]
async fn get_proxy_gate_account_migration(
  app: AppHandle,
  plan_id: Option<String>,
  webview: tauri::Webview,
) -> Result<Option<ProxyGateMigrationReport>, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以读取 Proxy Gate 批量迁移状态".to_string());
  }
  let data_dir = safe_updater::resolve_data_dir(&app)?;
  proxy_gate_migration::load_report(&data_dir, plan_id.as_deref())
}

#[tauri::command]
async fn get_proxy_pool_diff(
  adapter: State<'_, ProxyGateAdapter>,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
) -> Result<ProxyPoolRevisionDiff, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以读取代理池周更摘要".to_string());
  }
  if !cfg!(windows) {
    return Err("代理池周更摘要目前仅支持 Windows 桌面版".to_string());
  }
  let accounts = mgr
    .get_snapshot()
    .await
    .accounts
    .into_iter()
    .map(|account| ProxyGateAccountRef {
      account_id: format!("{}:{}", account.provider_id.as_str(), account.uuid),
      proxy_url: account.proxy_url,
    })
    .collect::<Vec<_>>();
  let adapter = adapter.inner().clone();
  tokio::task::spawn_blocking(move || adapter.proxy_pool_diff(&accounts))
    .await
    .map_err(|error| format!("代理池周更检查任务中断: {error}"))
}

#[tauri::command]
async fn confirm_proxy_pool_revision(
  adapter: State<'_, ProxyGateAdapter>,
  mgr: State<'_, Arc<SessionManager>>,
  revision: String,
  webview: tauri::Webview,
) -> Result<ProxyPoolRevisionDiff, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以确认代理池 revision".to_string());
  }
  if !cfg!(windows) {
    return Err("代理池周更确认目前仅支持 Windows 桌面版".to_string());
  }
  let accounts = mgr
    .get_snapshot()
    .await
    .accounts
    .into_iter()
    .map(|account| ProxyGateAccountRef {
      account_id: format!("{}:{}", account.provider_id.as_str(), account.uuid),
      proxy_url: account.proxy_url,
    })
    .collect::<Vec<_>>();
  let adapter = adapter.inner().clone();
  tokio::task::spawn_blocking(move || adapter.confirm_proxy_pool_revision(&revision, &accounts))
    .await
    .map_err(|error| format!("代理池 revision 确认任务中断: {error}"))?
}

#[tauri::command]
async fn get_proxy_gate_status(
  adapter: State<'_, ProxyGateAdapter>,
  webview: tauri::Webview,
) -> Result<Option<ProxyGateStatus>, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以读取 Proxy Gate 状态".to_string());
  }
  if !cfg!(windows) {
    return Err("Proxy Gate 目前仅支持 Windows 桌面版".to_string());
  }
  adapter.status()
}

#[tauri::command]
async fn probe_proxy_gate_pool(
  adapter: State<'_, ProxyGateAdapter>,
  webview: tauri::Webview,
) -> Result<ProxyGateProbeSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以检测 Proxy Gate 代理池".to_string());
  }
  if !cfg!(windows) {
    return Err("Proxy Gate 目前仅支持 Windows 桌面版".to_string());
  }
  Ok(adapter.probe_pool())
}

#[tauri::command]
async fn start_proxy_gate(
  adapter: State<'_, ProxyGateAdapter>,
  webview: tauri::Webview,
) -> Result<ProxyGateSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以启动 Proxy Gate".to_string());
  }
  if !cfg!(windows) {
    return Err("Proxy Gate 目前仅支持 Windows 桌面版".to_string());
  }
  adapter.start()?;
  Ok(adapter.snapshot())
}

#[tauri::command]
async fn stop_proxy_gate(
  adapter: State<'_, ProxyGateAdapter>,
  webview: tauri::Webview,
) -> Result<ProxyGateSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以停止 Proxy Gate".to_string());
  }
  if !cfg!(windows) {
    return Err("Proxy Gate 目前仅支持 Windows 桌面版".to_string());
  }
  adapter.stop()?;
  Ok(adapter.snapshot())
}

#[tauri::command]
async fn set_proxy_gate_pool_source(
  adapter: State<'_, ProxyGateAdapter>,
  source_path: String,
  webview: tauri::Webview,
) -> Result<ProxyGateSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以修改 Proxy Gate 代理池来源".to_string());
  }
  if !cfg!(windows) {
    return Err("Proxy Gate 目前仅支持 Windows 桌面版".to_string());
  }
  adapter.set_pool_source(&source_path)?;
  Ok(adapter.snapshot())
}

#[tauri::command]
async fn assign_proxy_gate_account(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  adapter: State<'_, ProxyGateAdapter>,
  provider_id: String,
  uuid: String,
  account_alias: String,
  timezone: Option<String>,
  entry_id: String,
  webview: tauri::Webview,
) -> Result<ProxyGateSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以绑定 Proxy Gate".to_string());
  }
  if !cfg!(windows) {
    return Err("Proxy Gate 目前仅支持 Windows 桌面版".to_string());
  }
  #[cfg(windows)]
  {
    if adapter
      .snapshot()
      .assignments
      .iter()
      .any(|assignment| assignment.provider_id == provider_id && assignment.uuid == uuid)
    {
      return Err(
        "PROXY_GATE_BINDING_EXISTS: 账号已有 Gate 绑定，请刷新后使用条件原子重绑".to_string(),
      );
    }
    let assignment = adapter.assign(&provider_id, &uuid, &entry_id)?;
    if let Err(error) = adapter.start() {
      let _ = adapter.unassign(&provider_id, &uuid);
      return Err(format!("Proxy Gate 启动失败，已回滚绑定：{error}"));
    }
    if let Err(error) = mgr
      .update_account_settings(
        &app,
        &provider_id,
        &uuid,
        &account_alias,
        Some(&assignment.endpoint),
        timezone.as_deref(),
        None,
        None,
        None,
      )
      .await
    {
      let _ = adapter.unassign(&provider_id, &uuid);
      return Err(format!("账号代理保存失败，已回滚 Proxy Gate 绑定：{error}"));
    }
    Ok(adapter.snapshot())
  }
  #[cfg(not(windows))]
  {
    let _ = (
      app,
      mgr,
      adapter,
      provider_id,
      uuid,
      account_alias,
      timezone,
      entry_id,
      webview,
    );
    Err("Proxy Gate 目前仅支持 Windows 桌面版".to_string())
  }
}

#[tauri::command]
async fn rebind_proxy_gate_account(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  adapter: State<'_, ProxyGateAdapter>,
  provider_id: String,
  uuid: String,
  account_alias: String,
  timezone: Option<String>,
  entry_id: String,
  expected_pool_source_path: String,
  expected_pool_revision: String,
  expected_entry_id: String,
  expected_fingerprint: String,
  expected_port: u16,
  expected_endpoint: String,
  expected_target_fingerprint: String,
  webview: tauri::Webview,
) -> Result<ProxyGateSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以重绑 Proxy Gate".to_string());
  }
  if !cfg!(windows) {
    return Err("Proxy Gate 目前仅支持 Windows 桌面版".to_string());
  }
  #[cfg(windows)]
  {
    if entry_id.trim().is_empty()
      || expected_pool_source_path.trim().is_empty()
      || expected_pool_revision.trim().is_empty()
      || expected_entry_id.trim().is_empty()
      || expected_fingerprint.trim().is_empty()
      || expected_target_fingerprint.trim().is_empty()
      || expected_port == 0
    {
      return Err("PROXY_GATE_REBIND_PRECONDITION_MISSING: 重绑前置条件不完整".to_string());
    }
    let current = mgr.get_snapshot().await;
    let account = current
      .accounts
      .iter()
      .find(|account| account.provider_id.as_str() == provider_id && account.uuid == uuid)
      .cloned()
      .ok_or_else(|| "未找到匹配的账号记录".to_string())?;
    let normalized_expected_endpoint = normalized_loopback_http_endpoint(&expected_endpoint)
      .ok_or_else(|| "预期 Gate 本地端点格式无效".to_string())?;
    if account
      .proxy_url
      .as_deref()
      .and_then(normalized_loopback_http_endpoint)
      .as_deref()
      != Some(normalized_expected_endpoint.as_str())
    {
      return Err(
        "PROXY_GATE_ACCOUNT_ENDPOINT_CHANGED: 账号当前代理端点已变化，请刷新后重试".to_string(),
      );
    }
    adapter.require_assignment_precondition_capability()?;
    mgr
      .update_account_settings(
        &app,
        &provider_id,
        &uuid,
        &account_alias,
        Some(&normalized_expected_endpoint),
        timezone.as_deref(),
        None,
        None,
        None,
      )
      .await?;
    let precondition = ProxyGateReassignPrecondition {
      pool_source_path: expected_pool_source_path,
      pool_revision: expected_pool_revision,
      entry_id: expected_entry_id,
      fingerprint: expected_fingerprint,
      port: expected_port,
    };
    match adapter.reassign(&provider_id, &uuid, &entry_id, &precondition) {
      Ok(assignment) => {
        let snapshot = adapter.snapshot();
        if assignment.entry_id == entry_id
          && assignment.fingerprint == expected_target_fingerprint
          && assignment.port == expected_port
          && assignment.endpoint.trim_end_matches('/')
            == normalized_expected_endpoint.trim_end_matches('/')
          && proxy_gate_assignment_matches(
            &snapshot,
            &provider_id,
            &uuid,
            &assignment.entry_id,
            &assignment.fingerprint,
            expected_port,
            &normalized_expected_endpoint,
          )
        {
          Ok(snapshot)
        } else {
          Err(
                        "PROXY_GATE_REBIND_RECONCILE_PENDING: Gate 已返回绑定结果，但快照尚未反映新绑定；请重新诊断"
                            .to_string(),
                    )
        }
      }
      Err(error) => {
        let snapshot = adapter.snapshot();
        if proxy_gate_assignment_matches(
          &snapshot,
          &provider_id,
          &uuid,
          entry_id.trim(),
          &expected_target_fingerprint,
          expected_port,
          &normalized_expected_endpoint,
        ) {
          return Ok(snapshot);
        }
        let old_binding_unchanged = proxy_gate_assignment_fields_match(
          &snapshot,
          &provider_id,
          &uuid,
          &precondition.entry_id,
          &precondition.fingerprint,
          precondition.port,
          &normalized_expected_endpoint,
        );
        if old_binding_unchanged {
          let rollback_result = mgr
            .update_account_settings(
              &app,
              &provider_id,
              &uuid,
              &account.alias,
              Some(&normalized_expected_endpoint),
              Some(account.timezone.as_deref().unwrap_or("")),
              None,
              None,
              None,
            )
            .await;
          if let Err(rollback_error) = rollback_result {
            return Err(format!("{error}；账号备注/时区回滚失败：{rollback_error}"));
          }
          Err(error)
        } else {
          Err(format!(
                        "{error}；PROXY_GATE_REBIND_RECONCILE_UNKNOWN: Gate 快照既不是旧绑定也不是完整目标绑定，已停止自动处理；请重新诊断"
                    ))
        }
      }
    }
  }
  #[cfg(not(windows))]
  {
    let _ = (
      app,
      mgr,
      adapter,
      provider_id,
      uuid,
      account_alias,
      timezone,
      entry_id,
      expected_pool_source_path,
      expected_pool_revision,
      expected_entry_id,
      expected_fingerprint,
      expected_port,
      expected_endpoint,
      expected_target_fingerprint,
      webview,
    );
    Err("Proxy Gate 目前仅支持 Windows 桌面版".to_string())
  }
}

#[tauri::command]
async fn unassign_proxy_gate_account(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  adapter: State<'_, ProxyGateAdapter>,
  provider_id: String,
  uuid: String,
  webview: tauri::Webview,
) -> Result<ProxyGateSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以解除 Proxy Gate 绑定".to_string());
  }
  if !cfg!(windows) {
    return Err("Proxy Gate 目前仅支持 Windows 桌面版".to_string());
  }
  #[cfg(windows)]
  {
    adapter.unassign(&provider_id, &uuid)?;
    mgr
      .update_account_settings(
        &app,
        &provider_id,
        &uuid,
        "",
        Some(""),
        None,
        Some(""),
        None,
        None,
      )
      .await?;
    Ok(adapter.snapshot())
  }
  #[cfg(not(windows))]
  {
    let _ = (app, mgr, adapter, provider_id, uuid);
    Err("Proxy Gate 目前仅支持 Windows 桌面版".to_string())
  }
}

#[tauri::command]
async fn cleanup_orphan_proxy_gate_binding(
  mgr: State<'_, Arc<SessionManager>>,
  adapter: State<'_, ProxyGateAdapter>,
  account_id: String,
  expected_entry_id: String,
  expected_fingerprint: String,
  expected_port: u16,
  expected_endpoint: String,
  expected_instance_id: String,
  confirmed: bool,
  webview: tauri::Webview,
) -> Result<ProxyGateOrphanCleanupResult, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以清理 Proxy Gate 孤立绑定".to_string());
  }
  if !cfg!(windows) {
    return Err("Proxy Gate 目前仅支持 Windows 桌面版".to_string());
  }
  if !confirmed {
    return Err("PROXY_GATE_ORPHAN_CONFIRMATION_REQUIRED: 必须明确确认后才能清理".to_string());
  }
  let account_id = account_id.trim().to_string();
  let (provider_id, uuid) = account_id
    .split_once(':')
    .filter(|(provider, uuid)| {
      !provider.trim().is_empty() && !uuid.trim().is_empty() && !uuid.contains(':')
    })
    .ok_or_else(|| "accountId 必须是 provider:uuid 格式".to_string())?;
  let normalized_account_id = format!("{}:{}", provider_id.trim().to_lowercase(), uuid.trim());
  if normalized_account_id != account_id {
    return Err("accountId 必须使用规范的小写 provider:uuid 格式".to_string());
  }
  let accounts = mgr.get_snapshot().await.accounts;
  if accounts.iter().any(|account| {
    format!("{}:{}", account.provider_id.as_str(), account.uuid) == normalized_account_id
  }) {
    return Err(
      "PROXY_GATE_ORPHAN_ACCOUNT_EXISTS: 该 accountId 仍存在于账号库，已拒绝清理".to_string(),
    );
  }
  let expected = ProxyGateOrphanCleanupExpectation {
    account_id: normalized_account_id,
    entry_id: expected_entry_id,
    fingerprint: expected_fingerprint,
    port: expected_port,
    endpoint: expected_endpoint,
    control_instance_id: expected_instance_id,
  };
  let adapter = adapter.inner().clone();
  tokio::task::spawn_blocking(move || adapter.cleanup_orphan(&expected))
    .await
    .map_err(|error| format!("孤儿绑定清理任务中断: {error}"))?
}

#[tauri::command]
async fn reload_account(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  provider_id: String,
  uuid: String,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以刷新账号".to_string());
  }
  mgr.reload_account(&app, &provider_id, &uuid).await
}

#[tauri::command]
async fn clear_account_data(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  provider_id: String,
  uuid: String,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以清理账号缓存".to_string());
  }
  mgr.clear_account_data(&app, &provider_id, &uuid).await
}

#[tauri::command]
async fn update_app_settings(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  minimize_to_tray: bool,
  global_shortcut: String,
  auto_approve: Option<bool>,
  isolate_same_proxy_keep_alive: Option<bool>,
  max_warm_desktop_views: Option<u8>,
  idle_reclaim_mins: Option<u16>,
  silent_sync_interval_mins: Option<u16>,
  enable_protocol_transport: Option<bool>,
  ui_zoom_percent: Option<u16>,
  reply_notification_enabled: Option<bool>,
  reply_sound_enabled: Option<bool>,
  reply_sound_preset: Option<String>,
  reply_sound_volume: Option<u8>,
  reply_sound_custom_name: Option<String>,
  reply_sound_custom_data_url: Option<String>,
  clear_reply_sound_custom: Option<bool>,
  notify_only_when_background: Option<bool>,
  download_directory: Option<String>,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以修改应用设置".to_string());
  }
  mgr
    .update_app_settings(
      &app,
      minimize_to_tray,
      &global_shortcut,
      auto_approve,
      isolate_same_proxy_keep_alive,
      max_warm_desktop_views,
      idle_reclaim_mins,
      silent_sync_interval_mins,
      enable_protocol_transport,
      ui_zoom_percent,
      reply_notification_enabled,
      reply_sound_enabled,
      reply_sound_preset,
      reply_sound_volume,
      reply_sound_custom_name,
      reply_sound_custom_data_url,
      clear_reply_sound_custom,
      notify_only_when_background,
      download_directory,
    )
    .await
}

#[tauri::command]
async fn test_reply_notification(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  enable_popup: bool,
  enable_sound: bool,
) -> Result<(), String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以测试通知".to_string());
  }
  mgr
    .test_reply_notification(&app, enable_popup, enable_sound)
    .await
}

#[tauri::command]
async fn switch_direct_chat_topic(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  provider_id: String,
  uuid: String,
  topic_id: String,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以切换对话话题".to_string());
  }
  mgr
    .switch_direct_chat_topic(&app, &provider_id, &uuid, &topic_id)
    .await
}

#[tauri::command]
async fn delete_direct_chat_topic(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  provider_id: String,
  uuid: String,
  topic_id: String,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以删除历史话题".to_string());
  }
  mgr
    .delete_direct_chat_topic(&app, &provider_id, &uuid, &topic_id)
    .await
}

#[tauri::command]
async fn save_prompt_template(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  id: Option<String>,
  shortcut: String,
  title: String,
  content: String,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以保存提示词模板".to_string());
  }
  mgr
    .save_prompt_template(&app, id.as_deref(), &shortcut, &title, &content)
    .await
}

#[tauri::command]
async fn delete_prompt_template(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  id: String,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以删除提示词模板".to_string());
  }
  mgr.delete_prompt_template(&app, &id).await
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn upsert_note(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  id: Option<String>,
  title: String,
  content: String,
  tags: Vec<String>,
  pinned: bool,
  source_label: Option<String>,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以保存笔记".to_string());
  }
  mgr
    .upsert_note(
      &app,
      id.as_deref(),
      &title,
      &content,
      tags,
      pinned,
      source_label.as_deref(),
    )
    .await
}

#[tauri::command]
async fn delete_note(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  note_id: String,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以删除笔记".to_string());
  }
  mgr.delete_note(&app, &note_id).await
}

#[tauri::command]
async fn set_ai_note_access(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  enabled: bool,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以切换 AI 笔记本权限".to_string());
  }
  mgr.set_ai_note_access(&app, enabled).await
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn resolve_ai_note_action(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  scope: String,
  target_id: String,
  msg_id: String,
  action_id: String,
  approve: bool,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以处理 AI 笔记请求".to_string());
  }
  mgr
    .resolve_ai_note_action(&app, &scope, &target_id, &msg_id, &action_id, approve)
    .await
}

#[tauri::command]
async fn undo_ai_note_action(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  scope: String,
  target_id: String,
  msg_id: String,
  action_id: String,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以撤销 AI 笔记操作".to_string());
  }
  mgr
    .undo_ai_note_action(&app, &scope, &target_id, &msg_id, &action_id)
    .await
}

#[tauri::command]
async fn export_note_markdown(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  note_id: String,
) -> Result<session_manager::ExportChatMarkdownResponse, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以导出笔记".to_string());
  }
  mgr.export_note_markdown(&app, &note_id).await
}

#[tauri::command]
async fn add_custom_provider(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  name: String,
  short_name: Option<String>,
  entry_url: String,
  allowed_hosts: Option<Vec<String>>,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以添加自定义站点".to_string());
  }
  mgr
    .add_custom_provider(
      &app,
      &name,
      short_name.as_deref(),
      &entry_url,
      allowed_hosts.unwrap_or_default(),
    )
    .await
}

#[tauri::command]
async fn delete_custom_provider(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  provider_id: String,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以删除自定义站点".to_string());
  }
  mgr.delete_custom_provider(&app, &provider_id).await
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct BrowserBridgeUpdateResponse {
  snapshot: ManagerSnapshot,
  status: BrowserBridgeStatus,
}

#[tauri::command]
async fn get_browser_bridge_status(
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
) -> Result<BrowserBridgeStatus, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以查看浏览器伴侣状态".to_string());
  }
  #[cfg(desktop)]
  {
    Ok(mgr.get_browser_bridge_status().await)
  }
  #[cfg(not(desktop))]
  {
    let _ = mgr;
    Ok(BrowserBridgeStatus {
      supported: false,
      enabled: false,
      running: false,
      port: storage::DEFAULT_BROWSER_BRIDGE_PORT,
      connected_clients: 0,
      last_error: None,
      extension_dir: None,
    })
  }
}

#[tauri::command]
async fn update_browser_bridge_config(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  enabled: bool,
  port: u16,
  max_agent_steps: u8,
  require_approval_for_sensitive: bool,
  regenerate_token: Option<bool>,
) -> Result<BrowserBridgeUpdateResponse, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以配置浏览器伴侣".to_string());
  }
  #[cfg(desktop)]
  {
    let (snapshot, status) = mgr
      .update_browser_bridge_config(
        &app,
        enabled,
        port,
        max_agent_steps,
        require_approval_for_sensitive,
        regenerate_token.unwrap_or(false),
      )
      .await?;
    Ok(BrowserBridgeUpdateResponse { snapshot, status })
  }
  #[cfg(not(desktop))]
  {
    let _ = (app, mgr, enabled, port, max_agent_steps, require_approval_for_sensitive, regenerate_token);
    Err("浏览器伴侣仅支持桌面端".to_string())
  }
}

#[tauri::command]
async fn open_browser_extension_dir(
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
) -> Result<String, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以打开浏览器扩展目录".to_string());
  }
  #[cfg(desktop)]
  {
    mgr.open_browser_extension_dir().await
  }
  #[cfg(not(desktop))]
  {
    let _ = mgr;
    Err("浏览器伴侣仅支持桌面端".to_string())
  }
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct ImChannelSaveResponse {
  snapshot: ManagerSnapshot,
  statuses: Vec<ImChannelRuntimeStatus>,
}

#[tauri::command]
async fn get_im_channel_statuses(
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
) -> Result<Vec<ImChannelRuntimeStatus>, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以查看消息通道状态".to_string());
  }
  #[cfg(desktop)]
  {
    Ok(mgr.get_im_channel_statuses().await)
  }
  #[cfg(not(desktop))]
  {
    let _ = mgr;
    Ok(Vec::new())
  }
}

#[tauri::command]
async fn save_im_channel(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  channel: ImChannelConfig,
) -> Result<ImChannelSaveResponse, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以保存消息通道配置".to_string());
  }
  #[cfg(desktop)]
  {
    let (snapshot, statuses) = mgr.save_im_channel(&app, channel).await?;
    Ok(ImChannelSaveResponse { snapshot, statuses })
  }
  #[cfg(not(desktop))]
  {
    let _ = (app, mgr, channel);
    Err("外部消息通道仅支持桌面端".to_string())
  }
}

#[tauri::command]
async fn delete_im_channel(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  channel_id: String,
) -> Result<ImChannelSaveResponse, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以删除消息通道".to_string());
  }
  #[cfg(desktop)]
  {
    let (snapshot, statuses) = mgr.delete_im_channel(&app, channel_id).await?;
    Ok(ImChannelSaveResponse { snapshot, statuses })
  }
  #[cfg(not(desktop))]
  {
    let _ = (app, mgr, channel_id);
    Err("外部消息通道仅支持桌面端".to_string())
  }
}

#[tauri::command]
async fn start_wechat_ilink_qr_login(
  webview: tauri::Webview,
  base_url: Option<String>,
) -> Result<ImWechatQrStartResult, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以发起微信扫码绑定".to_string());
  }
  #[cfg(desktop)]
  {
    crate::im_channel::start_wechat_qr_login(
      base_url
        .as_deref()
        .unwrap_or(storage::DEFAULT_WECHAT_ILINK_BASE_URL),
    )
    .await
  }
  #[cfg(not(desktop))]
  {
    let _ = base_url;
    Err("微信 iLink 通道仅支持桌面端".to_string())
  }
}

#[tauri::command]
async fn poll_wechat_ilink_qr_login(
  webview: tauri::Webview,
  base_url: Option<String>,
  qrcode: String,
) -> Result<ImWechatQrPollResult, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以轮询微信扫码状态".to_string());
  }
  #[cfg(desktop)]
  {
    crate::im_channel::poll_wechat_qr_login(
      base_url
        .as_deref()
        .unwrap_or(storage::DEFAULT_WECHAT_ILINK_BASE_URL),
      &qrcode,
    )
    .await
  }
  #[cfg(not(desktop))]
  {
    let _ = (base_url, qrcode);
    Err("微信 iLink 通道仅支持桌面端".to_string())
  }
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn update_cloud_sync_config(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  config: CloudSyncRequestConfig,
  sync_passphrase: String,
  auto_sync_enabled: bool,
  auto_pull_on_startup: bool,
  auto_push_on_auth: bool,
  auto_pull_on_resume: bool,
  auto_push_interval_mins: u16,
  auto_include_proxy: bool,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以配置云端自动同步".to_string());
  }
  mgr
    .update_cloud_sync_config(
      &app,
      config,
      &sync_passphrase,
      auto_sync_enabled,
      auto_pull_on_startup,
      auto_push_on_auth,
      auto_pull_on_resume,
      auto_push_interval_mins,
      auto_include_proxy,
    )
    .await
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn export_cloud_sync_config_qr(
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  config: CloudSyncRequestConfig,
  sync_passphrase: String,
  auto_sync_enabled: bool,
  auto_pull_on_startup: bool,
  auto_push_on_auth: bool,
  auto_pull_on_resume: bool,
  auto_push_interval_mins: u16,
  auto_include_proxy: bool,
) -> Result<CloudSyncConfigQrResult, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以生成云同步配置码".to_string());
  }
  mgr
    .export_cloud_sync_config_qr(
      config,
      sync_passphrase,
      auto_sync_enabled,
      auto_pull_on_startup,
      auto_push_on_auth,
      auto_pull_on_resume,
      auto_push_interval_mins,
      auto_include_proxy,
    )
    .await
}

#[tauri::command]
async fn import_cloud_sync_config_uri(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  config_uri: String,
  pull_now: Option<bool>,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以导入云同步配置码".to_string());
  }
  mgr
    .import_cloud_sync_config_uri(&app, config_uri, pull_now.unwrap_or(true))
    .await
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn update_webdav_auto_sync(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  url: String,
  username: String,
  password: String,
  filename: Option<String>,
  sync_passphrase: String,
  auto_sync_enabled: bool,
  auto_pull_on_startup: bool,
  auto_push_interval_mins: u16,
  auto_include_proxy: bool,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以配置 WebDAV 自动同步".to_string());
  }
  mgr
    .update_webdav_auto_sync(
      &app,
      &url,
      &username,
      &password,
      filename.as_deref(),
      &sync_passphrase,
      auto_sync_enabled,
      auto_pull_on_startup,
      auto_push_interval_mins,
      auto_include_proxy,
    )
    .await
}

#[tauri::command]
async fn export_sync_bundle(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  passphrase: String,
  include_proxy: Option<bool>,
  account_keys: Option<Vec<String>>,
) -> Result<ExportSyncBundleResponse, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以导出同步备份".to_string());
  }
  mgr
    .export_sync_bundle(
      &app,
      passphrase,
      include_proxy.unwrap_or(false),
      account_keys,
    )
    .await
}

#[tauri::command]
async fn import_sync_bundle(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  bundle_json: String,
  passphrase: String,
  include_proxy: Option<bool>,
) -> Result<ImportSyncBundleResponse, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以导入同步备份".to_string());
  }
  mgr
    .import_sync_bundle(
      &app,
      bundle_json,
      passphrase,
      include_proxy.unwrap_or(false),
    )
    .await
}

#[tauri::command]
async fn start_lan_sync_share(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  passphrase: Option<String>,
  include_proxy: Option<bool>,
  account_keys: Option<Vec<String>>,
) -> Result<LanSyncShareInfo, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以开启局域网同步".to_string());
  }
  mgr
    .start_lan_sync_share(
      &app,
      passphrase,
      include_proxy.unwrap_or(false),
      account_keys,
    )
    .await
}

#[tauri::command]
async fn start_relay_sync_share(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  relay_url: Option<String>,
  include_proxy: Option<bool>,
  account_keys: Option<Vec<String>>,
) -> Result<LanSyncShareInfo, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以开启加密中转同步".to_string());
  }
  mgr
    .start_relay_sync_share(
      &app,
      relay_url,
      include_proxy.unwrap_or(false),
      account_keys,
    )
    .await
}

#[tauri::command]
async fn stop_lan_sync_share(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
) -> Result<(), String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以停止同步共享".to_string());
  }
  mgr.stop_lan_sync_share(&app).await
}

#[tauri::command]
async fn pull_lan_sync_share(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  address: String,
  passphrase: String,
  include_proxy: Option<bool>,
) -> Result<ImportSyncBundleResponse, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以拉取局域网同步".to_string());
  }
  mgr
    .pull_lan_sync_share(&app, address, passphrase, include_proxy.unwrap_or(false))
    .await
}

#[tauri::command]
async fn scan_sync_qr_code(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
) -> Result<ScanQrResult, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以调用扫码同步".to_string());
  }
  mgr.scan_sync_qr_code(&app).await
}

#[tauri::command]
async fn test_cloud_sync(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  config: CloudSyncRequestConfig,
) -> Result<CloudSyncTestResult, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以测试云端同步".to_string());
  }
  mgr.test_cloud_sync(&app, config).await
}

#[tauri::command]
async fn push_cloud_sync(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  config: CloudSyncRequestConfig,
  passphrase: String,
  include_proxy: Option<bool>,
  account_keys: Option<Vec<String>>,
) -> Result<CloudSyncPushResult, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以上传云端同步".to_string());
  }
  mgr
    .push_cloud_sync(
      &app,
      config,
      passphrase,
      include_proxy.unwrap_or(false),
      account_keys,
    )
    .await
}

#[tauri::command]
async fn pull_cloud_sync(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  config: CloudSyncRequestConfig,
  passphrase: String,
  include_proxy: Option<bool>,
) -> Result<ImportSyncBundleResponse, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以拉取云端同步".to_string());
  }
  mgr
    .pull_cloud_sync(&app, config, passphrase, include_proxy.unwrap_or(false))
    .await
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn self_hosted_sync_auth(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  url: String,
  username: String,
  password: String,
  invite_code: Option<String>,
  sync_passphrase: String,
  is_register: bool,
  sync_realtime_enabled: Option<bool>,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以登录自建同步服务".to_string());
  }
  mgr
    .self_hosted_sync_auth(
      &app,
      url,
      username,
      password,
      invite_code,
      sync_passphrase,
      is_register,
      sync_realtime_enabled.unwrap_or(true),
    )
    .await
}

#[tauri::command]
async fn self_hosted_sync_list_devices(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
) -> Result<Vec<self_hosted_sync::SelfHostedDeviceInfo>, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以查看已登录设备".to_string());
  }
  mgr.self_hosted_sync_list_devices(&app).await
}

#[tauri::command]
async fn self_hosted_sync_revoke_device(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  device_id: String,
) -> Result<Vec<self_hosted_sync::SelfHostedDeviceInfo>, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以踢出同步设备".to_string());
  }
  mgr.self_hosted_sync_revoke_device(&app, &device_id).await
}

#[tauri::command]
async fn self_hosted_sync_logout(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以退出自建同步登录".to_string());
  }
  mgr.self_hosted_sync_logout(&app).await
}

#[tauri::command]
async fn self_hosted_sync_pull_events_now(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以拉取实时消息".to_string());
  }
  mgr.self_hosted_sync_pull_events_now(&app).await
}

#[tauri::command]
async fn test_webdav_sync(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  url: String,
  username: String,
  password: String,
  filename: Option<String>,
) -> Result<WebDavTestResult, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以测试 WebDAV 同步".to_string());
  }
  mgr
    .test_webdav_sync(&app, url, username, password, filename)
    .await
}

#[tauri::command]
async fn push_webdav_sync(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  url: String,
  username: String,
  password: String,
  filename: Option<String>,
  passphrase: String,
  include_proxy: Option<bool>,
  account_keys: Option<Vec<String>>,
) -> Result<WebDavPushResult, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以上传 WebDAV 同步".to_string());
  }
  mgr
    .push_webdav_sync(
      &app,
      url,
      username,
      password,
      filename,
      passphrase,
      include_proxy.unwrap_or(false),
      account_keys,
    )
    .await
}

#[tauri::command]
async fn pull_webdav_sync(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  url: String,
  username: String,
  password: String,
  filename: Option<String>,
  passphrase: String,
  include_proxy: Option<bool>,
) -> Result<ImportSyncBundleResponse, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以拉取 WebDAV 同步".to_string());
  }
  mgr
    .pull_webdav_sync(
      &app,
      url,
      username,
      password,
      filename,
      passphrase,
      include_proxy.unwrap_or(false),
    )
    .await
}

#[tauri::command]
async fn select_group_chat(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  group_id: Option<String>,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以切换群聊".to_string());
  }
  mgr.select_group_chat(&app, group_id).await
}

#[tauri::command]
async fn create_group_chat(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  name: String,
  members: Vec<AccountKey>,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以创建群聊".to_string());
  }
  mgr.create_group_chat(&app, name, members).await
}

#[tauri::command]
async fn update_group_chat(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  group_id: String,
  name: String,
  members: Vec<AccountKey>,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以编辑群聊".to_string());
  }
  mgr.update_group_chat(&app, group_id, name, members).await
}

#[tauri::command]
async fn delete_group_chat(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  group_id: String,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以删除群聊".to_string());
  }
  mgr.delete_group_chat(&app, group_id).await
}

#[tauri::command]
async fn send_group_message(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  group_id: String,
  content: String,
  target_members: Option<Vec<AccountKey>>,
  auto_channels: Option<Vec<String>>,
  attachments: Option<Vec<crate::protocol_client::DirectUploadAttachment>>,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以发送群聊消息".to_string());
  }
  mgr
    .send_group_message(&app, group_id, content, target_members, auto_channels, attachments)
    .await
}

#[tauri::command]
async fn retry_group_message(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  group_id: String,
  msg_id: String,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以重试群聊消息".to_string());
  }
  mgr.retry_group_message(&app, group_id, msg_id).await
}

#[tauri::command]
async fn resolve_group_approval(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  group_id: String,
  msg_id: String,
  decision: String,
  input_text: Option<String>,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以处理群聊授权".to_string());
  }
  mgr
    .resolve_group_approval(&app, group_id, msg_id, decision, input_text)
    .await
}

#[tauri::command]
async fn load_cached_media(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  cache_file: String,
) -> Result<CachedMediaPayload, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以读取媒体缓存".to_string());
  }
  mgr.load_cached_media(&app, cache_file).await
}

#[tauri::command]
async fn save_cached_media_to_downloads(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  cache_file: String,
  suggested_name: Option<String>,
) -> Result<String, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以保存附件".to_string());
  }
  mgr
    .save_cached_media_to_downloads(&app, cache_file, suggested_name)
    .await
}

#[tauri::command]
async fn sync_group_message_reply(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  group_id: String,
  msg_id: String,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以同步群聊回复".to_string());
  }
  mgr.sync_group_message_reply(&app, group_id, msg_id).await
}

#[tauri::command]
async fn clear_group_messages(
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  group_id: String,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以清空群聊记录".to_string());
  }
  mgr.clear_group_messages(group_id).await
}

#[tauri::command]
async fn start_group_new_topic(
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  group_id: String,
  keep_shared_context: bool,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以开启新话题".to_string());
  }
  mgr
    .start_group_new_topic(group_id, keep_shared_context)
    .await
}

#[tauri::command]
async fn update_group_knowledge(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  group_id: String,
  shared_context: String,
  shared_skills: Vec<GroupSharedSkill>,
  member_roles: Vec<GroupMemberRole>,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以保存群聊知识配置".to_string());
  }
  let snap = mgr
    .update_group_knowledge(group_id.clone(), shared_context, shared_skills, member_roles)
    .await?;
  mgr.enqueue_group_upsert_by_id(&app, &group_id).await;
  Ok(snap)
}

#[tauri::command]
async fn append_group_shared_context(
  app: AppHandle,
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  group_id: String,
  snippet: String,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以沉淀群聊上下文".to_string());
  }
  let snap = mgr
    .append_group_shared_context(group_id.clone(), snippet)
    .await?;
  mgr.enqueue_group_upsert_by_id(&app, &group_id).await;
  Ok(snap)
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn upsert_external_agent(
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  id: Option<String>,
  kind: ExternalAgentKind,
  name: String,
  base_url: String,
  api_key: String,
  model: String,
  command: String,
  args: Vec<String>,
  workdir: Option<String>,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以管理 API / CLI 成员".to_string());
  }
  mgr
    .upsert_external_agent(
      id, kind, name, base_url, api_key, model, command, args, workdir,
    )
    .await
}

#[tauri::command]
async fn delete_external_agent(
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  id: String,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以删除 API / CLI 成员".to_string());
  }
  mgr.delete_external_agent(id).await
}

#[tauri::command]
async fn update_group_workflow(
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  group_id: String,
  workflow_mode: GroupWorkflowMode,
  max_relay_hops: u8,
  commander: Option<AccountKey>,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以修改协作模式".to_string());
  }
  mgr
    .update_group_workflow(group_id, workflow_mode, max_relay_hops, commander)
    .await
}

#[tauri::command]
async fn reset_group_thread_binding(
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  group_id: String,
  member: AccountKey,
) -> Result<ManagerSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以重置成员绑定会话".to_string());
  }
  mgr.reset_group_thread_binding(group_id, member).await
}

#[tauri::command]
async fn get_site_adapters(
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
) -> Result<SiteAdaptersSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以查看站点适配规则".to_string());
  }
  Ok(mgr.get_site_adapters().await)
}

#[tauri::command]
async fn save_site_adapter_overrides(
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
  raw_json: String,
) -> Result<SiteAdaptersSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以保存站点适配规则".to_string());
  }
  mgr.save_site_adapter_overrides(raw_json).await
}

#[tauri::command]
async fn reset_site_adapter_overrides(
  mgr: State<'_, Arc<SessionManager>>,
  webview: tauri::Webview,
) -> Result<SiteAdaptersSnapshot, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以重置站点适配规则".to_string());
  }
  mgr.reset_site_adapter_overrides().await
}

#[tauri::command]
async fn check_for_updates(app: AppHandle) -> Result<UpdateCheckResult, String> {
  updater::check_for_updates(&app).await
}

#[tauri::command]
async fn download_and_install_update(
  app: AppHandle,
  request: InstallUpdateRequest,
) -> Result<InstallUpdateOutcome, String> {
  updater::download_and_install_update(&app, request).await
}

#[tauri::command]
async fn list_update_backups(
  updater: State<'_, SafeUpdater>,
  webview: tauri::Webview,
) -> Result<Vec<UpdateBackupInfo>, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以读取更新备份".to_string());
  }
  if !cfg!(target_os = "windows") {
    return Err("更新备份与恢复目前仅支持 Windows 桌面版".to_string());
  }
  let updater = updater.inner().clone();
  tokio::task::spawn_blocking(move || updater.list_backups())
    .await
    .map_err(|error| format!("读取更新备份任务中断: {error}"))?
}

#[tauri::command]
async fn verify_update_backup(
  updater: State<'_, SafeUpdater>,
  webview: tauri::Webview,
  backup_id: String,
) -> Result<UpdateBackupInfo, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以校验更新备份".to_string());
  }
  if !cfg!(target_os = "windows") {
    return Err("更新备份与恢复目前仅支持 Windows 桌面版".to_string());
  }
  let updater = updater.inner().clone();
  tokio::task::spawn_blocking(move || updater.verify_backup(&backup_id))
    .await
    .map_err(|error| format!("校验更新备份任务中断: {error}"))?
}

#[tauri::command]
async fn schedule_update_restore(
  app: AppHandle,
  updater: State<'_, SafeUpdater>,
  adapter: State<'_, ProxyGateAdapter>,
  webview: tauri::Webview,
  backup_id: String,
) -> Result<UpdateBackupInfo, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以安排更新恢复".to_string());
  }
  if !cfg!(target_os = "windows") {
    return Err("更新备份与恢复目前仅支持 Windows 桌面版".to_string());
  }
  let updater = updater.inner().clone();
  let updater_for_plan = updater.clone();
  let data_dir = safe_updater::resolve_data_dir(&app)?;
  let _migration_operation = proxy_gate_migration::try_acquire_operation(&data_dir)?;
  let backup_id_for_verify = backup_id.clone();
  let verified = tokio::task::spawn_blocking(move || updater.verify_backup(&backup_id_for_verify))
    .await
    .map_err(|error| format!("校验更新备份任务中断: {error}"))??;

  let adapter = adapter.inner().clone();
  let gate_was_running = adapter.is_running();
  let adapter_for_stop = adapter.clone();
  tokio::task::spawn_blocking(move || adapter_for_stop.stop())
    .await
    .map_err(|error| format!("停止 Proxy Gate 任务中断: {error}"))??;

  let plan_result = match tokio::task::spawn_blocking(move || {
    updater_for_plan.schedule_restore(&backup_id, gate_was_running)
  })
  .await
  {
    Ok(result) => result,
    Err(error) => Err(format!("写入恢复计划任务中断: {error}")),
  };
  if let Err(error) = plan_result {
    let restart_result = if gate_was_running {
      let adapter_for_restart = adapter.clone();
      match tokio::task::spawn_blocking(move || adapter_for_restart.start()).await {
        Ok(result) => result,
        Err(join_error) => Err(format!("重新启动 Proxy Gate 任务中断: {join_error}")),
      }
    } else {
      Ok(())
    };
    return match restart_result {
      Ok(()) if gate_was_running => {
        Err(format!("写入恢复计划失败，已重新启动 Proxy Gate：{error}"))
      }
      Ok(()) => Err(format!("写入恢复计划失败，Proxy Gate 保持停止：{error}")),
      Err(restart_error) => Err(format!(
        "写入恢复计划失败，Proxy Gate 也未能重新启动：{error}；{restart_error}"
      )),
    };
  }

  let app_for_exit = app.clone();
  tauri::async_runtime::spawn(async move {
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    app_for_exit.exit(0);
  });
  Ok(verified)
}

#[tauri::command]
async fn open_external_url(app: AppHandle, url: String) -> Result<(), String> {
  updater::open_external_url(&app, &url).await
}

#[tauri::command]
async fn get_community_qr(force: Option<bool>) -> Result<updater::CommunityQrInfo, String> {
  updater::fetch_community_qr(force.unwrap_or(false)).await
}

#[tauri::command]
async fn window_control(
  app: AppHandle,
  webview: tauri::Webview,
  action: String,
) -> Result<(), String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以控制主窗口".to_string());
  }
  #[cfg(desktop)]
  {
    let Some(win) = app.get_window("main") else {
      return Ok(());
    };
    match action.as_str() {
      "start_dragging" => {
        win
          .start_dragging()
          .map_err(|e| format!("窗口拖拽失败: {e}"))?;
      }
      "minimize" => {
        win.minimize().map_err(|e| format!("最小化失败: {e}"))?;
      }
      "toggle_maximize" => {
        let max = win.is_maximized().unwrap_or(false);
        if max {
          win.unmaximize().map_err(|e| format!("还原窗口失败: {e}"))?;
        } else {
          win.maximize().map_err(|e| format!("最大化失败: {e}"))?;
        }
      }
      "close" => {
        win.close().map_err(|e| format!("关闭窗口失败: {e}"))?;
      }
      _ => {}
    }
  }
  #[cfg(not(desktop))]
  let _ = (app, action);
  Ok(())
}

#[cfg(desktop)]
fn resolve_default_app_data_dir() -> Option<std::path::PathBuf> {
  #[cfg(target_os = "macos")]
  {
    return std::env::var_os("HOME").map(|home| {
      std::path::PathBuf::from(home)
        .join("Library")
        .join("Application Support")
        .join("com.ldjx.accountmanager")
    });
  }
  #[cfg(windows)]
  {
    return std::env::var_os("APPDATA")
      .map(|appdata| std::path::PathBuf::from(appdata).join("com.ldjx.accountmanager"));
  }
  #[cfg(all(not(target_os = "macos"), not(windows)))]
  {
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
      return Some(std::path::PathBuf::from(xdg).join("com.ldjx.accountmanager"));
    }
    std::env::var_os("HOME").map(|home| {
      std::path::PathBuf::from(home)
        .join(".local")
        .join("share")
        .join("com.ldjx.accountmanager")
    })
  }
}

#[cfg(desktop)]
fn try_forward_cue_callback_from_cli() -> bool {
  use std::io::Write;

  let mut args = std::env::args().skip(1);
  let mut callback_url: Option<String> = None;
  while let Some(arg) = args.next() {
    if arg == "--cue-callback" {
      callback_url = args.next();
      break;
    }
  }
  let Some(raw_url) = callback_url else {
    return false;
  };
  let Some(app_data_dir) = resolve_default_app_data_dir() else {
    return true;
  };
  let Ok(port_raw) = std::fs::read_to_string(app_data_dir.join("cue-callback-port")) else {
    return true;
  };
  let Ok(port) = port_raw.trim().parse::<u16>() else {
    return true;
  };
  let query = url::form_urlencoded::Serializer::new(String::new())
    .append_pair("url", &raw_url)
    .finish();
  if let Ok(mut stream) = std::net::TcpStream::connect(("127.0.0.1", port)) {
    let req =
      format!("GET /cue-callback?{query} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
    let _ = stream.write_all(req.as_bytes());
    let _ = stream.flush();
  }
  true
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]

pub fn run() {
  if update_helper::maybe_run_from_args() {
    return;
  }

  #[cfg(desktop)]
  if try_forward_cue_callback_from_cli() {
    return;
  }

  let builder = tauri::Builder::default().plugin(tauri_plugin_notification::init());

  #[cfg(desktop)]
  let builder = builder
    .plugin(tauri_plugin_global_shortcut::Builder::new().build())
    .plugin(tauri_plugin_dialog::init());

  #[cfg(mobile)]
  let builder = builder.plugin(platform::mobile::init());

  builder
    .setup(|app| {
      let app_data_dir = if let Some(override_dir) = std::env::var_os("DIEHAO_DATA_DIR") {
        let path = std::path::PathBuf::from(override_dir);
        if !path.is_absolute() {
          return Err(
            std::io::Error::new(
              std::io::ErrorKind::InvalidInput,
              "DIEHAO_DATA_DIR 必须是绝对路径",
            )
            .into(),
          );
        }
        std::fs::create_dir_all(&path)?;
        path
      } else {
        app.path().app_data_dir()?
      };
      let proxy_gate_adapter = ProxyGateAdapter::new(app_data_dir.clone());
      proxy_gate_adapter
        .recover_pending_setup()
        .map_err(|error| {
          std::io::Error::other(format!(
            "启动前恢复 Proxy Gate 安装事务失败，已阻断启动: {error}"
          ))
        })?;
      let has_pending_update_restore =
        safe_updater::has_pending_restore(&app_data_dir).map_err(|error| {
          std::io::Error::other(format!("检查待恢复更新计划失败，已阻断启动: {error}"))
        })?;
      if has_pending_update_restore && proxy_gate_adapter.is_running() {
        proxy_gate_adapter.stop().map_err(|error| {
          std::io::Error::other(format!(
            "更新恢复前无法停止 Proxy Gate，已阻断启动: {error}"
          ))
        })?;
      }
      let restored_update =
        safe_updater::apply_pending_restore(&app_data_dir).map_err(|error| {
          std::io::Error::other(format!("启动前恢复更新备份失败，已阻断启动: {error}"))
        })?;
      app.manage(SafeUpdater::new(app_data_dir.clone()));
      if restored_update
        .as_ref()
        .is_some_and(|outcome| outcome.gate_was_running)
      {
        proxy_gate_adapter.start().map_err(|error| {
          std::io::Error::other(format!(
            "更新恢复已完成，但无法恢复更新前的 Proxy Gate 运行状态: {error}"
          ))
        })?;
      }
      if let Some(outcome) = restored_update.as_ref() {
        safe_updater::complete_pending_restore(&app_data_dir, &outcome.backup_id).map_err(
          |error| {
            std::io::Error::other(format!(
              "更新恢复与 Gate 状态已处理，但未能清理恢复计划: {error}"
            ))
          },
        )?;
      }
      if std::env::var_os("MAAM_UPDATE_START_GATE").is_some() && !proxy_gate_adapter.is_running()
      {
        proxy_gate_adapter.start().map_err(|error| {
          std::io::Error::other(format!("更新后首次启动无法恢复 Proxy Gate: {error}"))
        })?;
      }
      app.manage(proxy_gate_adapter);
      let session_mgr = Arc::new(SessionManager::new(app_data_dir.clone()));
      app.manage(Arc::clone(&session_mgr));

      #[cfg(desktop)]
      {
        use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
        use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

        let toggle_item =
          MenuItem::with_id(app, "tray_toggle", "显示 / 隐藏窗口", true, None::<&str>)?;
        let sep_item = PredefinedMenuItem::separator(app)?;
        let quit_item = MenuItem::with_id(app, "tray_quit", "退出叠号", true, None::<&str>)?;
        let tray_menu = Menu::with_items(app, &[&toggle_item, &sep_item, &quit_item])?;
        let tray_icon = match app.default_window_icon().cloned() {
          Some(icon) => icon,
          None => tauri::image::Image::from_bytes(include_bytes!("../icons/32x32.png"))?,
        };
        let _tray = TrayIconBuilder::with_id("main-tray")
          .icon(tray_icon)
          .menu(&tray_menu)
          .tooltip("叠号 · AI 助手账号切换器")
          .show_menu_on_left_click(false)
          .on_menu_event(|app_handle, event| match event.id().as_ref() {
            "tray_toggle" => SessionManager::toggle_main_window(app_handle),
            "tray_quit" => {
              QUIT_REQUESTED.store(true, Ordering::SeqCst);
              app_handle.exit(0);
            }
            _ => {}
          })
          .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
              button: MouseButton::Left,
              button_state: MouseButtonState::Up,
              ..
            } = event
            {
              SessionManager::toggle_main_window(tray.app_handle());
            }
          })
          .build(app)?;
        app.manage(TrayItems {
          toggle: toggle_item,
          quit: quit_item,
        });

        let main_window_builder = tauri::window::WindowBuilder::new(app, "main")
          .title(APP_TITLE)
          .inner_size(1240.0, 800.0)
          .min_inner_size(760.0, 520.0);
        #[cfg(target_os = "macos")]
        let main_window_builder = main_window_builder
          .title_bar_style(tauri::TitleBarStyle::Overlay)
          .hidden_title(true);
        #[cfg(windows)]
        let main_window_builder = main_window_builder.decorations(false);
        let main_window = main_window_builder.build()?;

        let manager_builder = tauri::webview::WebviewBuilder::new(
          "manager",
          tauri::WebviewUrl::App("index.html".into()),
        )
        .disable_drag_drop_handler()
        .on_navigation(|url| {
          url.scheme() == "tauri"
            || url.domain() == Some("tauri.localhost")
            || (cfg!(dev) && url.host_str() == Some("localhost"))
        });

        let _manager_wv = main_window.add_child(
          manager_builder,
          tauri::LogicalPosition::new(0.0, 0.0),
          tauri::LogicalSize::new(1240.0, 800.0),
        )?;
        let initial_zoom = session_mgr.ui_zoom_factor();
        #[cfg(windows)]
        platform::lock_windows_manager_webview_zoom(&_manager_wv, initial_zoom);
        #[cfg(not(windows))]
        let _ = _manager_wv.set_zoom(initial_zoom);

        let app_for_resize = app.handle().clone();
        let mgr_for_resize = Arc::clone(&session_mgr);
        main_window.on_window_event(move |event| match event {
          tauri::WindowEvent::Resized(_)
          | tauri::WindowEvent::Moved(_)
          | tauri::WindowEvent::ScaleFactorChanged { .. } => {
            let app_inner = app_for_resize.clone();
            let mgr_inner = Arc::clone(&mgr_for_resize);
            tauri::async_runtime::spawn(async move {
              mgr_inner.recompute_desktop_bounds(&app_inner).await;
            });
          }
          tauri::WindowEvent::Focused(focused) => {
            mgr_for_resize.set_main_window_focused(*focused);
            if *focused {
              let app_inner = app_for_resize.clone();
              let mgr_inner = Arc::clone(&mgr_for_resize);
              tauri::async_runtime::spawn(async move {
                mgr_inner.trigger_silent_sync(&app_inner, false).await;
                mgr_inner.trigger_cloud_pull_on_resume(&app_inner, 60_000);
              });
            }
          }
          tauri::WindowEvent::CloseRequested { api, .. } => {
            if !QUIT_REQUESTED.load(Ordering::SeqCst) && mgr_for_resize.minimize_to_tray_enabled() {
              api.prevent_close();
              mgr_for_resize.set_main_window_focused(false);
              if let Some(win) = app_for_resize.get_window("main") {
                let _ = win.hide();
              }
            }
          }
          _ => {}
        });
      }

      #[cfg(mobile)]
      {
        let _ = APP_TITLE;
        let mobile_wv = tauri::WebviewWindowBuilder::new(
          app,
          "manager",
          tauri::WebviewUrl::App("index.html".into()),
        )
        .build()?;
        #[cfg(target_os = "ios")]
        let _ = mobile_wv.set_zoom(session_mgr.ui_zoom_factor());
        let app_for_mobile = app.handle().clone();
        let mgr_for_mobile = Arc::clone(&session_mgr);
        mobile_wv.on_window_event(move |event| {
          if let tauri::WindowEvent::Focused(true) = event {
            mgr_for_mobile.trigger_cloud_pull_on_resume(&app_for_mobile, 60_000);
          }
        });
      }

      {
        use tauri::Emitter;
        use tauri_plugin_notification::NotificationExt;
        let app_notif = app.handle().clone();
        let mgr_notif = Arc::clone(&session_mgr);
        let _ = app.notification().on_action(move |performed| {
          if performed.action_id() == "dismiss" {
            return;
          }
          #[cfg(desktop)]
          if let Some(win) = app_notif.get_window("main") {
            let _ = win.unminimize();
            let _ = win.show();
            let _ = win.set_focus();
          }
          if let Some(notif_id) = performed.notification().map(|n| n.id()) {
            if let Some(target) = mgr_notif.take_notification_target(notif_id) {
              let _ = app_notif.emit("notification-open-target", &target);
            }
          }
        });
      }

      let app_for_boot = app.handle().clone();
      let mgr_for_boot = Arc::clone(&session_mgr);
      #[cfg(desktop)]
      if matches!(
        std::env::var("MAAM_PROTOCOL_SMOKE_TEST").as_deref(),
        Ok("1") | Ok("cue")
      ) {
        let app_smoke = app.handle().clone();
        let mgr_smoke = Arc::clone(&session_mgr);
        tauri::async_runtime::spawn(async move {
          mgr_smoke.run_protocol_smoke_test(&app_smoke).await;
        });
      }
      tauri::async_runtime::spawn(async move {
        mgr_for_boot.run_startup_tasks(&app_for_boot).await;
      });
      update_helper::publish_startup_health(
        &app_data_dir,
        &app.package_info().version.to_string(),
      )
      .map_err(|error| std::io::Error::other(format!("更新后首次启动体检失败: {error}")))?;

      Ok(())
    })
    .invoke_handler(tauri::generate_handler![
      get_manager_state,
      select_provider,
      add_account,
      add_account_with_proxy_gate,
      rename_account,
      test_account_proxy,
      update_relay_proxy_settings,
      fetch_subscription_nodes,
      save_proxy_pool,
      rotate_account_proxy_session,
      delete_proxy_pool,
      test_proxy_pool,
      check_accounts_proxy_health,
      get_proxy_gate_snapshot,
      get_proxy_gate_setup,
      probe_proxy_gate_setup,
      apply_proxy_gate_setup,
      diagnose_proxy_gate,
      plan_proxy_gate_account_migration,
      execute_proxy_gate_account_migration,
      get_proxy_gate_account_migration,
      get_proxy_pool_diff,
      confirm_proxy_pool_revision,
      get_proxy_gate_status,
      probe_proxy_gate_pool,
      start_proxy_gate,
      stop_proxy_gate,
      set_proxy_gate_pool_source,
      assign_proxy_gate_account,
      rebind_proxy_gate_account,
      unassign_proxy_gate_account,
      cleanup_orphan_proxy_gate_binding,
      copy_account_cookie,
      import_account_cookies,
      start_cue_browser_login,
      import_cue_token_or_cookies,
      refresh_cue_account_status,
      sync_cue_agents,
      select_cue_agent,
      save_cue_custom_role,
      delete_cue_custom_role,
      logout_cue_account,
      start_xiaodou_qr_login,
      poll_xiaodou_qr_login,
      logout_xiaodou_account,
      start_dot_browser_login,
      cancel_dot_browser_login,
      complete_dot_oauth_callback,
      logout_dot_account,
      send_xiaodou_sms_code,
      login_xiaodou_sms_code,
      open_xiaodou_sso_login,
      check_xiaodou_login_status,
      cancel_cue_browser_waiting,
      reopen_hark_browser_login,
      cancel_hark_browser_waiting,
      send_cue_direct_message,
      clear_cue_direct_chat,
      set_account_lightweight_chat,
      prewarm_account,
      batch_set_lightweight_chat,
      send_direct_message,
      resolve_direct_approval,
      clear_direct_chat,
      cancel_direct_message,
      retry_direct_message,
      export_chat_markdown,
      set_protocol_capture_enabled,
      export_protocol_capture,
      remove_account,
      reorder_accounts,
      reorder_providers,
      reorder_group_chats,
      reload_account,
      clear_account_data,
      reveal_downloaded_file,
      pick_download_directory,
      switch_account,
      set_modal_active,
      set_ui_zoom,
      set_desktop_drawer_open,
      set_desktop_left_pane_width,
      set_app_theme,
      set_app_language,
      open_official_site,
      resolve_uuid_conflict,
      dismiss_notice,
      trigger_quota_sync,
      update_app_settings,
      test_reply_notification,
      switch_direct_chat_topic,
      delete_direct_chat_topic,
      save_prompt_template,
      delete_prompt_template,
      upsert_note,
      delete_note,
      export_note_markdown,
      set_ai_note_access,
      resolve_ai_note_action,
      undo_ai_note_action,
      add_custom_provider,
      delete_custom_provider,
      update_webdav_auto_sync,
      update_cloud_sync_config,
      export_cloud_sync_config_qr,
      import_cloud_sync_config_uri,
      select_group_chat,
      create_group_chat,
      update_group_chat,
      delete_group_chat,
      send_group_message,
      retry_group_message,
      resolve_group_approval,
      load_cached_media,
      save_cached_media_to_downloads,
      sync_group_message_reply,
      clear_group_messages,
      start_group_new_topic,
      update_group_knowledge,
      append_group_shared_context,
      upsert_external_agent,
      delete_external_agent,
      update_group_workflow,
      reset_group_thread_binding,
      get_site_adapters,
      save_site_adapter_overrides,
      reset_site_adapter_overrides,
      check_for_updates,
      download_and_install_update,
      list_update_backups,
      verify_update_backup,
      schedule_update_restore,
      get_community_qr,
      window_control,
      open_external_url,
      export_sync_bundle,
      import_sync_bundle,
      start_lan_sync_share,
      start_relay_sync_share,
      stop_lan_sync_share,
      pull_lan_sync_share,
      scan_sync_qr_code,
      test_webdav_sync,
      push_webdav_sync,
      pull_webdav_sync,
      test_cloud_sync,
      push_cloud_sync,
      pull_cloud_sync,
      self_hosted_sync_auth,
      self_hosted_sync_list_devices,
      self_hosted_sync_revoke_device,
      self_hosted_sync_logout,
      self_hosted_sync_pull_events_now,
      get_browser_bridge_status,
      update_browser_bridge_config,
      open_browser_extension_dir,
      get_im_channel_statuses,
      save_im_channel,
      delete_im_channel,
      start_wechat_ilink_qr_login,
      poll_wechat_ilink_qr_login,
    ])
    .build(tauri::generate_context!())
    .expect("error while building tauri application")
    .run(|app_handle, event| {
      if matches!(event, tauri::RunEvent::Exit) {
        singbox_sidecar::shutdown_all();
      }
      #[cfg(target_os = "macos")]
      if let tauri::RunEvent::Reopen {
        has_visible_windows: false,
        ..
      } = event
      {
        if let Some(win) = app_handle.get_window("main") {
          let _ = win.unminimize();
          let _ = win.show();
          let _ = win.set_focus();
        }
      }
      #[cfg(mobile)]
      if let tauri::RunEvent::Resumed = event {
        if let Some(mgr) = app_handle.try_state::<Arc<SessionManager>>() {
          mgr.trigger_cloud_pull_on_resume(app_handle, 60_000);
        }
      }
      #[cfg(all(not(target_os = "macos"), not(mobile)))]
      let _ = app_handle;
    });
}

#[cfg(test)]
mod tests {
  use super::proxy_gate_adapter::ProxyGateAssignment;
  use super::*;

  fn assignment(
    entry_id: &str,
    fingerprint: &str,
    port: u16,
    binding_valid: bool,
  ) -> ProxyGateAssignment {
    ProxyGateAssignment {
      account_id: "muse:account".to_string(),
      provider_id: "muse".to_string(),
      uuid: "account".to_string(),
      account_alias: Some("Account".to_string()),
      entry_id: entry_id.to_string(),
      display_name: "Entry".to_string(),
      fingerprint: fingerprint.to_string(),
      port,
      endpoint: format!("http://127.0.0.1:{port}"),
      binding_valid,
      allowed: Some(binding_valid),
      health: binding_valid.then(|| "available".to_string()),
      latency_ms: None,
      error: None,
    }
  }

  fn snapshot(assignments: Vec<ProxyGateAssignment>) -> ProxyGateSnapshot {
    ProxyGateSnapshot {
      available: true,
      running: true,
      error: None,
      exe_path: "proxy-gate.exe".to_string(),
      config_path: "proxy-gate.json".to_string(),
      pool_path: Some("sidecar.yaml".to_string()),
      entries: Vec::new(),
      assignments,
      status: None,
    }
  }

  #[test]
  fn loopback_endpoint_normalization_handles_ipv4_ipv6_and_rejects_remote_hosts() {
    assert_eq!(
      normalized_loopback_http_endpoint("http://127.0.0.1:19100/").as_deref(),
      Some("http://127.0.0.1:19100")
    );
    assert_eq!(
      normalized_loopback_http_endpoint("http://[::1]:19100").as_deref(),
      Some("http://[::1]:19100")
    );
    assert_eq!(
      normalized_loopback_http_endpoint("https://127.0.0.1:19100"),
      None
    );
    assert_eq!(
      normalized_loopback_http_endpoint("http://localhost:19100"),
      None
    );
  }

  #[test]
  fn reconciliation_distinguishes_old_valid_target_and_unknown_binding() {
    let old = assignment("entry-a", "old-fingerprint", 19100, false);
    let old_snapshot = snapshot(vec![old]);
    assert!(proxy_gate_assignment_fields_match(
      &old_snapshot,
      "muse",
      "account",
      "entry-a",
      "old-fingerprint",
      19100,
      "http://127.0.0.1:19100"
    ));
    assert!(!proxy_gate_assignment_matches(
      &old_snapshot,
      "muse",
      "account",
      "entry-a",
      "new-fingerprint",
      19100,
      "http://127.0.0.1:19100"
    ));

    let target = assignment("entry-a", "new-fingerprint", 19100, true);
    let target_snapshot = snapshot(vec![target]);
    assert!(proxy_gate_assignment_matches(
      &target_snapshot,
      "muse",
      "account",
      "entry-a",
      "new-fingerprint",
      19100,
      "http://127.0.0.1:19100"
    ));
    assert!(!proxy_gate_assignment_matches(
      &target_snapshot,
      "muse",
      "account",
      "entry-a",
      "new-fingerprint",
      19101,
      "http://127.0.0.1:19101"
    ));

    assert!(!proxy_gate_assignment_fields_match(
      &target_snapshot,
      "muse",
      "account",
      "different-entry",
      "new-fingerprint",
      19100,
      "http://127.0.0.1:19100"
    ));
  }
}
