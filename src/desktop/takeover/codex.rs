use super::{
    Edit, Journal, Snapshot, file_name, journal_path, load_journal, locked, snapshot, write,
};
use crate::config::{Client, Route};
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};
use toml_edit::{
    DocumentMut, InlineTable, Item, Table, TableLike, value,
    visit::{self, Visit},
};

pub(super) const CATALOG_FILE: &str = "vulcan-router-models.json";
const PROVIDER_ID: &str = "vulcan-router";
const EFFORT_FIELD: &str = "model_reasoning_effort";
const ROUTING_FIELDS: [&str; 4] = [
    "model",
    "model_provider",
    "model_catalog_json",
    EFFORT_FIELD,
];

// Arbitrary upstream values are valid in routes, but not necessarily in Codex's schema.
pub(super) fn reasoning_level(route: &Route) -> Option<&str> {
    route.reasoning_effort.as_deref().filter(|level| {
        matches!(
            *level,
            "none" | "minimal" | "low" | "medium" | "high" | "xhigh"
        )
    })
}

pub(super) fn selection(text: &str) -> Option<(String, &str, &str)> {
    let doc = toml_edit::Document::parse(text).ok()?;
    let model = doc.get("model")?;
    let span = model.span()?;
    Some((
        model.as_str()?.to_owned(),
        text.get(..span.start)?,
        text.get(span.end..)?,
    ))
}

pub(super) fn picker_change(edit: &Edit, current: &str) -> bool {
    // Compare bytes outside the value, including comments and formatting.
    let Some((alias, prefix, suffix)) = selection(current) else {
        return false;
    };
    edit.codex_models.contains(&alias)
        && selection(&edit.after)
            .is_some_and(|(_, before, after)| before == prefix && after == suffix)
}

fn parse_config(text: &str) -> Result<DocumentMut> {
    text.trim_start_matches('\u{feff}')
        .parse()
        .map_err(|_| anyhow::anyhow!("Codex 配置不是有效的 TOML，请检查后重试"))
}

pub(super) fn configure(
    input: Option<&str>,
    base: &str,
    key: &str,
    selected: &Route,
    catalog: &Path,
) -> Result<String> {
    let mut doc = parse_config(input.unwrap_or_default())?;
    let root = doc.as_table_mut();
    let fields = [
        ("model", selected.alias.as_str()),
        ("model_provider", PROVIDER_ID),
        (
            "model_catalog_json",
            catalog.to_str().context("模型目录路径不是 UTF-8")?,
        ),
    ];
    for (field, text) in fields
        .into_iter()
        .chain(reasoning_level(selected).map(|level| (EFFORT_FIELD, level)))
    {
        if let Some(old) = root.get_mut(field) {
            let old = old
                .as_value_mut()
                .with_context(|| format!("Codex 的 {field} 必须为字符串"))?;
            ensure!(old.is_str(), "Codex 的 {field} 必须为字符串");
            let mut new = toml_edit::Value::from(text);
            *new.decor_mut() = old.decor().clone();
            *old = new;
        } else {
            root.insert(field, value(text));
        }
    }
    if !root.contains_key("model_providers") {
        root.insert("model_providers", Item::Table(Table::new()));
    }
    let providers = root
        .get_mut("model_providers")
        .and_then(Item::as_table_like_mut)
        .context("Codex 的 model_providers 必须为表")?;
    ensure!(
        !providers.contains_key(PROVIDER_ID),
        "Codex 已配置同名供应商 vulcan-router"
    );
    let mut provider = InlineTable::new();
    for (k, v) in [
        ("name", "Vulcan"),
        ("base_url", base),
        ("experimental_bearer_token", key),
        ("wire_api", "responses"),
    ] {
        provider.insert(k, v.into());
    }
    provider.insert("supports_websockets", false.into());
    provider.insert("requires_openai_auth", false.into());
    providers.insert(PROVIDER_ID, value(provider));
    Ok(doc.to_string())
}
// Only a provider with exactly Vulcan's applied fields and values is safe to remove.
// TOML spelling and the choice of inline vs. expanded table are not ownership signals.
fn same_provider(current: &dyn TableLike, applied: &dyn TableLike) -> bool {
    current.len() == applied.len()
        && applied.iter().all(|(key, expected)| {
            current.get(key).is_some_and(|actual| {
                if let Some(text) = expected.as_str() {
                    actual.as_str() == Some(text)
                } else if let Some(flag) = expected.as_bool() {
                    actual.as_bool() == Some(flag)
                } else {
                    false
                }
            })
        })
}

