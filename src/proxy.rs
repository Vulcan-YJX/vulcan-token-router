use axum::{
    Json,
    body::{Body, Bytes},
    extract::{Path, RawQuery, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use chrono::Utc;
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use crate::{
    billing::{self, Ledger, Record, Usage},
    config::{Client, Route, Upstream, Wire, route_alias},
    pricing,
    server::{ApiError, App},
};

const JSON_LIMIT: usize = 32 * 1024 * 1024;
const EVENT_LIMIT: usize = 1024 * 1024;
const IDLE: Duration = Duration::from_secs(180);

fn upstream_headers(u: &Upstream, wire: Wire, from: &HeaderMap) -> HeaderMap {
    let mut h = HeaderMap::new();
    if let Some(key) = u.api_key.as_deref().filter(|k| !k.is_empty()) {
        let (name, value) = if wire.is_anthropic() {
            ("x-api-key", key.to_owned())
        } else {
            ("authorization", format!("Bearer {key}"))
        };
        if let Ok(mut v) = value.parse::<header::HeaderValue>() {
            v.set_sensitive(true);
            h.insert(name, v);
        }
    }
    if wire.is_anthropic() {
        h.insert(
            "anthropic-version",
            from.get("anthropic-version")
                .cloned()
                .unwrap_or(header::HeaderValue::from_static("2023-06-01")),
        );
        for value in from.get_all("anthropic-beta") {
            h.append("anthropic-beta", value.clone());
        }
    }
    h
}

async fn bounded(mut response: reqwest::Response, limit: usize) -> Result<Vec<u8>, ApiError> {
    let mut bytes = Vec::new();
    while let Some(b) = tokio::time::timeout(IDLE, response.chunk())
        .await
        .map_err(|_| ApiError::upstream("上游响应超时"))?
        .map_err(|_| ApiError::upstream("读取上游响应失败"))?
    {
        if bytes.len() + b.len() > limit {
            return Err(ApiError::upstream("上游响应超出大小限制"));
        }
        bytes.extend_from_slice(&b);
    }
    Ok(bytes)
}

pub struct Discovery {
    pub models: Vec<String>,
    pub limits: BTreeMap<String, u32>,
    pub prices: Vec<billing::Price>,
}

pub async fn discover(http: &reqwest::Client, u: &Upstream) -> Result<Discovery, ApiError> {
    let wire = u.protocols[0];
    let mut next: Option<String> = None;
    let mut models = BTreeSet::new();
    let mut limits = BTreeMap::new();
    let mut prices = BTreeMap::new();
    let mut duplicate_prices = BTreeSet::new();
    let base = u.base().map_err(ApiError::bad)?;
    for _ in 0..30 {
        let mut url = base.join("models").map_err(ApiError::bad)?;
        if wire.is_anthropic() {
            url.query_pairs_mut().append_pair("limit", "200");
            if let Some(after) = &next {
                url.query_pairs_mut().append_pair("after_id", after);
            }
        }
        let res = http
            .get(url)
            .timeout(Duration::from_secs(20))
            .headers(upstream_headers(u, wire, &HeaderMap::new()))
            .send()
            .await
            .map_err(|_| ApiError::upstream("无法连接模型列表接口（检查 Base URL、网络和 TLS）"))?;
        if !res.status().is_success() {
            return Err(ApiError::upstream(format!(
                "模型列表返回 HTTP {}；可手动填写模型 ID",
                res.status().as_u16()
            )));
        }
        let body: Value = serde_json::from_slice(&bounded(res, 4 * 1024 * 1024).await?)
            .map_err(|_| ApiError::upstream("模型列表不是 JSON"))?;
        let data = body
            .get("data")
            .and_then(Value::as_array)
            .ok_or_else(|| ApiError::upstream("模型列表缺少 data 数组"))?;
        models.extend(
            data.iter()
                .filter_map(|m| m.get("id").and_then(Value::as_str))
                .filter(|s| {
                    !s.trim().is_empty() && s.len() <= 256 && !s.chars().any(char::is_control)
                })
                .map(str::to_owned),
        );
        for model in data {
            if let Some(id) = model
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| models.contains(*id))
                && let Some(price) = pricing::model_price(&u.id, id, &model["pricing"])
                && prices.insert(id.to_owned(), price).is_some()
            {
                duplicate_prices.insert(id.to_owned());
            }
            if let Some(id) = model
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| models.contains(*id))
                && let Some(limit) = [
                    "max_output_tokens",
                    "max_completion_tokens",
                    "max_output_length",
                ]
                .iter()
                .find_map(|field| {
                    model
                        .get(field)?
                        .as_u64()
                        .and_then(|n| u32::try_from(n).ok())
                        .filter(|&n| n > 0)
                })
            {
                limits.insert(id.to_owned(), limit);
            }
        }
        if !wire.is_anthropic()
            || body.get("has_more") != Some(&Value::Bool(true))
            || models.len() >= 5000
        {
            let models: Vec<_> = models.into_iter().take(5000).collect();
            limits.retain(|id, _| models.binary_search(id).is_ok());
            let prices = prices
                .into_iter()
                .filter_map(|(id, price)| {
                    (models.binary_search(&id).is_ok() && !duplicate_prices.contains(&id))
                        .then_some(price)
                })
                .collect();
            return Ok(Discovery {
                models,
                limits,
                prices,
            });
        }
        let cursor = body
            .get("last_id")
            .and_then(Value::as_str)
            .filter(|s| Some(*s) != next.as_deref())
            .ok_or_else(|| ApiError::upstream("上游分页游标无效"))?;
        next = Some(cursor.to_owned());
    }
    Err(ApiError::upstream(
        "模型列表分页超过限制；可手动填写模型 ID",
    ))
}

