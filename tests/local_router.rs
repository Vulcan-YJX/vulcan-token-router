use axum::{
    Json, Router,
    body::Body,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use reqwest::Client;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    net::TcpListener,
    path::Path,
    process::{Child, Command},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

async fn start(dir: &Path, port: u16) -> (Process, String, String, String, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_vulcan-token-router"));
    let mut child = Process(
        cmd.args(["--serve", "--port", &port.to_string()])
            .env("VULCAN_DATA_DIR", dir)
            .spawn()
            .unwrap(),
    );
    let base = format!("http://127.0.0.1:{port}");
    let http = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    for _ in 0..100 {
        if let Ok(r) = http.get(format!("{base}/health")).send().await
            && r.status().is_success()
        {
            let keys: Value =
                serde_json::from_slice(&std::fs::read(dir.join("keys.json")).unwrap()).unwrap();
            let k = |s: &str| keys.pointer(s).unwrap().as_str().unwrap().to_owned();
            return (
                child,
                base,
                k("/admin"),
                k("/clients/generic"),
                k("/clients/claude-code"),
            );
        }
        assert!(
            child.0.try_wait().unwrap().is_none(),
            "server exited unexpectedly"
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    panic!("server failed to become ready");
}

async fn chat(
    State(n): State<Arc<AtomicUsize>>,
    h: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    assert_eq!(h["authorization"], "Bearer upstream-secret");
    assert!(!h.contains_key("x-api-key"));
    assert_eq!(body["model"], "provider/model");
    n.fetch_add(1, Ordering::Relaxed);
    if body["stream"] == true {
        assert_eq!(body["stream_options"]["include_usage"], true);
        let events:[&'static [u8];3]=[b"data: {\"model\":\"provider/", b"model\",\"choices\":[]}\r\n\r\ndata: {\"usage\":{\"prompt_tokens\":1000,\"prompt_cache_hit_tokens\":400,", b"\"prompt_cache_miss_tokens\":600,\"completion_tokens\":100}}\n\ndata: [DONE]\n\n"];
        let chunks = futures_util::stream::iter(
            events.map(|b| Ok::<_, std::io::Error>(axum::body::Bytes::from_static(b))),
        );
        return (
            [("content-type", "text/event-stream")],
            Body::from_stream(chunks),
        )
            .into_response();
    }
    (
        StatusCode::OK,
        Json(json!({"model":"provider/model","choices":[{"message":{"content":"not recorded"}}]})),
    )
        .into_response()
}
async fn messages(h: HeaderMap, Json(body): Json<Value>) -> Response {
    assert_eq!(h["x-api-key"], "anthropic-key");
    assert_eq!(h["anthropic-version"], "2023-06-01");
    if body["model"] == "anthropic-next" {
        return Json(
            json!({"model":"anthropic-next","usage":{"input_tokens":3,"output_tokens":1}}),
        )
        .into_response();
    }
    assert_eq!(body["model"], "anthropic-model");
    if body["stream"] == true {
        return ([("content-type","text/event-stream")], "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"model\":\"anthropic-model\",\"usage\":{\"input_tokens\":100,\"output_tokens\":1,\"cache_read_input_tokens\":200,\"cache_creation_input_tokens\":50}}}\n\nevent: message_delta\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":15}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n").into_response();
    }
    Json(json!({"model":"anthropic-model","usage":{"input_tokens":10,"output_tokens":2}}))
        .into_response()
}

#[tokio::test]
async fn routes_local_protocols_and_persists_the_bill() {
    let n = Arc::new(AtomicUsize::new(0));
    let mock=Router::new()
        .route("/prefix/v1/models",get(|h:HeaderMap|async move {assert_eq!(h["authorization"],"Bearer upstream-secret");Json(json!({"data":[{"id":"provider/model"}]}))}))
        .route("/prefix/v1/chat/completions",post(chat))
        .route("/prefix/v1/responses",post(|h:HeaderMap,Json(body):Json<Value>| async move {
            assert_eq!(h["authorization"],"Bearer upstream-secret");
            if body["model"] == "provider/next" {
                assert_eq!(body["reasoning"]["effort"],"high");
                return Json(json!({"model":"provider/next","usage":{"input_tokens":4,"output_tokens":1}})).into_response();
            }
            assert_eq!(body["model"],"provider/model");
            if body["stream"]==true {
                return ([("content-type","text/event-stream")], "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"model\":\"provider/model\",\"usage\":{\"input_tokens\":40,\"input_tokens_details\":{\"cached_tokens\":5},\"output_tokens\":5}}}\n\n").into_response();
            }
            Json(json!({"model":"provider/model","usage":{"input_tokens":40,"input_tokens_details":{"cached_tokens":5},"output_tokens":5}})).into_response()
        }))
        .route("/prefix/v1/responses/compact", post(|Json(body): Json<Value>| async move {
            assert_eq!(body["model"], "provider/model");
            Json(json!({"model":"provider/model","output":[]}))
        }))
        .route("/v1/models",get(|h:HeaderMap, Query(q):Query<BTreeMap<String,String>>|async move {
            assert_eq!(h["x-api-key"],"anthropic-key");
            Json(if q.contains_key("after_id") {assert_eq!(q["after_id"],"anthropic-model");json!({"data":[{"id":"anthropic-next"}],"has_more":false})} else {json!({"data":[{"id":"anthropic-model"}],"has_more":true,"last_id":"anthropic-model"})})
        }))
        .route("/v1/messages",post(messages))
        .route("/v1/messages/count_tokens",post(|Json(body):Json<Value>|async move {assert_eq!(body["model"],"anthropic-model");Json(json!({"input_tokens":22}))}))
        .with_state(n.clone());
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let upstream = listener.local_addr().unwrap();
    let mock = tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let (mut child, base, admin, generic, claude) = start(&dir.path().join("data"), port).await;
    let http = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    assert_eq!(
        http.get(&base)
            .header("host", "evil.test")
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        http.get(&base)
            .header("origin", "http://evil.test")
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    for path in ["/", "/app.js", "/app.css"] {
        assert_eq!(
            http.get(format!("{base}{path}"))
                .send()
                .await
                .unwrap()
                .status(),
            404
        );
    }
    let price_api = format!("{base}/admin/pricing");
    assert_eq!(
        http.post(&price_api)
            .bearer_auth(&generic)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        http.get(format!("{base}/admin/settings"))
            .bearer_auth(&generic)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        http.get(format!("{base}/generic/v1/models"))
            .bearer_auth(&claude)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let conf = json!({"revision":0,"upstreams":[
        {"id":"u","name":"Upstream","base_url":format!("http://{upstream}/prefix/v1"),"api_key":"upstream-secret","protocols":["chat","responses"],"request_chat_usage":true,"default_model":"provider/model"},
        {"id":"a","name":"Anthropic","base_url":format!("http://{upstream}"),"api_key":"anthropic-key","protocols":["messages"]}],"routes":[
        {"client":"generic","alias":"local-chat","display_name":"自定义名称","upstream":"u","model":"provider/model","wire":"chat"},
        {"client":"generic","alias":"local-response","display_name":"Responses","upstream":"u","model":"provider/model","wire":"responses"},
        {"client":"vscode","alias":"local-response","display_name":"Vulcan for VS Code","upstream":"u","model":"provider/model","wire":"responses"},
        {"client":"codex","alias":"local-codex","display_name":"Codex VS Code","upstream":"u","model":"provider/model","wire":"responses"},
        {"client":"codex","alias":"codex-fast","reasoning_effort":"high","display_name":"Fast Codex","upstream":"u","model":"provider/next","wire":"responses"},
        {"client":"claude_code","alias":"local-claude","display_name":"Claude alias","upstream":"a","model":"anthropic-model","wire":"messages"},
        {"client":"claude_code","alias":"claude-fast","display_name":"Fast Claude","upstream":"a","model":"anthropic-next","wire":"messages"}]});
    let mut prices = json!({"rules":[
        {"label":"CNY regular","upstream":"u","model":"provider/model","currency":"CNY","input":"2","output":"3","cache_read":"1","cache_write":"0"},
        {"label":"USD pricing","upstream":"a","model":"anthropic-model","currency":"USD","input":"2","output":"4","cache_read":"1","cache_write":"3"}]});
    let save = || {
        http.put(format!("{base}/admin/settings"))
            .bearer_auth(&admin)
    };
    let public: Value = save()
        .json(&conf)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!public.to_string().contains("upstream-secret"));
    assert_eq!(save().json(&conf).send().await.unwrap().status(), 409);
    assert_eq!(save().json(&public).send().await.unwrap().status(), 200); // Omitted secrets survive edits.
    assert!(public.get("prices").is_none());
    let price_file = dir.path().join("data/pricing.json");
    assert_eq!(
        serde_json::from_slice::<Value>(&std::fs::read(&price_file).unwrap()).unwrap(),
        json!({"rules":[]})
    );
    let pricing = async || -> Value {
        http.post(&price_api)
            .bearer_auth(&admin)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap()
    };
    std::fs::write(&price_file, prices.to_string()).unwrap();
    let loaded = pricing().await;
    assert_eq!(loaded["rules"].as_array().unwrap().len(), 2);
    assert!(loaded["error"].is_null());
    std::fs::write(&price_file, b"{").unwrap();
    let invalid = pricing().await;
    assert!(invalid["error"].as_str().unwrap().contains("JSON"));
    assert_eq!(invalid["rules"], loaded["rules"]);
    std::fs::write(&price_file, prices.to_string()).unwrap();

    for (id, models) in [
        ("u", json!(["provider/model"])),
        ("a", json!(["anthropic-model", "anthropic-next"])),
    ] {
        let list: Value = http
            .post(format!("{base}/admin/models"))
            .bearer_auth(&admin)
            .json(&json!({"id":id}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(list["models"], models);
    }
    let list: Value = http
        .get(format!("{base}/generic/v1/models?protocol=chat"))
        .bearer_auth(&generic)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list["data"].as_array().unwrap().len(), 1);
    assert_eq!(list["data"][0]["name"], "自定义名称");
    let relay = |ep: &str, key: &str| http.post(format!("{base}/{ep}")).bearer_auth(key);
    let chat = "generic/v1/chat/completions";
    assert_eq!(
        relay(chat, &generic)
            .json(&json!({"model":"provider/model"}))
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    let s = relay(chat, &generic)
        .json(&json!({"model":"local-chat","stream":true}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(s.contains("\"model\":\"local-chat\"") && s.contains("[DONE]"));
    let plain: Value = relay(chat, &generic)
        .json(&json!({"model":"local-chat"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(plain["model"], "local-chat");
    let v: Value = relay("generic/v1/responses", &generic)
        .json(&json!({"model":"local-response"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["model"], "local-response");
    let s = relay("generic/v1/responses", &generic)
        .json(&json!({"model":"local-response","stream":true}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(s.contains("event: response.completed") && s.contains("\"model\":\"local-response\""));
    let s = relay("claude-code/v1/messages", &claude)
        .json(&json!({"model":"local-claude","stream":true}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(s.contains("\"model\":\"local-claude\"") && s.contains("event: message_delta"));
    let v: Value = relay("claude-code/v1/messages/count_tokens", &claude)
        .json(&json!({"model":"local-claude"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["input_tokens"], 22);
    let range = format!(
        "start={}&end={}&offset=0",
        chrono::Utc::now().date_naive().pred_opt().unwrap(),
        chrono::Utc::now().date_naive().succ_opt().unwrap()
    );
    let report = format!("{base}/admin/usage?{range}");
    let bill = async |url: &str| -> Value {
        http.get(url)
            .bearer_auth(&admin)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap()
    };
    let mut v = bill(&report).await;
    for _ in 0..20 {
        if v["totals"]["requests"] == 5 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
        v = bill(&report).await;
    }
    assert_eq!(
        v["totals"],
        json!({"requests":5,"missing":1,"unpriced":0,"overflow":0})
    );
    assert_eq!(n.load(Ordering::Relaxed), 2);
    assert!(
        v["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["cost_pico"] == "1900000000")
    );
    let currencies = v["by_currency"].as_array().unwrap();
    assert_eq!(
        currencies.iter().find(|v| v["currency"] == "CNY").unwrap()["cost_pico"],
        "2080000000"
    );
    assert_eq!(
        currencies.iter().find(|v| v["currency"] == "USD").unwrap()["cost_pico"],
        "610000000"
    );
    let filtered = bill(&format!("{report}&client=claude-code")).await;
    assert_eq!(filtered["totals"]["requests"], 1);
    assert_eq!(
        filtered["request_trend"]["buckets"]
            .as_array()
            .unwrap()
            .iter()
            .map(|bucket| bucket["requests"].as_u64().unwrap())
            .sum::<u64>(),
        1
    );

    prices["rules"][0]["label"] = json!("Updated price");
    prices["rules"][0]["input"] = json!("5");
    std::fs::write(&price_file, prices.to_string()).unwrap();
    let cli = Command::new(env!("CARGO_BIN_EXE_vulcan-token-router"))
        .args(["--reload-pricing", "--port", &port.to_string()])
        .env("VULCAN_DATA_DIR", dir.path().join("data"))
        .output()
        .unwrap();
    assert!(cli.status.success(), "{:?}", cli);
    assert_eq!(
        bill(&report).await["by_currency"],
        v["by_currency"],
        "old requests must not be repriced"
    );
    relay("generic/v1/responses", &generic)
        .json(&json!({"model":"local-response"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .bytes()
        .await
        .unwrap();
    let mut repriced = bill(&report).await;
    for _ in 0..20 {
        if repriced["totals"]["requests"] == 6 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
        repriced = bill(&report).await;
    }
    let latest = &repriced["rows"][0];
    assert_eq!(latest["rule"], "Updated price");
    assert_eq!(latest["cost_pico"], "195000000");
    http.post(format!("{base}/admin/stop"))
        .bearer_auth(&admin)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let mut stopped = false;
    for _ in 0..150 {
        if let Some(status) = child.0.try_wait().unwrap() {
            assert!(status.success());
            stopped = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert!(stopped, "Vulcan did not stop in time");
    let (_again, _, auth, _, _) = start(&dir.path().join("data"), port).await;
    assert_eq!(admin, auth);
    assert_eq!(bill(&report).await["totals"]["requests"], 6);

    let dashboard: Value = http
        .get(format!("{base}/admin/settings"))
        .bearer_auth(&admin)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(dashboard["vscode_managed_model_ids"], true);
    let vscode = dashboard["keys"]["vscode"].as_str().unwrap();
    let id = "vulcan/local-response";
    let request = json!({"model": id,"input":"test"});
    assert_eq!(
        relay("generic/v1/responses", &generic)
            .json(&request)
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    let response: Value = relay("vscode/v1/responses", vscode)
        .json(&request)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(response["model"], id);
    let streamed = relay("vscode/v1/responses", vscode)
        .json(&json!({"model":id,"stream":true}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(streamed.contains(id));
    let vscode_report = format!("{report}&client=vscode");
    let mut usage = bill(&vscode_report).await;
    for _ in 0..20 {
        if usage["totals"]["requests"] == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
        usage = bill(&vscode_report).await;
    }
    assert_eq!(usage["totals"]["requests"], 2);
    assert_eq!(usage["rows"][0]["alias"], "local-response");

    // A single desktop router can serve the two VS Code extensions concurrently.
    assert_eq!(dashboard["upstream_default_models"], true);
    assert_eq!(
        dashboard["settings"]["upstreams"][0]["default_model"],
        "provider/model"
    );
    let codex = dashboard["keys"]["codex"].as_str().unwrap();
    let (codex_ok, claude_ok) = tokio::join!(
        relay("codex/v1/responses", codex)
            .json(&json!({"model":"local-codex"}))
            .send(),
        relay("claude-code/v1/messages", &claude)
            .header("anthropic-version", "2023-06-01")
            .json(&json!({"model":"local-claude"}))
            .send()
    );
    let codex_ok: Value = codex_ok
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let claude_ok: Value = claude_ok
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(codex_ok["model"], "local-codex");
    assert_eq!(claude_ok["model"], "local-claude");
    assert_eq!(
        relay("codex/v1/responses", &claude)
            .json(&json!({"model":"local-codex"}))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );

    for (client, key, names, default, fast, display, endpoint, input) in [
        (
            "codex",
            codex,
            "name",
            "local-codex",
            "codex-fast",
            "Fast Codex",
            "responses",
            4,
        ),
        (
            "claude-code",
            claude.as_str(),
            "display_name",
            "local-claude",
            "claude-fast",
            "Fast Claude",
            "messages",
            3,
        ),
    ] {
        let list: Value = http
            .get(format!("{base}/{client}/v1/models"))
            .bearer_auth(key)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let models = list["data"].as_array().unwrap();
        assert_eq!(models.len(), 2);
        assert_eq!(models[0]["id"], default);
        assert_eq!(models[1]["id"], fast);
        assert_eq!(models[1][names], display);
        let reply: Value = relay(&format!("{client}/v1/{endpoint}"), key)
            .header("anthropic-version", "2023-06-01")
            .json(&json!({"model":fast}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(reply["model"], fast);
        // Only the second upstream model returns this token count.
        assert_eq!(reply["usage"]["input_tokens"], input);
    }
    assert_eq!(
        relay("codex/v1/responses", codex)
            .json(&json!({"model":"claude-fast"}))
            .send()
            .await
            .unwrap()
            .status(),
        404
    );

    // Existing Codex sessions may send a real upstream ID, rather than the catalog alias.
    let reply: Value = relay("codex/v1/responses", codex)
        .json(&json!({"model":"provider/next","reasoning":{"effort":"medium"}}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(reply["model"], "provider/next");
    assert_eq!(reply["usage"]["input_tokens"], 4);
    assert_eq!(
        relay("generic/v1/responses", &generic)
            .json(&json!({"model":"provider/model"}))
            .send()
            .await
            .unwrap()
            .status(),
        404
    );

    // Simulate a route removal without refreshing Codex's saved session/catalog.
    let mut single = conf.clone();
    single["revision"] = dashboard["settings"]["revision"].clone();
    single["routes"]
        .as_array_mut()
        .unwrap()
        .retain(|route| route["alias"] != "codex-fast");
    save()
        .json(&single)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let reply: Value = relay("codex/v1/responses/compact", codex)
        .json(&json!({"model":"removed-codex-alias"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(reply["model"], "removed-codex-alias");

    mock.abort();
}

#[tokio::test]
async fn syncs_missing_prices_from_the_entire_model_catalog() {
    let calls = Arc::new(AtomicUsize::new(0));
    let mock = Router::new()
        .route(
            "/v1/models",
            get(
                |State(calls): State<Arc<AtomicUsize>>,
                 headers: HeaderMap,
                 Query(query): Query<BTreeMap<String, String>>| async move {
                    assert_eq!(headers["x-api-key"], "test-price-key");
                    assert_eq!(headers["anthropic-version"], "2023-06-01");
                    assert!(!headers.contains_key("authorization"));
                    calls.fetch_add(1, Ordering::SeqCst);
                    let quote = json!({
                        "unit":"per_million_tokens", "currency":"USD", "input":"2",
                        "output":"3", "cache_read":"0.5", "cache_write":"1"
                    });
                    Json(match query.get("after_id").map(String::as_str) {
                        None => {
                            let mut incomplete = quote.clone();
                            incomplete.as_object_mut().unwrap().remove("cache_write");
                            json!({"data":[
                            {"id":"manual","pricing":quote},
                            {"id":"selected","pricing":incomplete}
                        ],"has_more":true,"last_id":"selected"})
                        }
                        Some("selected") => json!({"data":[
                        {"id":"future","pricing":quote},
                        {"id":"second-page","pricing":quote}
                    ],"has_more":false}),
                        _ => panic!("incorrect pagination cursor"),
                    })
                },
            ),
        )
        .with_state(calls.clone());
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let upstream = listener.local_addr().unwrap();
    let mock = tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });

    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let (_child, base, admin, generic, _) = start(&data, port).await;
    let http = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    http.put(format!("{base}/admin/settings"))
        .bearer_auth(&admin)
        .json(&json!({"revision":0,"upstreams":[{
            "id":"u","name":"Pricing catalog","protocols":["messages"],
            "base_url":format!("http://{upstream}"),"api_key":"test-price-key",
            "models":["manual","future"],"default_model":"selected"
        }]}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let file = data.join("pricing.json");
    std::fs::write(&file, json!({"rules":[
        {"label":"Manual","upstream":"u","model":"manual","currency":"CNY","input":"9","output":"18","cache_read":"0","cache_write":"0"},
        {"label":"Future","upstream":"u","model":"future","currency":"USD","from":"2099-01-01T00:00:00Z","input":"7","output":"8","cache_read":"0","cache_write":"0"}
    ]}).to_string()).unwrap();
    let sync = |key: &str, model: &str| {
        http.post(format!("{base}/admin/pricing/sync"))
            .bearer_auth(key)
            .json(&json!({"id":"u","model":model}))
    };
    assert_eq!(
        sync(&generic, "selected").send().await.unwrap().status(),
        401
    );
    assert_eq!(sync(&admin, "unknown").send().await.unwrap().status(), 400);
    let active: Value = sync(&admin, "manual")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(active["queried"], false);
    assert_eq!(active["priced"], true);
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    let result: Value = sync(&admin, "selected")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(result["queried"], true);
    assert_eq!(result["priced"], false);
    assert_eq!(result["added"], 1);
    let rules = &result["pricing"]["rules"];
    assert_eq!(rules.as_array().unwrap().len(), 3);
    assert_eq!(rules[0]["currency"], "CNY");
    assert_eq!(rules[0]["input"], "9");
    assert_eq!(rules[1]["input"], "7");
    assert_eq!(rules[1]["from"], "2099-01-01T00:00:00Z");
    assert_eq!(rules[2]["model"], "second-page");
    assert_eq!(rules[2]["cache_read"], "0.5");
    let disk: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(&disk["rules"], rules);

    std::fs::write(&file, "{").unwrap();
    assert_eq!(sync(&admin, "selected").send().await.unwrap().status(), 400);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(std::fs::read_to_string(file).unwrap(), "{");
    mock.abort();
}

#[tokio::test]
async fn migrates_legacy_pricing_once_and_starts_with_a_bad_pricing_file() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&data)
            .unwrap();
    }
    #[cfg(not(unix))]
    std::fs::create_dir(&data).unwrap();
    let settings = data.join("settings.json");
    std::fs::write(&settings, json!({"revision":7,"prices":[
        {"label":"Legacy","upstream":"former-upstream","model":"m","currency":"USD","input":"2","output":"3","cache_read":"0","cache_write":"0"}
    ]}).to_string()).unwrap();
    let temp_listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = temp_listener.local_addr().unwrap().port();
    drop(temp_listener);
    let (first, base, _, _, _) = start(&data, port).await;
    let prices = data.join("pricing.json");
    let disk: Value = serde_json::from_slice(&std::fs::read(&prices).unwrap()).unwrap();
    assert_eq!(disk["rules"][0]["label"], "Legacy");
    let disk: Value = serde_json::from_slice(&std::fs::read(&settings).unwrap()).unwrap();
    assert!(disk.get("prices").is_none());
    assert_eq!(disk["revision"], 7);
    drop(first);
    std::fs::write(&prices, "{}").unwrap();
    let (_second, _, admin, _, _) = start(&data, port).await;
    let state: Value = Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!("{base}/admin/pricing"))
        .bearer_auth(admin)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(state["rules"], json!([]));
    assert!(state["error"].as_str().unwrap().contains("JSON"));
    assert_eq!(std::fs::read_to_string(&prices).unwrap(), "{}");
}
