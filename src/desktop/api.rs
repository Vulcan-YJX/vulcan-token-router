use anyhow::{Context, Result, ensure};
use chrono::{Datelike, NaiveDate};
use reqwest::Method;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{collections::BTreeMap, collections::HashSet, path::Path, path::PathBuf};

use crate::{
    config::{Client, Credentials, Route, Settings},
    platform,
    pricing::Pricing,
};

#[derive(Deserialize)]
pub(super) struct Dashboard {
    pub settings: Settings,
    pub keyed: Vec<String>,
    pub keys: BTreeMap<String, String>,
    pub autostart: Option<bool>,
    pub autostart_error: Option<String>,
    #[serde(default)]
    pub vscode_managed_model_ids: bool,
    #[serde(default)]
    pub upstream_default_models: bool,
}
#[derive(Clone, PartialEq, Eq, Serialize)]
pub(super) struct Filter {
    pub start: NaiveDate,
    #[serde(skip)] // The UI is inclusive; the server uses an exclusive upper bound.
    pub end: NaiveDate,
    pub offset: i32,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub client: String,
    pub page: u32,
}
impl Default for Filter {
    fn default() -> Self {
        let now = chrono::Local::now();
        let day = now.date_naive();
        Self {
            start: day.with_day(1).unwrap_or(day),
            end: day,
            offset: now.offset().local_minus_utc() / 60,
            client: String::new(),
            page: 0,
        }
    }
}
#[derive(Deserialize)]
pub(super) struct Usage {
    pub totals: Totals,
    pub by_model: Vec<ByModel>,
    pub by_currency: Vec<ByModel>,
    pub rows: Vec<UsageRow>,
    pub request_trend: Option<RequestTrend>,
}
#[derive(Deserialize)]
pub(super) struct RequestTrend {
    pub bucket_days: u64,
    pub buckets: Vec<RequestBucket>,
}
#[derive(Deserialize)]
pub(super) struct RequestBucket {
    pub start: NaiveDate,
    pub end: NaiveDate,
    pub requests: u64,
}
#[derive(Deserialize)]
pub(super) struct Totals {
    pub requests: u64,
    pub missing: u64,
    pub unpriced: u64,
    pub overflow: u64,
}
#[derive(Deserialize)]
pub(super) struct ByModel {
    pub model: Option<String>,
    pub requests: u64,
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write: f64,
    pub currency: Option<String>,
    pub cost_pico: Option<String>,
}
#[derive(Deserialize)]
pub(super) struct UsageRow {
    pub started: i64,
    pub client: String,
    pub upstream_name: String,
    pub model: String,
    pub alias: String,
    pub endpoint: String,
    pub status: Option<u16>,
    pub outcome: String,
    pub input: Option<u64>,
    pub output: Option<u64>,
    pub cache_read: u64,
    pub cache_write: u64,
    pub rule: Option<String>,
    pub currency: Option<String>,
    pub cost_pico: Option<String>,
}

use super::{pages::batch_routes, preferences::LaunchProfile, snippets::client_name, takeover};

pub(super) type ModelKey = (String, String);
pub(super) type ModelSelection = HashSet<ModelKey>;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, serde::Serialize)]
pub(super) struct ModelReasoning {
    pub key: ModelKey,
    pub limit: u32,
    pub effort: String,
}