fn client_for(app: &App, slug: &str, headers: &HeaderMap) -> Result<Client, ApiError> {
    let client = Client::ALL
        .into_iter()
        .find(|c| c.slug() == slug)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "客户端不存在"))?;
    let expected = &app.keys.clients[slug];
    if !crate::server::token_matches(crate::server::bearer(headers), expected)
        && !crate::server::token_matches(
            headers.get("x-api-key").and_then(|v| v.to_str().ok()),
            expected,
        )
    {
        return Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "本地 API Key 不正确",
        ));
    }
    Ok(client)
}

pub async fn models(
    State(app): State<App>,
    Path(slug): Path<String>,
    RawQuery(raw): RawQuery,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let client = client_for(&app, &slug, &headers)?;
    let mut selected = None;
    let limit = raw
        .as_deref()
        .and_then(|q| reqwest::Url::parse(&format!("http://127.0.0.1/?{q}")).ok())
        .and_then(|u| {
            let mut limit = None;
            for (k, v) in u.query_pairs() {
                if k == "protocol" {
                    selected = match v.as_ref() {
                        "chat" => Some(Wire::Chat),
                        "responses" => Some(Wire::Responses),
                        "messages" => Some(Wire::Messages),
                        _ => None,
                    };
                }
                if k == "limit" {
                    limit = v.parse::<usize>().ok();
                }
            }
            limit
        });
    let settings = app.settings.read().await;
    let anthropic = client == Client::ClaudeCode
        || selected == Some(Wire::Messages)
        || headers.contains_key("anthropic-version");
    if anthropic {
        selected = Some(Wire::Messages);
    }
    let data: Vec<_> = settings.routes.iter().filter(|r| r.client == client && selected.is_none_or(|w| w == r.wire)).map(|r| {
        if anthropic { json!({"id":r.alias,"display_name":r.display_name,"type":"model","created_at":"2024-01-01T00:00:00Z"}) }
        else { json!({"id":r.alias,"name":r.display_name,"object":"model","created":1704067200,"owned_by":"vulcan","protocol":r.wire}) }
    }).collect();
    if anthropic {
        let after = raw
            .as_deref()
            .and_then(|q| reqwest::Url::parse(&format!("http://127.0.0.1/?{q}")).ok())
            .and_then(|u| {
                u.query_pairs()
                    .find(|(k, _)| k == "after_id")
                    .map(|(_, v)| v.into_owned())
            });
        let start = after
            .and_then(|id| {
                data.iter()
                    .position(|i| i["id"].as_str() == Some(&id))
                    .map(|n| n + 1)
            })
            .unwrap_or(0);
        let end = data.len().min(start + limit.unwrap_or(100).clamp(1, 1000));
        let batch = &data[start..end];
        Ok(Json(
            json!({"data":batch,"has_more":end<data.len(),"first_id":batch.first().map(|m|&m["id"]),"last_id":batch.last().map(|m|&m["id"])}),
        ))
    } else {
        Ok(Json(json!({"object":"list","data":data})))
    }
}

