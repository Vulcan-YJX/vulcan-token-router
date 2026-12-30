use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Query, State},
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use chrono::NaiveDate;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc, time::Duration};
use subtle::ConstantTimeEq;
use tokio::sync::{Notify, RwLock};

use crate::{
    billing::Ledger,
    config::{self, Credentials, Settings},
    platform,
    pricing::{self, Pricing},
    proxy,
};

#[derive(Clone)]
pub struct App {
    pub port: u16,
    pub settings: Arc<RwLock<Settings>>,
    pub keys: Arc<Credentials>,
    pub pricing: Arc<RwLock<Pricing>>,
    pub ledger: Ledger,
    pub http: reqwest::Client,
    path: PathBuf,
    stop: Arc<Notify>,
}
#[derive(Debug)]
pub struct ApiError(StatusCode, String);
impl ApiError {
    pub fn new(code: StatusCode, message: impl Into<String>) -> Self {
        Self(code, message.into())
    }
    pub fn bad(error: impl std::fmt::Display) -> Self {
        Self(StatusCode::BAD_REQUEST, error.to_string())
    }
    pub fn upstream(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_GATEWAY, message)
    }
    fn internal(error: impl std::fmt::Display) -> Self {
        eprintln!("Vulcan: {error}");
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "本地操作失败；请查看运行日志",
        )
    }
}
impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"type":"error","error":{"message":self.1,"type":if self.0==StatusCode::UNAUTHORIZED { "authentication_error" } else if self.0.is_server_error() { "api_error" } else { "invalid_request_error" }}}))).into_response()
    }
}

pub fn token_matches(token: Option<&str>, expected: &str) -> bool {
    token.is_some_and(|t| bool::from(t.as_bytes().ct_eq(expected.as_bytes())))
}
pub fn bearer(h: &HeaderMap) -> Option<&str> {
    let (scheme, token) = h
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then_some(token)
}
fn admin(app: &App, h: &HeaderMap) -> Result<(), ApiError> {
    if token_matches(bearer(h), &app.keys.admin) {
        Ok(())
    } else {
        Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "请通过 Vulcan 程序重新打开管理界面",
        ))
    }
}

pub fn proof(secret: &str, nonce: &str) -> String {
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, secret.as_bytes());
    ring::hmac::sign(&key, nonce.as_bytes())
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
async fn identity(
    State(app): State<App>,
    axum::extract::Path(nonce): axum::extract::Path<String>,
) -> Result<String, ApiError> {
    if nonce.len() != 32 || !nonce.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(ApiError::bad("无效的实例校验请求"));
    }
    Ok(proof(&app.keys.admin, &nonce))
}

async fn local_only(State(port): State<u16>, req: axum::extract::Request, next: Next) -> Response {
    let authority = format!("127.0.0.1:{port}");
    let origin = format!("http://{authority}");
    let h = req.headers();
    let host_ok = h
        .get(header::HOST)
        .is_some_and(|v| v.as_bytes() == authority.as_bytes());
    let origin_ok = h
        .get(header::ORIGIN)
        .is_none_or(|v| v.as_bytes() == origin.as_bytes());
    let cross_site = h.get("sec-fetch-site").is_some_and(|v| v == "cross-site");
    let mut response = if !host_ok || !origin_ok || cross_site {
        ApiError::new(StatusCode::FORBIDDEN, "只允许从本机地址访问").into_response()
    } else {
        next.run(req).await
    };
    let h = response.headers_mut();
    for (key, val) in [
        ("cache-control", "no-store"),
        ("x-content-type-options", "nosniff"),
        ("x-frame-options", "DENY"),
        ("referrer-policy", "no-referrer"),
        (
            "content-security-policy",
            "default-src 'none'; frame-ancestors 'none'",
        ),
    ] {
        h.insert(key, header::HeaderValue::from_static(val));
    }
    response
}