fn plan_selected_routes(
    settings: &mut Settings,
    client: Client,
    selected: &ModelSelection,
    reasoning: &[ModelReasoning],
) -> Result<Vec<Route>> {
    let mut routes = Vec::new();
    for upstream in settings.upstreams.clone() {
        let Some(wire) = upstream
            .protocols
            .iter()
            .copied()
            .find(|&wire| client.allows(wire))
        else {
            continue;
        };
        let mut missing = HashSet::new();
        let mut seen = HashSet::new();
        for model in &upstream.models {
            if !selected.contains(&(upstream.id.clone(), model.clone())) || !seen.insert(model) {
                continue;
            }
            if let Some(existing) = settings.routes.iter().find(|r| {
                r.client == client
                    && r.upstream == upstream.id
                    && r.model == *model
                    && client.allows(r.wire)
                    && upstream.protocols.contains(&r.wire)
            }) {
                routes.push(existing.clone());
            } else {
                missing.insert(model.clone());
            }
        }
        if !missing.is_empty() {
            let template = Route {
                client,
                wire,
                upstream: upstream.id.clone(),
                model: String::new(),
                alias: String::new(),
                display_name: String::new(),
                max_output_tokens: None,
                reasoning_effort: None,
            };
            let added = batch_routes(settings, &template, &upstream, &missing);
            settings.routes.extend(added.iter().cloned());
            routes.extend(added);
        }
    }
    ensure!(!routes.is_empty(), "所选模型没有与该客户端兼容的可用路由");
    for route in &mut routes {
        let upstream = settings.actual(&route.upstream).expect("selected upstream");
        let custom = reasoning
            .iter()
            .find(|r| r.key.0 == route.upstream && r.key.1 == route.model);
        route.max_output_tokens = Some(custom.map_or_else(
            || upstream.default_output_limit(&route.model),
            |r| r.limit.clamp(1, upstream.output_limit(&route.model)),
        ));
        route.reasoning_effort = custom.map_or_else(
            || Some("high".into()),
            |r| (!r.effort.is_empty()).then(|| r.effort.clone()),
        );
        *settings
            .routes
            .iter_mut()
            .find(|r| r.client == route.client && r.alias == route.alias)
            .expect("planned route") = route.clone();
    }
    settings.validate()?;
    Ok(routes)
}

fn preferred_route<'a>(
    settings: &Settings,
    routes: &'a [Route],
    default_model: Option<&ModelKey>,
    current: Option<&str>,
) -> Option<&'a Route> {
    default_model
        .and_then(|(upstream, model)| {
            routes
                .iter()
                .find(|r| r.upstream == *upstream && r.model == *model)
        })
        .or_else(|| {
            routes.iter().find(|r| {
                settings
                    .actual(&r.upstream)
                    .and_then(|u| u.default_model.as_deref())
                    == Some(r.model.as_str())
            })
        })
        .or_else(|| current.and_then(|alias| routes.iter().find(|r| r.alias == alias)))
        .or_else(|| routes.first())
}

pub(super) type ClientDraft = (String, String);

