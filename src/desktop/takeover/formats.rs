use super::{Edit, Path, Result, codex};
use crate::{
    config::{Client, Route, Wire, vscode_model_id},
    desktop::snippets::{WIRES, adapter, api_type, endpoint, wire_slug},
};
use anyhow::{Context, bail, ensure};
use serde_json::{Map, Value, json};
use serde_yaml_ng::{Mapping, Value as Yaml};
use std::collections::HashSet;

pub(super) fn plan(
    client: Client,
    path: &Path,
    port: u16,
    key: &str,
    routes: &[&Route],
    selected: &Route,
) -> Result<Vec<Edit>> {
    let root = format!("http://127.0.0.1:{port}/{}", client.slug());
    let base = format!("{root}/v1");
    let url = |w: Wire| if w.is_anthropic() { &root } else { &base };
    let groups = || {
        WIRES.into_iter().filter_map(|wire| {
            let models: Vec<_> = routes
                .iter()
                .filter(|r| r.wire == wire)
                .map(|r| json!({"id":r.alias,"name":r.display_name}))
                .collect();
            (!models.is_empty()).then_some((wire, models))
        })
    };
    let simple = match client {
        Client::Vscode => {
            let mut ids = HashSet::new();
            for r in routes {
                ensure!(
                    ids.insert(vscode_model_id(&r.alias).to_ascii_lowercase()),
                    "VS Code 模型别名必须唯一（不区分大小写）"
                );
            }
            let models: Vec<_> = routes
                .iter()
                .map(|r| {
                    json!({"id":vscode_model_id(&r.alias),"name":r.display_name,
                "apiType":api_type(r.wire),"url":endpoint(&base,r.wire),"toolCalling":true,
                "vision":false,"maxInputTokens":64000,"maxOutputTokens":4096})
                })
                .collect();
            let catalog = Edit::plan(path.to_owned(), |input| {
                let mut doc = parse_json(input, json!([]))?;
                let providers = doc.as_array_mut().context("VS Code 模型配置必须为数组")?;
                ensure!(
                    !providers
                        .iter()
                        .any(|v| v["vendor"] == "customendpoint" && v["name"] == "Vulcan"),
                    "已存在名为 Vulcan 的 Custom Endpoint；请先在 VS Code 中移除或重命名旧配置"
                );
                ensure!(
                    !providers
                        .iter()
                        .filter_map(|g| g["models"].as_array())
                        .flatten()
                        .filter_map(|m| m["id"].as_str())
                        .any(|id| ids.contains(&id.to_ascii_lowercase())),
                    "已有模型使用 Vulcan 专用 ID，请先解决 VS Code 模型 ID 冲突"
                );
                providers.push(
                    json!({"name":"Vulcan","vendor":"customendpoint","apiKey":key,"models":models}),
                );
                json_text(&doc)
            })?;
            let settings = Edit::plan(path.with_file_name("settings.json"), |input| {
                let mut doc = parse_json(input, json!({}))?;
                object(&mut doc)?.insert(
                    "chat.defaultModel".into(),
                    json!(vscode_model_id(&selected.alias)),
                );
                json_text(&doc)
            })?;
            return Ok(vec![catalog, settings]);
        }
        Client::ClaudeCode => {
            let mut settings = Edit::plan(path.to_owned(), |input| {
                let mut doc = parse_json(input, json!({}))?;
                let settings = object(&mut doc)?;
                // CLI and VS Code read this same user configuration. Explicit options
                // expose gateway aliases even if discovery would hide them by name.
                let options: Vec<_> = routes
                    .iter()
                    .map(|r| json!({"model": r.alias, "label": r.display_name}))
                    .collect();
                settings.insert(
                    "modelPicker".into(),
                    json!({
                        "replaceBuiltInOptions": true,
                        "options": options,
                    }),
                );
                settings.insert("model".into(), json!(selected.alias));
                let vars = object_child(settings, "env")?;
                vars.remove("ANTHROPIC_API_KEY");
                // An env override would throw away a saved /model selection on restart.
                vars.remove("ANTHROPIC_MODEL");
                for (k, v) in [
                    ("ANTHROPIC_BASE_URL", root.as_str()),
                    ("ANTHROPIC_AUTH_TOKEN", key),
                    ("ANTHROPIC_DEFAULT_MODEL", &selected.alias),
                    ("ANTHROPIC_DEFAULT_SONNET_MODEL", &selected.alias),
                    ("ANTHROPIC_DEFAULT_OPUS_MODEL", &selected.alias),
                    ("ANTHROPIC_DEFAULT_HAIKU_MODEL", &selected.alias),
                    ("CLAUDE_CODE_SUBAGENT_MODEL", &selected.alias),
                    // Compatibility with clients older than modelPicker.
                    ("CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY", "1"),
                    ("ANTHROPIC_CUSTOM_MODEL_OPTION", &selected.alias),
                    ("ANTHROPIC_CUSTOM_MODEL_OPTION_NAME", &selected.display_name),
                ] {
                    vars.insert(k.to_owned(), json!(v));
                }
                json_text(&doc)
            })?;
            settings.switchable_models = routes.iter().map(|r| r.alias.clone()).collect();
            settings
        }
        Client::Codex => {
            let catalog = path.with_file_name(codex::CATALOG_FILE);
            let config = Edit::plan(path.to_owned(), |input| {
                codex::configure(input, &base, key, selected, &catalog)
            })?;
            let models: Vec<_> = routes.iter().enumerate().map(|(i,r)| json!({"slug":r.alias,"display_name":r.display_name,
                "description":null,"supported_reasoning_levels":[],"shell_type":"shell_command","visibility":"list",
                "supported_in_api":true,"priority":i+1,"base_instructions":"You are a coding assistant.","support_verbosity":false,
                "truncation_policy":{"mode":"tokens","limit":10000},"context_window":64000,"experimental_supported_tools":[],
                "supports_reasoning_summaries":false,"supports_parallel_tool_calls":false})).collect();
            let catalog = Edit::plan(catalog, |input| {
                ensure!(input.is_none(), "模型目录文件已存在，请先移走旧文件");
                json_text(&json!({"models":models}))
            })?;
            return Ok(vec![config, catalog]);
        }
        Client::Openclaw => {
            Edit::plan(path.to_owned(), |input| {
                let mut doc = parse_json(input, json!({}))?;
                let root = object(&mut doc)?;
                let providers = object_child(object_child(root, "models")?, "providers")?;
                for (wire, models) in groups() {
                    let id = format!("vulcan-{}", wire_slug(wire));
                    ensure!(
                        !providers.contains_key(&id),
                        "OpenClaw 已配置同名供应商：{id}"
                    );
                    providers.insert(id, json!({"baseUrl":url(wire),"api":adapter(wire),"apiKey":key,"models":models}));
                }
                let defaults = object_child(object_child(root, "agents")?, "defaults")?;
                let primary = format!("vulcan-{}/{}", wire_slug(selected.wire), selected.alias);
                let model = defaults.entry("model").or_insert_with(|| json!({}));
                if model.is_string() {
                    *model = json!({});
                }
                object(model)?.insert("primary".to_owned(), json!(primary));
                // If an allowlist is present, also make the new routes selectable.
                if let Some(allowed) = defaults.get_mut("models") {
                    let allowed = object(allowed)?;
                    for r in routes {
                        allowed
                            .entry(format!("vulcan-{}/{}", wire_slug(r.wire), r.alias))
                            .or_insert_with(|| json!({}));
                    }
                }
                json_text(&doc)
            })?
        }
        Client::DeepseekHarness => {
            let home = path
                .parent()
                .and_then(Path::parent)
                .filter(|p| p.file_name().is_some_and(|n| n == "profiles"))
                .and_then(Path::parent)
                .context(
                    "请选择 ~/.dsh/profiles/<profile>/cordis.patch.yml 或 DSH_HOME 下的同类路径",
                )?;
            let patch = Edit::plan(path.to_owned(), |input| {
                let mut doc = parse_yaml(input, Yaml::Sequence(vec![]))?;
                let patches = doc
                    .as_sequence_mut()
                    .context("Harness profile 配置必须为 YAML 数组")?;
                let llm = profile_config(patches, "llm-pi-ai")?;
                let providers = yaml_child(llm, "providers")?;
                for (wire, models) in groups() {
                    let id = format!("vulcan-{}", wire_slug(wire));
                    ensure!(
                        !providers.contains_key(id.as_str()),
                        "Harness 已配置同名供应商：{id}"
                    );
                    providers.insert(Yaml::String(id.clone()), serde_yaml_ng::to_value(json!({
                        "displayName":format!("Vulcan · {}",wire_slug(wire)),"api":adapter(wire),"baseURL":url(wire),
                        "apiKeyEnv":format!("VULCAN_DSH_{}_KEY",wire_slug(wire).to_ascii_uppercase()),"models":models
                    }))?);
                }
                let default = profile_config(patches, "agent-default-model")?;
                default.insert(
                    "provider".into(),
                    format!("vulcan-{}", wire_slug(selected.wire)).into(),
                );
                default.insert("model".into(), selected.alias.clone().into());
                default.remove("reasoningEffort");
                yaml_text(&doc)
            })?;
            let credentials = Edit::plan(home.join(".credentials.yaml"), |input| {
                let mut doc = parse_yaml(input, Yaml::Mapping(Mapping::new()))?;
                let root = yaml_object(&mut doc)?;
                if root.is_empty() {
                    root.insert("version".into(), 1.into());
                }
                ensure!(
                    root.get("version").and_then(Yaml::as_u64) == Some(1),
                    "Harness 凭据文件格式不受支持，请先启动新版 Harness 迁移凭据"
                );
                let refs = yaml_child(root, "refs")?;
                for (wire, _) in groups() {
                    let name = format!("VULCAN_DSH_{}_KEY", wire_slug(wire).to_ascii_uppercase());
                    if let Some(existing) = refs.get(name.as_str()) {
                        ensure!(
                            existing.as_str() == Some(key),
                            "Harness 凭据引用已存在：{name}"
                        );
                    }
                    refs.insert(name.into(), key.into());
                }
                yaml_text(&doc)
            })?;
            return Ok(vec![patch, credentials]);
        }
        Client::Generic => bail!("通用客户端不支持自动接入"),
    };
    Ok(vec![simple])
}