async fn settings(State(app): State<App>, h: HeaderMap) -> Result<Json<Value>, ApiError> {
    admin(&app, &h)?;
    let cfg = app.settings.read().await;
    let startup = platform::autostart_enabled();
    Ok(Json(
        json!({"settings":cfg.public(),"keyed":cfg.upstreams.iter().filter(|u| u.api_key.as_ref().is_some_and(|k| !k.is_empty())).map(|u| &u.id).collect::<Vec<_>>(),"keys":app.keys.clients,"port":app.port,"autostart":startup.as_ref().ok(),"autostart_error":startup.err().map(|e|e.to_string()),"vscode_managed_model_ids":true,"upstream_default_models":true}),
    ))
}
async fn store(
    State(app): State<App>,
    h: HeaderMap,
    Json(mut cfg): Json<Settings>,
) -> Result<Json<Settings>, ApiError> {
    admin(&app, &h)?;
    let mut current = app.settings.write().await;
    if current.revision != cfg.revision {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "配置已在另一个窗口修改，请刷新后重试",
        ));
    }
    cfg.preserve_secrets(&current);
    cfg.validate().map_err(ApiError::bad)?;
    cfg.revision = current
        .revision
        .checked_add(1)
        .ok_or_else(|| ApiError::bad("版本号无效"))?;
    config::save(&app.path, &cfg).map_err(ApiError::internal)?;
    let public = cfg.public();
    *current = cfg;
    Ok(Json(public))
}
#[derive(Deserialize)]
struct Discover {
    id: String,
}
async fn discover(
    State(app): State<App>,
    h: HeaderMap,
    Json(body): Json<Discover>,
) -> Result<Json<Value>, ApiError> {
    admin(&app, &h)?;
    let u = app
        .settings
        .read()
        .await
        .actual(&body.id)
        .cloned()
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "上游不存在"))?;
    check_discovery_origin(&app, &u)?;
    let models = proxy::discover(&app.http, &u).await?;
    Ok(Json(
        json!({"models": models.models, "model_output_limits": models.limits}),
    ))
}

fn check_discovery_origin(app: &App, u: &config::Upstream) -> Result<(), ApiError> {
    if u.base().is_ok_and(|url| {
        url.host_str() == Some("127.0.0.1") && url.port_or_known_default() == Some(app.port)
    }) {
        return Err(ApiError::bad("上游不能使用路由器自身地址"));
    }
    Ok(())
}

#[derive(Deserialize)]
struct PriceSync {
    id: String,
    model: String,
}
async fn sync_prices(
    State(app): State<App>,
    h: HeaderMap,
    Json(body): Json<PriceSync>,
) -> Result<Json<Value>, ApiError> {
    admin(&app, &h)?;
    let upstream = app
        .settings
        .read()
        .await
        .actual(&body.id)
        .cloned()
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "上游不存在"))?;
    if !upstream.models.contains(&body.model)
        && upstream.default_model.as_deref() != Some(&body.model)
    {
        return Err(ApiError::bad("该模型不在此上游的已发现模型或默认模型中"));
    }
    {
        let mut pricing = app.pricing.write().await;
        pricing
            .reload_checked()
            .map_err(|e| ApiError::bad(format!("{e:#}")))?;
        if pricing.current_price(&body.id, &body.model) {
            return Ok(Json(
                json!({"added":0,"queried":false,"priced":true,"pricing":&*pricing}),
            ));
        }
    }
    check_discovery_origin(&app, &upstream)?;
    let discovered = tokio::time::timeout(
        Duration::from_secs(35),
        proxy::discover(&app.http, &upstream),
    )
    .await
    .map_err(|_| ApiError::upstream("同步上游计价超时"))??;
    let cfg = app.settings.read().await;
    if !cfg.actual(&body.id).is_some_and(|u| {
        u.base_url == upstream.base_url
            && u.api_key == upstream.api_key
            && u.protocols == upstream.protocols
    }) {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "同步期间上游连接设置已改变，请重试",
        ));
    }
    let mut pricing = app.pricing.write().await;
    let added = pricing
        .import_missing(discovered.prices)
        .map_err(|e| ApiError::bad(format!("{e:#}")))?;
    Ok(Json(
        json!({"added":added,"queried":true,"priced":pricing.current_price(&body.id, &body.model),"pricing":&*pricing}),
    ))
}
#[derive(Deserialize)]
struct Auto {
    enabled: bool,
}
async fn startup(
    State(app): State<App>,
    h: HeaderMap,
    Json(body): Json<Auto>,
) -> Result<Json<Value>, ApiError> {
    admin(&app, &h)?;
    let port = app.port;
    tokio::task::spawn_blocking(move || platform::set_autostart(body.enabled, port))
        .await
        .map_err(ApiError::internal)?
        .map_err(|e| ApiError::bad(format!("无法修改自启动：{e:#}")))?;
    Ok(Json(json!({"enabled":body.enabled})))
}
async fn stop(State(app): State<App>, h: HeaderMap) -> Result<Json<Value>, ApiError> {
    admin(&app, &h)?;
    app.stop.notify_one();
    Ok(Json(json!({"stopping":true})))
}
#[derive(Deserialize)]
struct Report {
    start: NaiveDate,
    end: NaiveDate,
    offset: i32,
    client: Option<String>,
    #[serde(default)]
    page: u32,
}
async fn report(
    State(app): State<App>,
    h: HeaderMap,
    Query(q): Query<Report>,
) -> Result<Json<Value>, ApiError> {
    admin(&app, &h)?;
    if q.start >= q.end
        || !(-840..=840).contains(&q.offset)
        || !(1..=9999).contains(&chrono::Datelike::year(&q.start))
        || q.end > NaiveDate::from_ymd_opt(10_000, 1, 1).expect("valid exclusive bound")
    {
        return Err(ApiError::bad("统计的日期范围或 UTC 偏移无效"));
    }
    let ledger = app.ledger.clone();
    let value = tokio::task::spawn_blocking(move || {
        ledger.report(q.start, q.end, q.offset, q.client, q.page)
    })
    .await
    .map_err(ApiError::internal)?
    .map_err(ApiError::internal)?;
    Ok(Json(value))
}