#[derive(Default)]
struct References {
    provider: bool,
    catalog: bool,
}

impl<'doc> Visit<'doc> for References {
    fn visit_table_like_kv(&mut self, key: &'doc str, item: &'doc Item) {
        match key {
            "model_provider" if item.as_str() == Some(PROVIDER_ID) => self.provider = true,
            "model_catalog_json"
                if item.as_str().and_then(|s| Path::new(s).file_name())
                    == Some(CATALOG_FILE.as_ref()) =>
            {
                self.catalog = true;
            }
            _ => visit::visit_table_like_kv(self, key, item),
        }
    }
}

fn merge_restore(edit: &Edit, now: &Snapshot) -> Result<String> {
    let before = parse_config(edit.before.as_ref().map_or("", |s| &s.text))?;
    let after = parse_config(&edit.after)?;
    let mut current = parse_config(&now.text)?;
    let applied_provider = after
        .get("model_providers")
        .and_then(Item::as_table_like)
        .and_then(|t| t.get(PROVIDER_ID))
        .and_then(Item::as_table_like)
        .context("接入备份缺少 Vulcan 供应商记录")?;

    // Three-way restore of only the fields written at takeover. Missing or different
    // current values are external edits, so do not repopulate them from an old snapshot.
    let mut changed = false;
    for field in ROUTING_FIELDS {
        let applied = after.get(field).and_then(Item::as_str);
        if applied.is_none() || applied == before.get(field).and_then(Item::as_str) {
            continue;
        }
        let Some(current_value) = current.get(field) else {
            continue;
        };
        let current_text = current_value
            .as_str()
            .with_context(|| format!("Codex 的 {field} 必须为字符串"))?;
        if Some(current_text) != applied {
            continue;
        }
        if let Some(old) = before.get(field) {
            let mut restored = old.clone();
            if let (Some(v), Some(existing)) = (restored.as_value_mut(), current_value.as_value()) {
                *v.decor_mut() = existing.decor().clone();
            }
            current[field] = restored;
        } else {
            current.remove(field);
        }
        changed = true;
    }
    if let Some(providers) = current.get_mut("model_providers") {
        let providers = providers
            .as_table_like_mut()
            .context("Codex 的 model_providers 必须为表")?;
        if let Some(provider) = providers.get(PROVIDER_ID) {
            ensure!(
                provider
                    .as_table_like()
                    .is_some_and(|p| same_provider(p, applied_provider)),
                "Vulcan 供应商条目也被外部修改，无法安全移除。请先检查备份"
            );
            providers.remove(PROVIDER_ID);
            if providers.is_empty() && !before.contains_key("model_providers") {
                current.remove("model_providers");
            }
            changed = true;
        }
    }
    check_references(&current)?;
    if !changed {
        return Ok(now.text.clone());
    }
    let bom = if now.text.starts_with('\u{feff}') {
        "\u{feff}"
    } else {
        ""
    };
    Ok(format!("{bom}{current}"))
}

fn check_references(doc: &DocumentMut) -> Result<()> {
    let mut references = References::default();
    references.visit_document(doc);
    ensure!(
        !references.provider && !references.catalog,
        "Codex 仍有配置引用 Vulcan 供应商或模型目录，请先移除这些引用再重试"
    );
    Ok(())
}