fn parse_json(input: Option<&str>, default: Value) -> Result<Value> {
    let Some(text) = input else {
        return Ok(default);
    };
    if text.trim().is_empty() {
        return Ok(default);
    }
    serde_json::from_str(text).or_else(|_| {
        // Parser messages may include configuration values, so do not surface them.
        json5::from_str(text).map_err(|_| anyhow::anyhow!("配置不是有效的 JSON / JSON5"))
    })
}
fn json_text(doc: &Value) -> Result<String> {
    Ok(serde_json::to_string_pretty(doc)? + "\n")
}
fn object(doc: &mut Value) -> Result<&mut Map<String, Value>> {
    doc.as_object_mut().context("配置字段应为对象")
}
fn object_child<'a>(
    doc: &'a mut Map<String, Value>,
    key: &str,
) -> Result<&'a mut Map<String, Value>> {
    object(doc.entry(key).or_insert_with(|| json!({})))
        .with_context(|| format!("字段 {key} 格式不匹配"))
}
fn parse_yaml(input: Option<&str>, default: Yaml) -> Result<Yaml> {
    let Some(text) = input else {
        return Ok(default);
    };
    // Do not rewrite profiles containing Harness executable/other YAML tags or YAML
    // directives: a generic YAML serializer cannot promise to preserve their meaning.
    ensure!(
        !text.contains("!!") && !text.lines().any(|l| l.starts_with('%')),
        "此 YAML 使用特殊标签或指令，不能安全自动修改"
    );
    let doc = serde_yaml_ng::from_str(text).map_err(|_| anyhow::anyhow!("配置不是有效的 YAML"))?;
    Ok(if doc == Yaml::Null && text.trim().is_empty() {
        default
    } else {
        doc
    })
}
fn yaml_text(doc: &Yaml) -> Result<String> {
    serde_yaml_ng::to_string(doc).map_err(|_| anyhow::anyhow!("无法保存 YAML 配置"))
}
fn yaml_object(doc: &mut Yaml) -> Result<&mut Mapping> {
    doc.as_mapping_mut().context("YAML 配置字段应为映射")
}
fn yaml_child<'a>(doc: &'a mut Mapping, key: &str) -> Result<&'a mut Mapping> {
    yaml_object(
        doc.entry(key.into())
            .or_insert_with(|| Yaml::Mapping(Mapping::new())),
    )
    .with_context(|| format!("字段 {key} 格式不匹配"))
}
fn profile_config<'a>(patches: &'a mut Vec<Yaml>, id: &str) -> Result<&'a mut Mapping> {
    let mut hits = patches
        .iter()
        .enumerate()
        .filter(|(_, p)| p["id"].as_str() == Some(id));
    let index = match hits.next() {
        Some((i, _)) => {
            ensure!(hits.next().is_none(), "Harness profile 重复配置了 {id}");
            i
        }
        None => {
            patches.push(serde_yaml_ng::to_value(json!({"id":id}))?);
            patches.len() - 1
        }
    };
    let patch = yaml_object(&mut patches[index])?;
    ensure!(
        !patch
            .get("disabled")
            .and_then(Yaml::as_bool)
            .unwrap_or(false),
        "Harness profile 已禁用 {id}"
    );
    yaml_child(patch, "config")
}