pub async fn chat(
    State(app): State<App>,
    Path(slug): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    forward(
        app,
        slug,
        headers,
        body,
        Wire::Chat,
        "chat/completions",
        None,
    )
    .await
}
pub async fn responses(
    State(app): State<App>,
    Path(slug): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    forward(app, slug, headers, body, Wire::Responses, "responses", None).await
}
pub async fn compact(
    State(app): State<App>,
    Path(slug): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    forward(
        app,
        slug,
        headers,
        body,
        Wire::Responses,
        "responses/compact",
        None,
    )
    .await
}

pub async fn messages(
    State(app): State<App>,
    Path(slug): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    forward(app, slug, headers, body, Wire::Messages, "messages", query).await
}
pub async fn count(
    State(app): State<App>,
    Path(slug): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    forward(
        app,
        slug,
        headers,
        body,
        Wire::Messages,
        "messages/count_tokens",
        query,
    )
    .await
}

struct Ticket {
    ledger: Ledger,
    row: Option<Record>,
    usage: Usage,
    final_usage: bool,
}
impl Ticket {
    fn observe(&mut self, value: &Value, wire: Wire) {
        self.usage.update(value, wire.is_anthropic());
        if value.get("type").and_then(Value::as_str) == Some("message_delta")
            && value
                .pointer("/usage/output_tokens")
                .and_then(Value::as_u64)
                .is_some()
        {
            self.final_usage = true;
        }
    }
    fn finish(&mut self, outcome: &'static str) {
        if let Some(row) = &mut self.row {
            row.outcome = outcome;
        }
    }
}
impl Drop for Ticket {
    fn drop(&mut self) {
        if let Some(mut row) = self.row.take() {
            row.usage = self.usage;
            self.ledger.queue(row);
        }
    }
}

fn select_route<'a>(
    routes: &'a [Route],
    client: Client,
    wire: Wire,
    model: &str,
) -> Result<&'a Route, ApiError> {
    let own = routes.iter().filter(|r| r.client == client);
    let alias = route_alias(client, model);
    if let Some(route) = own.clone().find(|r| r.alias == alias) {
        if route.wire != wire {
            return Err(ApiError::bad("该别名未配置此 API 协议"));
        }
        return Ok(route);
    }
    if client == Client::Codex && wire == Wire::Responses && crate::config::text(model, 256) {
        let compatible = own.filter(|r| r.wire == wire);
        let mut by_id = compatible.clone().filter(|r| r.model == model);
        if let Some(route) = by_id.next() {
            if by_id.next().is_some() {
                return Err(ApiError::bad(
                    "此上游模型 ID 对应多个 Codex 路由，请使用明确的模型别名",
                ));
            }
            return Ok(route);
        }
        // A saved Codex session can still send a retired model slug after a route rename.
        // Only fall back if there is exactly one choice; never guess between providers.
        let mut compatible = compatible;
        if let (Some(route), None) = (compatible.next(), compatible.next()) {
            return Ok(route);
        }
    }
    Err(ApiError::new(
        StatusCode::NOT_FOUND,
        if client == Client::Codex && wire == Wire::Responses {
            "Codex 未配置该模型。请选择 Vulcan 的模型别名；若列表过期，请重新接入并重载 Codex。"
        } else {
            "此客户端未配置该模型别名"
        },
    ))
}

