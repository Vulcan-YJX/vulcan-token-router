use super::{Edit, Path, PathBuf, Result, Snapshot, codex};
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
    baselines: &[(PathBuf, Option<Snapshot>)],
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
            let catalog = Edit::plan(path.to_owned(), baselines, |input| {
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
            let settings = Edit::plan(path.with_file_name("settings.json"), baselines, |input| {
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
            let mut settings = Edit::plan(path.to_owned(), baselines, |input| {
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
            let config = Edit::plan(path.to_owned(), baselines, |input| {
                codex::configure(input, &base, key, selected, &catalog)
            })?;
            let models: Vec<_> = routes.iter().enumerate().map(|(i,r)| {
                let level = codex::reasoning_level(r);
                let mut model = json!({"slug":r.alias,"display_name":r.display_name,
                "description":null,"supported_reasoning_levels":[],"shell_type":"shell_command","visibility":"list",
                "supported_in_api":true,"priority":i+1,"base_instructions":"You are a coding assistant.","support_verbosity":false,
                "truncation_policy":{"mode":"tokens","limit":10000},"context_window":64000,"experimental_supported_tools":[],
                "supports_reasoning_summaries":false,"supports_parallel_tool_calls":false});
                if let Some(level) = level {
                    model["default_reasoning_level"] = json!(level);
                    model["supported_reasoning_levels"] = json!([{"effort":level,"description":"Configured by the Vulcan route"}]);
                }
                model
            }).collect();
            let catalog = Edit::plan(catalog, baselines, |input| {
                ensure!(input.is_none(), "模型目录文件已存在，请先移走旧文件");
                json_text(&json!({"models":models}))
            })?;
            return Ok(vec![config, catalog]);
        }
        Client::Openclaw => {
            Edit::plan(path.to_owned(), baselines, |input| {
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
            let patch = Edit::plan(path.to_owned(), baselines, |input| {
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
            let credentials = Edit::plan(home.join(".credentials.yaml"), baselines, |input| {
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

pub(super) fn merge_restore(client: Client, edit: &Edit, now: &Snapshot) -> Result<String> {
    let parse = |default: Value| -> Result<_> {
        let before = edit
            .before
            .as_ref()
            .map(|s| parse_json(Some(s.text.trim_start_matches('\u{feff}')), default.clone()))
            .transpose()?;
        let after = parse_json(Some(&edit.after), default.clone())?;
        let current = parse_json(Some(now.text.trim_start_matches('\u{feff}')), default)?;
        Ok((before, after, current))
    };
    match client {
        Client::Vscode if edit.path.ends_with("chatLanguageModels.json") => {
            let (before, after, mut current) = parse(json!([]))?;
            let is_vulcan = |v: &Value| v["vendor"] == "customendpoint" && v["name"] == "Vulcan";
            let installed = after
                .as_array()
                .and_then(|v| v.iter().find(|v| is_vulcan(v)))
                .context("VS Code 接入备份缺少 Vulcan 模型组")?;
            let providers = current
                .as_array_mut()
                .context("VS Code 模型配置必须为数组")?;
            let mut managed = providers.iter().enumerate().filter(|(_, v)| is_vulcan(v));
            if let Some((index, provider)) = managed.next() {
                ensure!(
                    provider == installed
                        && managed.next().is_none()
                        && before
                            .as_ref()
                            .and_then(Value::as_array)
                            .is_none_or(|v| !v.contains(installed)),
                    "VS Code 的 Vulcan 模型组已被修改或重名，未覆盖"
                );
                providers.remove(index);
            }
            json_text(&current)
        }
        Client::Vscode | Client::ClaudeCode | Client::Openclaw => {
            let (mut before, after, current) = parse(json!({}))?;
            ensure!(
                before.as_ref().is_none_or(Value::is_object)
                    && after.is_object()
                    && current.is_object(),
                "客户端配置必须为 JSON 对象"
            );
            if client == Client::Openclaw {
                let providers = "/models/providers";
                if let Some(installed) = after.pointer(providers).and_then(Value::as_object) {
                    for (id, v) in installed.iter().filter(|(id, _)| id.starts_with("vulcan-")) {
                        if before
                            .as_ref()
                            .and_then(|b| b.pointer(providers))
                            .and_then(|p| p.get(id))
                            != Some(v)
                        {
                            ensure!(
                                current
                                    .pointer(providers)
                                    .and_then(|p| p.get(id))
                                    .is_none_or(|c| c == v),
                                "OpenClaw 的 Vulcan 供应商已被修改，未覆盖：{id}"
                            );
                        }
                    }
                }
                // OpenClaw accepts a scalar shorthand for the primary model. If
                // the current object has extra fields, restore that primary
                // semantically so the extra fields survive too.
                let model = "/agents/defaults/model";
                if current
                    .pointer(model)
                    .is_some_and(|v| v.is_object() && Some(v) != after.pointer(model))
                    && let Some(original) = before
                        .as_mut()
                        .and_then(|v| v.pointer_mut(model))
                        .filter(|v| v.is_string())
                {
                    *original = json!({"primary": original.clone()});
                }
            }
            let restored = restore_value(before.as_ref(), Some(&after), Some(&current));
            if restored.as_ref() == Some(&current) {
                return Ok(now.text.clone());
            }
            json_text(&restored.unwrap_or_else(|| json!({})))
        }
        Client::DeepseekHarness => restore_harness(edit, now),
        _ => bail!("此客户端不支持自动合并外部配置"),
    }
}

fn restore_harness(edit: &Edit, now: &Snapshot) -> Result<String> {
    let parse = |default: Yaml| -> Result<_> {
        let before = edit
            .before
            .as_ref()
            .map(|s| parse_yaml(Some(s.text.trim_start_matches('\u{feff}')), default.clone()))
            .transpose()?;
        let after = parse_yaml(Some(&edit.after), default.clone())?;
        let current = parse_yaml(Some(now.text.trim_start_matches('\u{feff}')), default)?;
        Ok((before, after, current))
    };
    let (restored, current) = if edit.path.ends_with(".credentials.yaml") {
        let (before, after, current) = parse(Yaml::Mapping(Mapping::new()))?;
        ensure!(
            before.as_ref().is_none_or(Yaml::is_mapping)
                && after.is_mapping()
                && current.is_mapping(),
            "Harness 凭据文件必须为 YAML 映射"
        );
        check_harness_entries(
            before.as_ref().and_then(|doc| doc.get("refs")),
            after.get("refs"),
            current.get("refs"),
            "VULCAN_DSH_",
        )?;
        let mut restored = restore_yaml(before.as_ref(), Some(&after), Some(&current))
            .unwrap_or_else(|| Yaml::Mapping(Mapping::new()));
        // If Vulcan created the schema version but external settings now need
        // the file, keep that version rather than restoring an invalid document.
        let root = yaml_object(&mut restored)?;
        if !root.is_empty()
            && !root.contains_key("version")
            && let Some(version) = current.get("version")
        {
            root.insert("version".into(), version.clone());
        }
        (restored, current)
    } else {
        let (before, after, current) = parse(Yaml::Sequence(vec![]))?;
        ensure!(
            before.as_ref().is_none_or(Yaml::is_sequence),
            "Harness profile 配置必须为 YAML 数组"
        );
        let before = before
            .as_ref()
            .and_then(Yaml::as_sequence)
            .map_or(&[][..], Vec::as_slice);
        let after = after
            .as_sequence()
            .context("Harness profile 配置必须为 YAML 数组")?;
        let mut restored = current
            .as_sequence()
            .context("Harness profile 配置必须为 YAML 数组")?
            .clone();
        // Match only the two patches Vulcan manages, by ID rather than file order.
        for id in ["llm-pi-ai", "agent-default-model"] {
            let original = find_patch(before, id)?.map(|i| &before[i]);
            let installed = find_patch(after, id)?.map(|i| &after[i]);
            let Some(index) = find_patch(&restored, id)? else {
                continue;
            };
            let patch = &restored[index];
            if id == "llm-pi-ai" {
                check_harness_entries(
                    original.and_then(harness_providers),
                    installed.and_then(harness_providers),
                    harness_providers(patch),
                    "vulcan-",
                )?;
            }
            let mut installed = installed.cloned();
            if original.is_none()
                && let Some(map) = installed.as_mut().and_then(Yaml::as_mapping_mut)
            {
                // Leave the ID on a newly added patch when it has external edits.
                map.remove("id");
                let mut without_id = patch.clone();
                if let Some(map) = without_id.as_mapping_mut() {
                    map.remove("id");
                }
                if let Some(mut value) = restore_yaml(None, installed.as_ref(), Some(&without_id)) {
                    yaml_object(&mut value)?.insert("id".into(), id.into());
                    restored[index] = value;
                } else {
                    restored.remove(index);
                }
            } else if let Some(value) = restore_yaml(original, installed.as_ref(), Some(patch)) {
                restored[index] = value;
            } else {
                restored.remove(index);
            }
        }
        (Yaml::Sequence(restored), current)
    };
    if restored == current {
        return Ok(now.text.clone());
    }
    yaml_text(&restored)
}

fn harness_providers(doc: &Yaml) -> Option<&Yaml> {
    doc.get("config").and_then(|config| config.get("providers"))
}

fn check_harness_entries(
    before: Option<&Yaml>,
    after: Option<&Yaml>,
    now: Option<&Yaml>,
    prefix: &str,
) -> Result<()> {
    if let Some(installed) = after.and_then(Yaml::as_mapping) {
        for (key, value) in installed {
            if key.as_str().is_some_and(|key| key.starts_with(prefix)) {
                ensure!(
                    before.and_then(|doc| doc.get(key)) == Some(value)
                        || now.and_then(|doc| doc.get(key)).is_none_or(|v| v == value),
                    "Harness 的 Vulcan 供应商或凭据引用已被修改，未覆盖"
                );
            }
        }
    }
    Ok(())
}

fn restore_yaml(before: Option<&Yaml>, after: Option<&Yaml>, now: Option<&Yaml>) -> Option<Yaml> {
    if before == after {
        return now.cloned();
    }
    if now == after {
        return before.cloned();
    }
    if before.is_none_or(Yaml::is_mapping)
        && let (Some(after), Some(now)) = (
            after.and_then(Yaml::as_mapping),
            now.and_then(Yaml::as_mapping),
        )
    {
        let before = before.and_then(Yaml::as_mapping);
        let mut restored = now.clone();
        for key in before
            .into_iter()
            .flat_map(Mapping::keys)
            .chain(after.keys())
        {
            if let Some(value) = restore_yaml(
                before.and_then(|b| b.get(key)),
                after.get(key),
                now.get(key),
            ) {
                restored.insert(key.clone(), value);
            } else {
                restored.remove(key);
            }
        }
        return (before.is_some() || !restored.is_empty()).then_some(Yaml::Mapping(restored));
    }
    now.cloned()
}

// Undo only the values that still match the previous Vulcan write. Changes
// made by the user become the baseline the next restore will return to.
fn restore_value(
    before: Option<&Value>,
    after: Option<&Value>,
    now: Option<&Value>,
) -> Option<Value> {
    if before == after {
        return now.cloned();
    }
    if now == after {
        return before.cloned();
    }
    if before.is_none_or(Value::is_object)
        && let (Some(after), Some(now)) = (
            after.and_then(Value::as_object),
            now.and_then(Value::as_object),
        )
    {
        let before = before.and_then(Value::as_object);
        let mut restored = now.clone();
        let keys: HashSet<_> = before
            .into_iter()
            .flat_map(Map::keys)
            .chain(after.keys())
            .collect();
        for key in keys {
            if let Some(value) = restore_value(
                before.and_then(|b| b.get(key)),
                after.get(key),
                now.get(key),
            ) {
                restored.insert(key.clone(), value);
            } else {
                restored.remove(key);
            }
        }
        if before.is_none() && restored.is_empty() {
            return None;
        }
        return Some(Value::Object(restored));
    }
    now.cloned()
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
    fn safe_yaml(value: &Yaml) -> bool {
        match value {
            Yaml::Tagged(_) => false,
            Yaml::Sequence(values) => values.iter().all(safe_yaml),
            Yaml::Mapping(values) => values
                .iter()
                .all(|(key, value)| safe_yaml(key) && safe_yaml(value)),
            _ => true,
        }
    }
    ensure!(safe_yaml(&doc), "此 YAML 使用特殊标签，不能安全自动修改");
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
fn find_patch(patches: &[Yaml], id: &str) -> Result<Option<usize>> {
    let mut hits = patches
        .iter()
        .enumerate()
        .filter(|(_, p)| p["id"].as_str() == Some(id));
    match hits.next() {
        Some((i, _)) => {
            ensure!(hits.next().is_none(), "Harness profile 重复配置了 {id}");
            Ok(Some(i))
        }
        None => Ok(None),
    }
}

fn profile_config<'a>(patches: &'a mut Vec<Yaml>, id: &str) -> Result<&'a mut Mapping> {
    let index = match find_patch(patches, id)? {
        Some(i) => i,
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