pub(super) enum Operation {
    ClientStatus(Client),
    StartClients(LaunchProfile),
    ResolveCodexConflict,
    RestoreClient(Client),
    Start(Filter),
    Dashboard,
    Usage(Filter),
    Save(Settings),
    SaveAndSync(Settings, ModelKey),
    SyncPrices(ModelKey),
    Fetch(Settings, String),
    Pricing(bool),
    Autostart(bool),
    Stop,
}
pub(super) enum Done {
    ClientsStarted(Dashboard, bool, String),
    ClientState(
        Client,
        Result<takeover::Status>,
        Option<Result<&'static str>>,
    ),
    Started(Box<(Dashboard, Pricing, Usage)>, Filter),
    Dashboard(Dashboard, Option<String>),
    Usage(Usage, Filter),
    Pricing(Pricing, bool),
    PricesSynced(Option<Dashboard>, ModelKey, Result<PriceSync>),
    Stopped,
}
#[derive(Deserialize)]
pub(super) struct PriceSync {
    pub added: usize,
    pub queried: bool,
    pub priced: bool,
    pub pricing: Pricing,
}
struct Api {
    http: reqwest::Client,
    credentials: Credentials,
    base: String,
}
impl Api {
    async fn connect(port: u16, dir: &Path) -> Result<Self> {
        let (http, credentials) = platform::connect(port, dir).await?;
        Ok(Self {
            http,
            credentials,
            base: format!("http://127.0.0.1:{port}/admin/"),
        })
    }
    fn request(&self, method: Method, path: &str) -> reqwest::RequestBuilder {
        self.http
            .request(method, format!("{}{path}", self.base))
            .bearer_auth(&self.credentials.admin)
    }
    async fn send<T: DeserializeOwned>(&self, req: reqwest::RequestBuilder) -> Result<T> {
        let r = req.send().await.context("无法访问后台服务")?;
        let status = r.status();
        if status.is_success() {
            return r.json().await.context("后台返回了无法读取的数据");
        }
        let data: Value = r.json().await.unwrap_or(Value::Null);
        anyhow::bail!(
            "{}",
            data.pointer("/error/message")
                .and_then(Value::as_str)
                .unwrap_or_else(|| status.canonical_reason().unwrap_or("未知错误"))
        )
    }
    async fn dashboard(&self) -> Result<Dashboard> {
        self.send(self.request(Method::GET, "settings")).await
    }
    async fn require_desktop_backend(&self) -> Result<()> {
        let health = self.base.trim_end_matches("admin/").to_owned() + "health";
        let status = self.http.get(health).send().await?.status();
        ensure!(
            status.is_success(),
            "后台版本不兼容。请先停止已有后台，再启动新版桌面程序。"
        );
        Ok(())
    }
    async fn pricing(&self, reload: bool) -> Result<Pricing> {
        self.send(self.request(if reload { Method::POST } else { Method::GET }, "pricing"))
            .await
    }
    async fn sync_prices(&self, (id, model): &ModelKey) -> Result<PriceSync> {
        self.send(
            self.request(Method::POST, "pricing/sync")
                .json(&json!({"id":id,"model":model})),
        )
        .await
    }
    async fn usage(&self, filter: &Filter) -> Result<Usage> {
        ensure!(filter.start <= filter.end, "开始日期不能晚于结束日期");
        let end = filter.end.succ_opt().context("结束日期超出范围")?;
        self.send(
            self.request(Method::GET, "usage")
                .query(filter)
                .query(&[("end", end)]),
        )
        .await
    }
    async fn save(&self, settings: &Settings) -> Result<Dashboard> {
        if settings.upstreams.iter().any(|u| u.default_model.is_some()) {
            ensure!(
                self.dashboard().await?.upstream_default_models,
                "旧后台无法保存上游默认模型。请在后台设置停止旧后台，再启动新版。"
            );
        }
        let _: Settings = self
            .send(self.request(Method::PUT, "settings").json(settings))
            .await?;
        self.dashboard().await
    }
}