fn apply_reasoning(payload: &mut Value, route: &Route) {
    if let Some(limit) = route.max_output_tokens {
        let field = match route.wire {
            Wire::Chat => "max_completion_tokens",
            Wire::Responses => "max_output_tokens",
            Wire::Messages => "max_tokens",
        };
        if route.wire == Wire::Chat {
            payload.as_object_mut().unwrap().remove("max_tokens");
        }
        payload[field] = json!(limit);
    }
    if let Some(effort) = &route.reasoning_effort {
        let container = match route.wire {
            Wire::Chat => {
                payload["reasoning_effort"] = json!(effort);
                return;
            }
            Wire::Responses => "reasoning",
            Wire::Messages => "output_config",
        };
        if !payload[container].is_object() {
            payload[container] = json!({});
        }
        payload[container]["effort"] = json!(effort);
    }
}

async fn forward(
    app: App,
    slug: String,
    headers: HeaderMap,
    body: Bytes,
    wire: Wire,
    endpoint: &'static str,
    query: Option<String>,
) -> Result<Response, ApiError> {
    let client = client_for(&app, &slug, &headers)?;
    let started = Utc::now();
    let mut payload: Value = serde_json::from_slice(&body).map_err(ApiError::bad)?;
    let requested_model = payload
        .get("model")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::bad("缺少 model 字段"))?
        .to_owned();
    let (u, r, price) = {
        let s = app.settings.read().await;
        let r = select_route(&s.routes, client, wire, &requested_model)?;
        let price = billing::select(
            &app.pricing.read().await.rules,
            &r.upstream,
            &r.model,
            started,
        )
        .cloned();
        (
            s.actual(&r.upstream).expect("validated route").clone(),
            r.clone(),
            price,
        )
    };
    payload["model"] = json!(r.model);
    if endpoint != "messages/count_tokens" {
        apply_reasoning(&mut payload, &r);
    }
    if wire == Wire::Chat
        && u.request_chat_usage
        && payload.get("stream") == Some(&Value::Bool(true))
    {
        let opts = payload
            .as_object_mut()
            .unwrap()
            .entry("stream_options")
            .or_insert_with(|| json!({}));
        if opts.is_null() {
            *opts = json!({});
        }
        if let Some(opts) = opts.as_object_mut() {
            opts.insert("include_usage".into(), Value::Bool(true));
        }
    }
    let mut url = u
        .base()
        .map_err(ApiError::bad)?
        .join(endpoint)
        .map_err(ApiError::bad)?;
    if wire.is_anthropic()
        && query
            .as_deref()
            .is_some_and(|q| q.split('&').any(|p| p == "beta=true"))
    {
        url.set_query(Some("beta=true"));
    }
    if url.host_str() == Some("127.0.0.1") && url.port_or_known_default() == Some(app.port) {
        return Err(ApiError::bad("上游不能指向路由器自身"));
    }
    let mut ticket = Ticket {
        ledger: app.ledger.clone(),
        usage: Usage::default(),
        final_usage: false,
        row: (endpoint != "messages/count_tokens").then(|| Record {
            started,
            client: client.slug(),
            upstream: u.id.clone(),
            upstream_name: u.name.clone(),
            model: r.model.clone(),
            alias: r.alias.clone(),
            endpoint,
            status: None,
            outcome: "interrupted",
            usage: Usage::default(),
            price,
        }),
    };
    let outbound = app
        .http
        .post(url)
        .headers(upstream_headers(&u, wire, &headers))
        .json(&payload)
        .send();
    let response = match tokio::time::timeout(IDLE, outbound).await {
        Ok(Ok(r)) => r,
        _ => {
            ticket.finish("upstream_error");
            return Err(ApiError::upstream("连接上游失败或等候响应超时"));
        }
    };
    let status = response.status();
    if let Some(row) = &mut ticket.row {
        row.status = Some(status.as_u16());
    }
    // Do not pass Location or any cookies/credentials from the upstream to loopback clients.
    if status.is_redirection() {
        ticket.finish("upstream_error");
        return Err(ApiError::upstream("上游重定向已拒绝；请填写最终 Base URL"));
    }
    let ct = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|h| h.to_str().ok())
        .unwrap_or("");
    if status.is_success() && ct.starts_with("text/event-stream") {
        return Ok((
            status,
            [
                (header::CONTENT_TYPE, "text/event-stream"),
                (header::CACHE_CONTROL, "no-cache"),
                (header::HeaderName::from_static("x-accel-buffering"), "no"),
            ],
            Body::from_stream(events(response, ticket, requested_model, wire)),
        )
            .into_response());
    }
    let content_type = if ct.contains("json") {
        "application/json"
    } else {
        "text/plain; charset=utf-8"
    };
    let body = match bounded(response, JSON_LIMIT).await {
        Ok(b) => b,
        Err(e) => {
            ticket.finish("upstream_error");
            return Err(e);
        }
    };
    ticket.finish(if status.is_success() {
        "ok"
    } else {
        "upstream_error"
    });
    if status.is_success()
        && let Ok(mut value) = serde_json::from_slice(&body)
    {
        ticket.observe(&value, wire);
        rewrite(&mut value, &requested_model);
        return Ok((status, Json(value)).into_response());
    }
    Ok((status, [(header::CONTENT_TYPE, content_type)], body).into_response())
}