async fn price_status(State(app): State<App>, h: HeaderMap) -> Result<Json<Value>, ApiError> {
    admin(&app, &h)?;
    Ok(Json(json!(&*app.pricing.read().await)))
}
async fn reload_prices(State(app): State<App>, h: HeaderMap) -> Result<Json<Value>, ApiError> {
    admin(&app, &h)?;
    let mut pricing = app.pricing.write().await;
    pricing.reload();
    Ok(Json(json!(&*pricing)))
}

pub async fn serve(listener: std::net::TcpListener, dir: PathBuf) -> anyhow::Result<()> {
    let port = listener.local_addr()?.port();
    let stop = Arc::new(Notify::new());
    let path = dir.join("settings.json");
    let (stored, legacy) = config::load(&path)?;
    let migrated = legacy.is_some();
    let pricing = Pricing::initialize(dir.join(pricing::FILE), legacy)?;
    if let Some(error) = &pricing.error {
        eprintln!("pricing.json: {error}");
    } else if migrated {
        config::save(&path, &stored)?;
    }
    let app = App {
        port,
        path,
        settings: Arc::new(RwLock::new(stored)),
        pricing: Arc::new(RwLock::new(pricing)),
        keys: Arc::new(Credentials::load_or_create(&dir.join("keys.json"))?),
        ledger: Ledger::open(&dir.join("usage.sqlite3"))?,
        http: reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(15))
            .build()?,
        stop: stop.clone(),
    };
    let router = Router::new()
        .route("/health", get(|| async { StatusCode::NO_CONTENT }))
        .route("/admin/pricing", get(price_status).post(reload_prices))
        .route("/admin/pricing/sync", post(sync_prices))
        .route("/identity/{nonce}", get(identity))
        .route("/admin/settings", get(settings).put(store))
        .route("/admin/models", post(discover))
        .route("/admin/autostart", post(startup))
        .route("/admin/stop", post(crate::server::stop))
        .route("/admin/usage", get(report))
        .route("/{client}/v1/models", get(proxy::models))
        .route("/{client}/v1/chat/completions", post(proxy::chat))
        .route("/{client}/v1/responses", post(proxy::responses))
        .route("/{client}/v1/responses/compact", post(proxy::compact))
        .route("/{client}/v1/messages", post(proxy::messages))
        .route("/{client}/v1/messages/count_tokens", post(proxy::count))
        .layer(DefaultBodyLimit::max(32 * 1024 * 1024))
        .layer(middleware::from_fn_with_state(port, local_only))
        .with_state(app);
    let listen = tokio::net::TcpListener::from_std(listener)?;
    let go = Arc::new(Notify::new());
    let go_signal = go.clone();
    let mut task = tokio::spawn(async move {
        axum::serve(listen, router)
            .with_graceful_shutdown(async move {
                go_signal.notified().await;
            })
            .await
    });
    tokio::select! {
        finished = &mut task => { finished??; }
        _ = stop.notified() => go.notify_one(),
        _ = shutdown_signal() => go.notify_one(),
    }
    if !task.is_finished()
        && tokio::time::timeout(Duration::from_secs(5), &mut task)
            .await
            .is_err()
    {
        task.abort();
    }
    Ok(())
}
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        if let Ok(mut term) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            tokio::select! { _ = term.recv()=>{}, _ = tokio::signal::ctrl_c()=>{} }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}