pub(super) async fn perform(op: Operation, port: u16, dir: PathBuf) -> Result<Done> {
    let op = match op {
        Operation::StartClients(LaunchProfile {
            clients,
            models,
            reasoning,
            default_model,
        }) => {
            platform::ensure_running(port, &dir).await?;
            let api = Api::connect(port, &dir).await?;
            api.require_desktop_backend().await?;
            let mut dashboard = api.dashboard().await?;
            ensure!(!models.is_empty(), "请先勾选要接入的模型");
            let mut failed = false;
            let mut report = Vec::new();
            for (client, _) in clients {
                let result: Result<String> = async {
                    ensure!(
                        client != Client::Vscode || dashboard.vscode_managed_model_ids,
                        "旧后台不支持新版 VS Code 接入，请重启后台"
                    );
                    let mut settings = dashboard.settings.clone();
                    let routes = plan_selected_routes(&mut settings, client, &models, &reasoning)?;
                    ensure!(
                        dashboard.keys.contains_key(client.slug()),
                        "该客户端缺少本地 Key"
                    );
                    if settings.routes != dashboard.settings.routes {
                        dashboard = api.save(&settings).await?;
                        ensure!(
                            dashboard.settings.routes == settings.routes,
                            "后台未按预期保存路由和推理设置，请停止旧后台并重启新版"
                        );
                    }
                    let key = dashboard
                        .keys
                        .get(client.slug())
                        .context("该客户端缺少本地 Key")?;
                    let (recovered, preferred) =
                        takeover::reapply(&dir, client, port, key, &routes, |codex_model| {
                            preferred_route(&settings, &routes, default_model.as_ref(), codex_model)
                                .expect("route plan is non-empty")
                        })?;
                    let prefix = if recovered {
                        "已自动处理接入冲突并重新应用。"
                    } else {
                        ""
                    };
                    let effort = if client == Client::Codex {
                        format!(
                            "，推理强度 {}",
                            preferred
                                .reasoning_effort
                                .as_deref()
                                .unwrap_or("沿用客户端")
                        )
                    } else {
                        String::new()
                    };
                    Ok(format!(
                        "{prefix}已接入 {} 个模型，默认模型 {}{effort}。请重载客户端并新建会话。",
                        routes.len(),
                        preferred.alias
                    ))
                }
                .await;
                let message = match result {
                    Ok(message) => message,
                    Err(error) => {
                        failed = true;
                        format!("{error:#}")
                    }
                };
                report.push(format!("{}：{}", client_name(client), message));
            }
            return Ok(Done::ClientsStarted(dashboard, failed, report.join("\n")));
        }
        Operation::ClientStatus(client) => {
            return Ok(Done::ClientState(
                client,
                takeover::status(&dir, client),
                None,
            ));
        }
        Operation::ResolveCodexConflict => {
            let change = takeover::preserve_changes_and_disable(&dir).map(
                |()| "已保留外部改动并关闭 Codex 接入。重新开启后，请重启或重载 Codex 并新建会话",
            );
            return Ok(Done::ClientState(
                Client::Codex,
                takeover::status(&dir, Client::Codex),
                Some(change),
            ));
        }
        Operation::RestoreClient(client) => {
            let change =
                takeover::disable(&dir, client).map(|()| "原配置已恢复，请重载或重启客户端");
            return Ok(Done::ClientState(
                client,
                takeover::status(&dir, client),
                Some(change),
            ));
        }
        op => op,
    };
    if matches!(op, Operation::Start(_)) {
        platform::ensure_running(port, &dir).await?;
    }
    let api = Api::connect(port, &dir).await?;
    Ok(match op {
        Operation::ClientStatus(_)
        | Operation::StartClients(..)
        | Operation::RestoreClient(_)
        | Operation::ResolveCodexConflict => unreachable!(),
        Operation::Start(filter) => {
            api.require_desktop_backend().await?;
            let (dashboard, pricing, usage) =
                tokio::try_join!(api.dashboard(), api.pricing(false), api.usage(&filter))?;
            Done::Started(Box::new((dashboard, pricing, usage)), filter)
        }
        Operation::Dashboard => Done::Dashboard(api.dashboard().await?, Some("配置已刷新".into())),
        Operation::Usage(filter) => Done::Usage(api.usage(&filter).await?, filter),
        Operation::Save(settings) => {
            Done::Dashboard(api.save(&settings).await?, Some("配置已保存".into()))
        }
        Operation::SaveAndSync(settings, key) => {
            let dashboard = api.save(&settings).await?;
            let result = api.sync_prices(&key).await;
            Done::PricesSynced(Some(dashboard), key, result)
        }
        Operation::SyncPrices(key) => {
            let result = api.sync_prices(&key).await;
            Done::PricesSynced(None, key, result)
        }
        Operation::Fetch(mut settings, id) => {
            #[derive(Deserialize)]
            struct Models {
                models: Vec<String>,
                #[serde(default)]
                model_output_limits: std::collections::BTreeMap<String, u32>,
            }
            let response: Models = api
                .send(api.request(Method::POST, "models").json(&json!({"id":id})))
                .await?;
            let count = response.models.len();
            let upstream = settings
                .upstreams
                .iter_mut()
                .find(|u| u.id == id)
                .context("找不到该上游")?;
            upstream.models = response.models;
            upstream.model_output_limits = response.model_output_limits;
            Done::Dashboard(
                api.save(&settings).await?,
                Some(format!("已获取 {count} 个模型")),
            )
        }
        Operation::Pricing(reload) => Done::Pricing(api.pricing(reload).await?, reload),
        Operation::Autostart(enabled) => {
            let _: Value = api
                .send(
                    api.request(Method::POST, "autostart")
                        .json(&json!({"enabled":enabled})),
                )
                .await?;
            Done::Dashboard(api.dashboard().await?, Some("自启动设置已保存".into()))
        }
        Operation::Stop => {
            let _: Value = api.send(api.request(Method::POST, "stop")).await?;
            Done::Stopped
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Wire;

    #[test]
    fn selected_cards_reuse_routes_and_register_only_client_compatible_models() {
        let mut settings: Settings = serde_json::from_value(json!({
            "upstreams": [
                {"id":"open","name":"Open","base_url":"https://example.test", "protocols":["chat","responses"], "models":["org/model","org/new","unselected"], "model_output_limits":{"org/model":128000}},
                {"id":"msg","name":"Messages","base_url":"https://example.test", "protocols":["messages"], "models":["org/model"]}
            ],
            "routes": [
                {"client":"codex","alias":"custom","display_name":"Custom","upstream":"open","wire":"responses","model":"org/model"},
                {"client":"codex","alias":"org-new","display_name":"Manual","upstream":"open","wire":"responses","model":"unselected"}
            ]
        })).unwrap();
        let selected = [
            ("open", "org/model"),
            ("open", "org/new"),
            ("msg", "org/model"),
            ("gone", "missing"),
        ]
        .map(|(id, model)| (id.into(), model.into()))
        .into_iter()
        .collect();
        assert!(
            plan_selected_routes(&mut settings, Client::Codex, &ModelSelection::new(), &[])
                .is_err()
        );
        assert_eq!(settings.routes.len(), 2);
        let codex = plan_selected_routes(&mut settings, Client::Codex, &selected, &[]).unwrap();
        assert_eq!(codex.len(), 2);
        assert_eq!(codex[0].alias, "custom");
        assert_eq!(codex[1].alias, "org-new-2");
        let preferred = |alias| {
            &preferred_route(&settings, &codex, None, Some(alias))
                .unwrap()
                .alias
        };
        assert_eq!(preferred("org-new-2"), "org-new-2");
        assert_eq!(preferred("no-longer-selected"), "custom");
        assert_eq!(codex[0].max_output_tokens, Some(128_000));
        assert_eq!(codex[1].max_output_tokens, Some(1_000_000));
        assert_eq!(codex[0].reasoning_effort.as_deref(), Some("high"));
        let custom = ModelReasoning {
            key: ("open".into(), "org/model".into()),
            limit: 200_000,
            effort: "low".into(),
        };
        let updated =
            plan_selected_routes(&mut settings, Client::Codex, &selected, &[custom]).unwrap();
        assert_eq!(updated[0].max_output_tokens, Some(128_000));
        assert_eq!(updated[0].reasoning_effort.as_deref(), Some("low"));
        assert_eq!(settings.routes[0].reasoning_effort.as_deref(), Some("low"));
        assert!(
            codex
                .iter()
                .all(|r| r.wire == Wire::Responses && r.upstream == "open")
        );
        assert_eq!(settings.routes.len(), 3);
        plan_selected_routes(&mut settings, Client::Codex, &selected, &[]).unwrap();
        assert_eq!(settings.routes.len(), 3);
        let claude =
            plan_selected_routes(&mut settings, Client::ClaudeCode, &selected, &[]).unwrap();
        assert_eq!(claude.len(), 1);
        assert_eq!(claude[0].wire, Wire::Messages);
        assert_eq!(claude[0].upstream, "msg");
        settings.upstreams[0].default_model = Some("org/model".into());
        let explicit = ("open".into(), "org/new".into());
        let incompatible = ("msg".into(), "org/model".into());
        assert_eq!(
            preferred_route(&settings, &codex, Some(&explicit), Some("custom"))
                .unwrap()
                .alias,
            "org-new-2"
        );
        assert_eq!(
            preferred_route(&settings, &codex, Some(&incompatible), Some("org-new-2"))
                .unwrap()
                .alias,
            "custom"
        );
        assert_eq!(
            preferred_route(&settings, &claude, Some(&explicit), None)
                .unwrap()
                .upstream,
            "msg"
        );
        let stale = [("gone".into(), "missing".into())].into_iter().collect();
        assert!(plan_selected_routes(&mut settings, Client::Codex, &stale, &[]).is_err());
    }
}