fn rewrite(v: &mut Value, alias: &str) {
    for path in ["/model", "/response/model", "/message/model"] {
        if let Some(m) = v.pointer_mut(path)
            && m.is_string()
        {
            *m = json!(alias);
        }
    }
}

struct Sse {
    frame: Vec<u8>,
    line_len: usize,
    cr: bool,
    oversized: bool,
}
impl Sse {
    fn new() -> Self {
        Self {
            frame: Vec::new(),
            line_len: 0,
            cr: false,
            oversized: false,
        }
    }
    fn push(&mut self, b: u8) -> Option<(Vec<u8>, bool)> {
        self.frame.push(b);
        if b == b'\n' {
            let end = self.line_len == 0 || (self.line_len == 1 && self.cr);
            self.line_len = 0;
            self.cr = false;
            if end {
                return Some((
                    std::mem::take(&mut self.frame),
                    !std::mem::take(&mut self.oversized),
                ));
            }
        } else {
            self.line_len = self.line_len.saturating_add(1);
            self.cr = b == b'\r';
        }
        if self.frame.len() >= EVENT_LIMIT {
            self.oversized = true;
            return Some((std::mem::take(&mut self.frame), false));
        }
        None
    }
}

fn events(
    response: reqwest::Response,
    mut ticket: Ticket,
    alias: String,
    wire: Wire,
) -> impl futures_util::Stream<Item = Result<Bytes, std::io::Error>> {
    async_stream::stream! {
        let mut upstream = response.bytes_stream();
        let mut parser = Sse::new();
        let mut failed = false;
        let mut complete = false;
        loop {
            match tokio::time::timeout(IDLE,upstream.next()).await {
                Ok(Some(Ok(chunk))) => {
                    for &b in &chunk {
                        if let Some((frame,parse)) = parser.push(b) {
                            let frame = if parse { patch_event(frame,&alias,wire,&mut ticket,&mut failed,&mut complete) } else { frame };
                            yield Ok(Bytes::from(frame));
                        }
                    }
                }
                Ok(None) => {
                    ticket.finish(if failed { "upstream_error" } else if complete { "ok" } else { "interrupted" });
                    if !parser.frame.is_empty() { yield Ok(Bytes::from(std::mem::take(&mut parser.frame))); }
                    break;
                }
                _ => {
                    ticket.finish("interrupted");
                    yield Err(std::io::Error::other("upstream stream interrupted"));
                    break;
                }
            }
        }
    }
}