fn check_unchanged(edit: &Edit, expected: &Option<Snapshot>) -> Result<()> {
    ensure!(
        &snapshot(&edit.path)? == expected,
        "配置在恢复过程中又被修改，未覆盖：{}。请先停止其他工具改写 Codex 配置",
        edit.path.display()
    );
    Ok(())
}

#[derive(Serialize)]
struct RecoveryBackup<'a> {
    previous_journal: &'a Journal,
    current_config: &'a Option<Snapshot>,
    current_catalog: &'a Option<Snapshot>,
}

pub(in crate::desktop) fn preserve_changes_and_disable(dir: &Path) -> Result<()> {
    let _lock = locked(dir)?;
    preserve_changes_and_disable_locked(dir, |_| Ok(()))
}

pub(super) fn preserve_changes_and_disable_locked(
    dir: &Path,
    preflight: impl FnOnce(&[(PathBuf, Option<Snapshot>)]) -> Result<()>,
) -> Result<()> {
    let record = journal_path(dir, Client::Codex);
    let journal = load_journal(&record)?.context("没有可恢复的 Codex 接入备份")?;
    let [config, catalog] = journal.files.as_slice() else {
        anyhow::bail!("Codex 接入备份缺少配置文件或模型目录记录");
    };
    ensure!(
        config.path.file_name() == Some(file_name(Client::Codex).as_ref())
            && catalog.path == config.path.with_file_name(CATALOG_FILE)
            && catalog.before.is_none(),
        "Codex 接入备份里的文件信息不匹配"
    );
    let now_config = snapshot(&config.path)?;
    let now_catalog = snapshot(&catalog.path)?;
    ensure!(
        now_catalog.is_none() || catalog.matches_after(&now_catalog),
        "Vulcan 模型目录已被修改，未覆盖。请检查备份并保留当前版本副本后再处理"
    );
    let restored_config = if config.matches_after(&now_config) {
        // Preserve byte-exact restore for an unchanged file, even if only the
        // catalog caused the user to open recovery.
        if let Some(before) = &config.before {
            check_references(&parse_config(&before.text)?)?;
        }
        config.before.clone()
    } else {
        now_config
            .as_ref()
            .map(|now| {
                Ok::<_, anyhow::Error>(Snapshot {
                    text: merge_restore(config, now)?,
                    mode: now.mode,
                })
            })
            .transpose()?
    };
    preflight(&[
        (config.path.clone(), restored_config.clone()),
        (catalog.path.clone(), None),
    ])
    .context("无法安全合并外部改动，未覆盖现有配置")?;
    let save_backup = || -> Result<()> {
        let mut backup = tempfile::Builder::new()
            .prefix("client-switch-codex-recovery-")
            .suffix(".json")
            .tempfile_in(dir)?;
        serde_json::to_writer_pretty(
            &mut backup,
            &RecoveryBackup {
                previous_journal: &journal,
                current_config: &now_config,
                current_catalog: &now_catalog,
            },
        )?;
        backup.write_all(b"\n")?;
        backup.as_file().sync_all()?;
        backup.keep()?;
        Ok(())
    };
    save_backup().context("无法保存 Codex 恢复备份，未修改客户端文件")?;

    // External tools do not share Vulcan's lock. Recheck the snapshots before
    // changing files. Keep the original journal until all cleanup succeeds;
    // rerunning on a partially cleaned config skips the fields already restored.
    check_unchanged(catalog, &now_catalog)?;
    check_unchanged(config, &now_config)?;
    if restored_config != now_config {
        match &restored_config {
            Some(restored) => write(&config.path, &restored.text, restored.mode)?,
            None => fs::remove_file(&config.path)?,
        }
    }
    if now_catalog.is_some() {
        check_unchanged(config, &restored_config)?;
        check_unchanged(catalog, &now_catalog)?;
        fs::remove_file(&catalog.path).context("无法清理 Vulcan 模型目录")?;
    }
    fs::remove_file(record).context("配置已清理，但未能移除旧接入记录")
}