fn patch_event(
    frame: Vec<u8>,
    alias: &str,
    wire: Wire,
    ticket: &mut Ticket,
    failed: &mut bool,
    complete: &mut bool,
) -> Vec<u8> {
    let Ok(raw) = std::str::from_utf8(&frame) else {
        return frame;
    };
    let data = raw
        .lines()
        .filter_map(|l| l.strip_prefix("data:"))
        .map(|v| v.strip_prefix(' ').unwrap_or(v))
        .collect::<Vec<_>>()
        .join("\n");
    if wire == Wire::Chat && data.trim() == "[DONE]" {
        *complete = true;
    }
    let Ok(mut value) = serde_json::from_str::<Value>(&data) else {
        return frame;
    };
    if value.get("error").is_some_and(|e| !e.is_null())
        || matches!(
            value.get("type").and_then(Value::as_str),
            Some("error" | "response.failed")
        )
    {
        *failed = true;
    }
    let kind = value.get("type").and_then(Value::as_str);
    *complete |= match wire {
        Wire::Chat => value
            .get("choices")
            .and_then(Value::as_array)
            .is_some_and(|choices| {
                choices
                    .iter()
                    .any(|c| c.get("finish_reason").is_some_and(Value::is_string))
            }),
        Wire::Messages => kind == Some("message_stop"),
        Wire::Responses => matches!(kind, Some("response.completed" | "response.incomplete")),
    };
    ticket.observe(&value, wire);
    // Anthropic's message_start output is only a partial count.
    if wire.is_anthropic() && !ticket.final_usage {
        ticket.usage.output = None;
    }
    if ["/model", "/response/model", "/message/model"]
        .iter()
        .all(|p| !value.pointer(p).is_some_and(Value::is_string))
    {
        return frame;
    }
    rewrite(&mut value, alias);
    let mut patched = String::new();
    let mut inserted = false;
    for l in raw.lines() {
        if l.starts_with("data:") {
            if !inserted {
                patched.push_str(&format!("data: {value}\n"));
                inserted = true;
            }
        } else if !l.is_empty() {
            patched.push_str(l);
            patched.push('\n');
        }
    }
    patched.push('\n');
    patched.into_bytes()
}

#[cfg(test)]
mod route_tests {
    use super::*;

    fn codex(alias: &str, upstream: &str, model: &str) -> Route {
        Route {
            client: Client::Codex,
            alias: alias.into(),
            display_name: alias.into(),
            upstream: upstream.into(),
            model: model.into(),
            wire: Wire::Responses,
            max_output_tokens: None,
            reasoning_effort: None,
        }
    }

    #[test]
    fn reasoning_overrides_are_optional_and_protocol_specific() {
        let mut route = codex("local", "one", "model");
        let original = json!({"model":"model", "max_tokens": 20, "reasoning":{"summary":"auto"}, "output_config":{"format":{"type":"text"}}});
        let mut payload = original.clone();
        apply_reasoning(&mut payload, &route);
        assert_eq!(payload, original);

        route.max_output_tokens = Some(100);
        route.reasoning_effort = Some("high".into());
        apply_reasoning(&mut payload, &route);
        assert_eq!(payload["max_output_tokens"], 100);
        assert_eq!(
            payload["reasoning"],
            json!({"summary":"auto", "effort":"high"})
        );

        route.wire = Wire::Chat;
        let mut payload = original.clone();
        apply_reasoning(&mut payload, &route);
        assert!(payload.get("max_tokens").is_none());
        assert_eq!(payload["max_completion_tokens"], 100);
        assert_eq!(payload["reasoning_effort"], "high");

        route.wire = Wire::Messages;
        let mut payload = original;
        apply_reasoning(&mut payload, &route);
        assert_eq!(payload["max_tokens"], 100);
        assert_eq!(
            payload["output_config"],
            json!({"format":{"type":"text"}, "effort":"high"})
        );
    }

    #[test]
    fn alias_wins_over_real_id_and_ambiguous_ids_are_rejected() {
        let routes = [
            codex("friendly", "one", "shared"),
            codex("shared", "two", "second"),
            codex("another", "three", "second"),
        ];
        let pick = |model| select_route(&routes, Client::Codex, Wire::Responses, model);
        assert_eq!(pick("shared").unwrap().upstream, "two");
        assert!(pick("second").is_err());
        assert!(pick("retired").is_err());
    }

    #[test]
    fn fallback_is_scoped_to_one_configured_codex_responses_route() {
        let own = codex("local", "one", "provider/model");
        let other = Route {
            client: Client::Generic,
            alias: "retired".into(),
            upstream: "other".into(),
            ..own.clone()
        };
        let routes = [other, own];
        let pick = |client, wire, model| select_route(&routes, client, wire, model);
        assert_eq!(
            pick(Client::Codex, Wire::Responses, "retired")
                .unwrap()
                .alias,
            "local"
        );
        assert!(pick(Client::Codex, Wire::Chat, "retired").is_err());
        assert!(pick(Client::Codex, Wire::Responses, "\n").is_err());
        assert!(pick(Client::Generic, Wire::Responses, "local").is_err());
    }
}
