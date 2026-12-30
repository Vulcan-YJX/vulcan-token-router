//! Explicit, reversible writes to the current user's client configuration.
mod codex;
mod formats;

pub(super) use codex::preserve_changes_and_disable;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    env, fs,
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
};

use crate::{
    config,
    config::{Client, Route},
    platform,
};

#[derive(Default)]
pub(super) enum Status {
    #[default]
    Off,
    Managed {
        path: PathBuf,
        health: Health,
        codex_model: Option<String>,
    },
}
#[derive(PartialEq, Eq)]
pub(super) enum Health {
    Applied,
    Partial,
    Conflict,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Snapshot {
    text: String,
    mode: Option<u32>,
}
#[derive(Serialize, Deserialize)]
struct Edit {
    path: PathBuf,
    before: Option<Snapshot>,
    after: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    switchable_models: Vec<String>,
    #[serde(skip)]
    codex_models: Vec<String>,
}
#[derive(Serialize, Deserialize)]
struct Journal {
    alias: String,
    files: Vec<Edit>,
}

fn env_path(name: &str) -> Option<PathBuf> {
    env::var_os(name)
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
}

pub(super) fn file_name(client: Client) -> &'static str {
    match client {
        Client::Vscode => "chatLanguageModels.json",
        Client::ClaudeCode => "settings.json",
        Client::Codex => "config.toml",
        Client::Openclaw => "openclaw.json",
        Client::DeepseekHarness => "cordis.patch.yml",
        Client::Generic => "",
    }
}

pub(super) fn defaults(client: Client) -> Vec<PathBuf> {
    let home = platform::home();
    let user_dir = |name: &str| home.as_ref().map(|p| p.join(name));
    let path = match client {
        Client::Vscode => {
            let dir = if cfg!(target_os = "linux") {
                env_path("XDG_CONFIG_HOME").or_else(|| user_dir(".config"))
            } else if cfg!(windows) {
                env_path("APPDATA").or_else(|| user_dir("AppData/Roaming"))
            } else {
                user_dir("Library/Application Support")
            };
            let Some(dir) = dir else { return vec![] };
            let mut paths = ["Code", "Code - Insiders"]
                .map(|edition| dir.join(edition).join("User").join(file_name(client)));
            paths.sort_by_key(|p| (!p.is_file(), !p.parent().is_some_and(Path::is_dir)));
            return paths.to_vec();
        }
        Client::ClaudeCode => env_path("CLAUDE_CONFIG_DIR").or_else(|| user_dir(".claude")),
        Client::Codex => env_path("CODEX_HOME").or_else(|| user_dir(".codex")),
        Client::Openclaw => {
            if let Some(path) = env_path("OPENCLAW_CONFIG_PATH") {
                return vec![path];
            }
            env_path("OPENCLAW_STATE_DIR")
                .or_else(|| env_path("OPENCLAW_HOME").map(|p| p.join(".openclaw")))
                .or_else(|| user_dir(".openclaw"))
        }
        Client::DeepseekHarness => {
            let Some(home) = env_path("DSH_HOME").or_else(|| user_dir(".dsh")) else {
                return vec![];
            };
            let profiles = home.join("profiles");
            let mut paths: Vec<_> = fs::read_dir(&profiles)
                .into_iter()
                .flatten()
                .flatten()
                .map(|p| p.path())
                .filter(|p| p.is_dir())
                .map(|p| p.join(file_name(client)))
                .collect();
            paths.sort();
            if let Some(i) = paths
                .iter()
                .position(|p| p == &profiles.join("web/cordis.patch.yml"))
            {
                paths.swap(0, i);
            }
            if paths.is_empty() {
                paths.push(profiles.join("web/cordis.patch.yml"));
            }
            return paths;
        }
        Client::Generic => None,
    };
    path.into_iter()
        .map(|p| p.join(file_name(client)))
        .collect()
}

fn locked(dir: &Path) -> Result<fs::File> {
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join("client-switch.lock"))?;
    lock.try_lock()
        .context("另一个 Vulcan 窗口正在修改接入配置，请稍后重试")?;
    Ok(lock)
}

fn journal_path(dir: &Path, client: Client) -> PathBuf {
    dir.join(format!("client-switch-{}.json", client.slug()))
}
fn load_journal(path: &Path) -> Result<Option<Journal>> {
    match fs::read(path) {
        Ok(bytes) => {
            let mut journal: Journal =
                serde_json::from_slice(&bytes).context("接入备份无法读取")?;
            ensure!(!journal.files.is_empty(), "接入备份缺少文件记录");
            // Older journals also contain the exact catalog installed at takeover.
            if let [config, catalog] = journal.files.as_mut_slice()
                && config.path.ends_with(file_name(Client::Codex))
                && catalog.path == config.path.with_file_name(codex::CATALOG_FILE)
                && let Ok(data) = serde_json::from_str::<serde_json::Value>(&catalog.after)
                && let Some(models) = data["models"].as_array()
            {
                config.codex_models = models
                    .iter()
                    .filter_map(|m| m["slug"].as_str().map(str::to_owned))
                    .collect();
            }
            Ok(Some(journal))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub(super) fn status(dir: &Path, client: Client) -> Result<Status> {
    let _lock = locked(dir)?;
    status_locked(dir, client)
}

fn status_locked(dir: &Path, client: Client) -> Result<Status> {
    let Some(journal) = load_journal(&journal_path(dir, client))? else {
        return Ok(Status::Off);
    };
    let mut health = Health::Applied;
    let mut codex_model = None;
    for f in &journal.files {
        match snapshot(&f.path) {
            Ok(now) if f.matches_after(&now) => {
                if client == Client::Codex && f.path.ends_with(file_name(client)) {
                    codex_model =
                        now.and_then(|s| codex::selection(&s.text).map(|(alias, ..)| alias));
                }
            }
            Ok(now) if f.matches_before(&now) => health = Health::Partial,
            _ => {
                health = Health::Conflict;
                break;
            }
        }
    }
    Ok(Status::Managed {
        path: journal.files[0].path.clone(),
        health,
        codex_model,
    })
}

fn snapshot(path: &Path) -> Result<Option<Snapshot>> {
    const LIMIT: u64 = 8 * 1024 * 1024;
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    ensure!(
        meta.is_file(),
        "不是普通文件或使用了符号链接：{}",
        path.display()
    );
    ensure!(meta.len() <= LIMIT, "配置文件过大：{}", path.display());
    let mut text = String::new();
    fs::File::open(path)?
        .take(LIMIT + 1)
        .read_to_string(&mut text)
        .with_context(|| format!("无法读取 UTF-8 配置：{}", path.display()))?;
    ensure!(
        text.len() as u64 <= LIMIT,
        "配置文件过大：{}",
        path.display()
    );
    #[cfg(unix)]
    let mode = {
        use std::os::unix::fs::PermissionsExt;
        Some(meta.permissions().mode() & 0o777)
    };
    #[cfg(not(unix))]
    let mode = {
        ensure!(
            !meta.permissions().readonly(),
            "配置文件为只读：{}",
            path.display()
        );
        None
    };
    Ok(Some(Snapshot { text, mode }))
}

fn write(path: &Path, content: &str, mode: Option<u32>) -> Result<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(path.parent().context("找不到配置目录")?)?;
    tmp.write_all(content.as_bytes())?;
    #[cfg(unix)]
    if let Some(mode) = mode {
        use std::os::unix::fs::PermissionsExt;
        tmp.as_file()
            .set_permissions(fs::Permissions::from_mode(mode))?;
    }
    #[cfg(not(unix))]
    let _ = mode;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|err| err.error)?;
    Ok(())
}

impl Edit {
    fn plan(
        path: PathBuf,
        baselines: &[(PathBuf, Option<Snapshot>)],
        update: impl FnOnce(Option<&str>) -> Result<String>,
    ) -> Result<Self> {
        let before = match baselines.iter().find(|(candidate, _)| candidate == &path) {
            Some((_, before)) => before.clone(),
            None => snapshot(&path).with_context(|| format!("读取 {} 失败", path.display()))?,
        };
        let after = update(
            before
                .as_ref()
                .map(|s| s.text.trim_start_matches('\u{feff}')),
        )
        .with_context(|| format!("无法合并 {}", path.display()))?;
        Ok(Self {
            path,
            before,
            after,
            switchable_models: Vec::new(),
            codex_models: Vec::new(),
        })
    }
    fn matches_before(&self, now: &Option<Snapshot>) -> bool {
        now.as_ref().map(|s| (&s.text, s.mode)) == self.before.as_ref().map(|s| (&s.text, s.mode))
    }
    fn matches_after(&self, now: &Option<Snapshot>) -> bool {
        let Some(now) = now.as_ref().filter(|s| s.mode.is_none_or(|m| m == 0o600)) else {
            return false;
        };
        if now.text == self.after {
            return true;
        }
        if !self.codex_models.is_empty() {
            return codex::picker_change(self, &now.text);
        }
        if self.switchable_models.is_empty() {
            return false;
        }
        // Claude saves a picker choice to the top-level model key. Accept only
        // that change (or removal for Default), never unrelated settings edits.
        type JsonObject = serde_json::Map<String, serde_json::Value>;
        let (Ok(mut current), Ok(mut applied)) = (
            serde_json::from_str::<JsonObject>(&now.text),
            serde_json::from_str::<JsonObject>(&self.after),
        ) else {
            return false;
        };
        let selection = current.remove("model");
        applied.remove("model");
        selection.as_ref().is_none_or(|model| {
            model
                .as_str()
                .is_some_and(|alias| self.switchable_models.iter().any(|m| m == alias))
        }) && current == applied
    }
    fn check_restore(&self) -> Result<()> {
        let now = snapshot(&self.path)?;
        ensure!(
            self.matches_after(&now) || self.matches_before(&now),
            "配置已被外部修改，未覆盖：{}",
            self.path.display()
        );
        Ok(())
    }
    fn apply(&self) -> Result<()> {
        ensure!(
            self.matches_before(&snapshot(&self.path)?),
            "配置已被外部修改，未覆盖：{}",
            self.path.display()
        );
        write(&self.path, &self.after, Some(0o600))
            .with_context(|| format!("无法写入 {}", self.path.display()))
    }
    fn restore(&self) -> Result<()> {
        let now = snapshot(&self.path)?;
        if self.matches_before(&now) {
            return Ok(());
        }
        ensure!(
            self.matches_after(&now),
            "配置已被外部修改，未覆盖：{}",
            self.path.display()
        );
        match &self.before {
            Some(before) => write(&self.path, &before.text, before.mode),
            None => fs::remove_file(&self.path).map_err(Into::into),
        }
        .with_context(|| format!("无法恢复 {}", self.path.display()))
    }
}

fn primary_path(client: Client, path: &Path) -> Result<PathBuf> {
    ensure!(path.is_absolute(), "请输入客户端配置文件的绝对路径");
    let name = path.file_name().context("请输入配置文件，而不是目录")?;
    if client == Client::Openclaw {
        ensure!(
            path.extension()
                .is_some_and(|s| s == "json" || s == "json5"),
            "OpenClaw 配置必须为 JSON 或 JSON5 文件"
        );
    } else {
        ensure!(name == file_name(client), "请选择 {}", file_name(client));
    }
    let parent = path
        .parent()
        .context("找不到配置目录")?
        .canonicalize()
        .context("找不到配置目录。请先运行客户端或检查路径")?;
    Ok(parent.join(name))
}

#[cfg(test)]
fn enable(
    dir: &Path,
    client: Client,
    path: &Path,
    port: u16,
    key: &str,
    routes: &[Route],
    alias: &str,
) -> Result<()> {
    let _lock = locked(dir)?;
    enable_locked(dir, client, path, port, key, routes, alias)
}

fn enable_locked(
    dir: &Path,
    client: Client,
    path: &Path,
    port: u16,
    key: &str,
    routes: &[Route],
    alias: &str,
) -> Result<()> {
    ensure!(client != Client::Generic, "通用客户端不支持自动接入");
    let record = journal_path(dir, client);
    ensure!(
        load_journal(&record)?.is_none(),
        "已有接入备份，请先关闭接入或恢复配置"
    );
    let path = primary_path(client, path)?;
    // Do not allow one client's snapshot to cover a file already managed by another.
    let routes: Vec<_> = routes
        .iter()
        .filter(|r| r.client == client && client.allows(r.wire))
        .collect();
    let selected = routes
        .iter()
        .find(|r| r.alias == alias)
        .or_else(|| alias.is_empty().then(|| routes.first()).flatten())
        .context("找不到选中的模型路由，请刷新配置后重试")?;
    let files = formats::plan(client, &path, port, key, &routes, selected, &[])?;
    let data_dir = dir.canonicalize()?;
    ensure!(
        !files.iter().any(|edit| edit.path.starts_with(&data_dir)),
        "客户端配置不能位于 Vulcan 自身的数据目录"
    );
    for other in Client::ALL
        .into_iter()
        .filter(|c| *c != client && *c != Client::Generic)
    {
        if let Some(journal) = load_journal(&journal_path(dir, other))? {
            ensure!(
                !files
                    .iter()
                    .any(|f| journal.files.iter().any(|other| f.path == other.path)),
                "此文件已由另一个客户端管理"
            );
        }
    }
    let journal = Journal {
        alias: selected.alias.clone(),
        files,
    };
    config::save(&record, &journal).context("无法保存接入备份，未修改客户端配置")?;
    let mut applied: Vec<&Edit> = vec![];
    for edit in &journal.files {
        if let Err(error) = edit.apply() {
            for file in applied.into_iter().rev() {
                if let Err(recovery) = file.restore() {
                    bail!("{error:#}；回退未完成：{recovery:#}。已保留接入备份");
                }
            }
            fs::remove_file(&record).context("未能清理接入备份")?;
            return Err(error);
        }
        applied.push(edit);
    }
    Ok(())
}

/// Restore a safe baseline and apply all selected routes without releasing the
/// switch lock. Supported conflicts rebase the journal onto the external config.
pub(super) fn reapply<'a>(
    dir: &Path,
    client: Client,
    port: u16,
    key: &str,
    routes: &'a [Route],
    select: impl FnOnce(Option<&str>) -> &'a Route,
) -> Result<(bool, &'a Route)> {
    let _lock = locked(dir)?;
    let (path, preferred, recovered) = match status_locked(dir, client)? {
        Status::Off => (
            defaults(client)
                .into_iter()
                .next()
                .context("未找到客户端配置位置，请先初始化客户端")?,
            select(None),
            false,
        ),
        Status::Managed {
            path,
            health,
            codex_model,
            ..
        } => {
            let preferred = select(codex_model.as_deref());
            let preflight = |baselines: &[(PathBuf, Option<Snapshot>)]| {
                let path = primary_path(client, &path)?;
                let compatible: Vec<_> = routes
                    .iter()
                    .filter(|r| r.client == client && client.allows(r.wire))
                    .collect();
                formats::plan(client, &path, port, key, &compatible, preferred, baselines)?;
                Ok(())
            };
            match health {
                Health::Conflict if client == Client::Codex => {
                    codex::preserve_changes_and_disable_locked(dir, preflight)?;
                }
                Health::Conflict => recover_structured_locked(dir, client, preflight)?,
                Health::Applied | Health::Partial => disable_locked(dir, client)?,
            }
            (path, preferred, health != Health::Applied)
        }
    };
    enable_locked(dir, client, &path, port, key, routes, &preferred.alias)
        .context("应用客户端配置失败，请检查接入状态后重试")?;
    Ok((recovered, preferred))
}

fn recover_structured_locked(
    dir: &Path,
    client: Client,
    preflight: impl FnOnce(&[(PathBuf, Option<Snapshot>)]) -> Result<()>,
) -> Result<()> {
    let record = journal_path(dir, client);
    let journal = load_journal(&record)?.context("没有可恢复的客户端接入备份")?;
    let mut current = Vec::new();
    let mut baselines = Vec::new();
    for edit in &journal.files {
        let now = snapshot(&edit.path)?;
        let baseline = if edit.matches_after(&now) {
            edit.before.clone()
        } else if edit.matches_before(&now) {
            now.clone()
        } else {
            now.as_ref()
                .map(|snap| {
                    Ok::<_, anyhow::Error>(Snapshot {
                        text: formats::merge_restore(client, edit, snap)?,
                        mode: snap.mode,
                    })
                })
                .transpose()?
        };
        baselines.push((edit.path.clone(), baseline));
        current.push(now);
    }
    preflight(&baselines).context("无法安全合并外部改动，未覆盖现有配置")?;

    let save_backup = || -> Result<()> {
        let mut backup = tempfile::Builder::new()
            .prefix(&format!("client-switch-{}-recovery-", client.slug()))
            .suffix(".json")
            .tempfile_in(dir)?;
        serde_json::to_writer_pretty(
            &mut backup,
            &serde_json::json!({"previous_journal": journal, "current": current}),
        )?;
        backup.write_all(b"\n")?;
        backup.as_file().sync_all()?;
        backup.keep()?;
        Ok(())
    };
    save_backup().context("无法保存恢复备份，未修改客户端配置")?;
    let check_unchanged = |path: &Path, now: &Option<Snapshot>| -> Result<()> {
        ensure!(
            &snapshot(path)? == now,
            "配置在恢复过程中又被修改，未覆盖：{}",
            path.display()
        );
        Ok(())
    };
    for ((path, _), now) in baselines.iter().zip(&current) {
        check_unchanged(path, now)?;
    }
    for ((path, baseline), now) in baselines.iter().zip(&current) {
        check_unchanged(path, now)?;
        if baseline != now {
            match baseline {
                Some(baseline) => write(path, &baseline.text, baseline.mode)?,
                None => fs::remove_file(path)?,
            }
        }
    }
    fs::remove_file(record).context("配置已清理，但未能移除旧接入记录")
}

pub(super) fn disable(dir: &Path, client: Client) -> Result<()> {
    let _lock = locked(dir)?;
    disable_locked(dir, client)
}

fn disable_locked(dir: &Path, client: Client) -> Result<()> {
    let record = journal_path(dir, client);
    let Some(journal) = load_journal(&record)? else {
        return Ok(());
    };
    for edit in &journal.files {
        edit.check_restore()?;
    }
    for edit in &journal.files {
        edit.restore()?;
    }
    fs::remove_file(record).context("配置已恢复，但未能清理接入备份")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Wire;
    use serde_json::Value;

    fn route(client: Client, wire: Wire, alias: &str) -> Route {
        Route {
            client,
            wire,
            alias: alias.into(),
            display_name: format!("可见名称 {alias}"),
            upstream: "private-upstream".into(),
            model: "private-model-id".into(),
            max_output_tokens: None,
            reasoning_effort: None,
        }
    }
    const KEY: &str = "local-key-only";
    fn fixture() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("vulcan");
        fs::create_dir(&data).unwrap();
        (tmp, data)
    }
    fn enable_test(dir: &Path, client: Client, path: &Path, routes: &[Route]) -> Result<()> {
        enable(dir, client, path, 1234, KEY, routes, "")
    }

    fn read_json(path: &Path) -> Value {
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }

    #[test]
    fn vscode_adds_models_for_each_protocol_and_restores_original_jsonc() {
        let (tmp, dir) = fixture();
        let client = Client::Vscode;
        let path = tmp.path().join(file_name(client));
        let settings = path.with_file_name("settings.json");
        let before = "\u{feff}[\r\n // Keep this comment\r\n {\"name\": \"CC Switch\", \"vendor\": \"customendpoint\", \"models\":[{\"id\":\"r\"}]},\r\n]\r\n";
        let before_settings =
            "{\n // Old Chat model\n \"chat.defaultModel\": \"r\", \"editor.fontSize\": 13,\n}\n";
        fs::write(&path, before).unwrap();
        fs::write(&settings, before_settings).unwrap();
        let routes = [
            route(client, Wire::Messages, "m"),
            route(client, Wire::Chat, "c"),
            route(client, Wire::Responses, "r"),
        ];
        enable(&dir, client, &path, 1234, KEY, &routes, "r").unwrap();
        let applied = fs::read_to_string(&path).unwrap();
        let data: Value = serde_json::from_str(&applied).unwrap();
        assert_eq!(data[0]["name"], "CC Switch");
        assert_eq!(data[0]["models"][0]["id"], "r");
        assert_eq!(data[1]["apiKey"], KEY);
        for (i, path) in ["messages", "chat/completions", "responses"]
            .iter()
            .enumerate()
        {
            assert_eq!(
                data[1]["models"][i]["url"],
                format!("http://127.0.0.1:1234/vscode/v1/{path}")
            );
        }
        assert_eq!(data[1]["models"][0]["name"], "可见名称 m");
        assert_eq!(data[1]["models"][2]["id"], "vulcan/r");
        let applied_settings = fs::read_to_string(&settings).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&applied_settings).unwrap(),
            serde_json::json!({
                "chat.defaultModel": "vulcan/r", "editor.fontSize": 13
            })
        );
        assert!(!applied.contains("private-"));
        assert!(matches!(
            status(&dir, client).unwrap(),
            Status::Managed {
                health: Health::Applied,
                ..
            }
        ));
        assert!(enable_test(&dir, client, &path, &routes).is_err());
        fs::write(&settings, "{}").unwrap();
        assert!(disable(&dir, client).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), applied);
        fs::write(&settings, applied_settings).unwrap();
        disable(&dir, client).unwrap();
        disable(&dir, client).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), before);
        assert_eq!(fs::read_to_string(&settings).unwrap(), before_settings);
        assert!(matches!(status(&dir, client).unwrap(), Status::Off));
    }

    #[test]
    fn claude_preserves_other_settings_and_conflicts_are_not_overwritten() {
        let (tmp, dir) = fixture();
        let client = Client::ClaudeCode;
        let path = tmp.path().join(file_name(client));
        let before = r#"{"model":"before","env":{"OTHER":"keep","ANTHROPIC_API_KEY":"old-credential","ANTHROPIC_MODEL":"old-model"},"permissions":{"allow":["Read"]}}"#;
        fs::write(&path, before).unwrap();
        let routes = [
            route(client, Wire::Messages, "m"),
            route(client, Wire::Messages, "chosen"),
        ];
        enable(&dir, client, &path, 1234, KEY, &routes, "chosen").unwrap();
        let applied = fs::read_to_string(&path).unwrap();
        let json: Value = serde_json::from_str(&applied).unwrap();
        assert_eq!(
            json["env"]["ANTHROPIC_BASE_URL"],
            "http://127.0.0.1:1234/claude-code"
        );
        assert!(json["env"].get("ANTHROPIC_MODEL").is_none());
        assert_eq!(json["env"]["ANTHROPIC_DEFAULT_MODEL"], "chosen");
        assert_eq!(json["model"], "chosen");
        assert_eq!(
            json["modelPicker"],
            serde_json::json!({
                "replaceBuiltInOptions": true,
                "options": [
                    {"model":"m","label":"可见名称 m"},
                    {"model":"chosen","label":"可见名称 chosen"}
                ],
            })
        );
        assert_eq!(json["env"]["OTHER"], "keep");
        assert_eq!(json["permissions"]["allow"][0], "Read");
        assert!(!applied.contains("old-credential"));
        fs::write(&path, "{}").unwrap();
        assert!(matches!(
            status(&dir, client).unwrap(),
            Status::Managed {
                health: Health::Conflict,
                ..
            }
        ));
        assert!(disable(&dir, client).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "{}");
        assert!(journal_path(&dir, client).exists());
        let mut switched = json;
        switched["model"] = "unrelated".into();
        fs::write(&path, switched.to_string()).unwrap();
        assert!(disable(&dir, client).is_err());
        switched["model"] = "m".into();
        fs::write(&path, switched.to_string()).unwrap();
        assert!(matches!(
            status(&dir, client).unwrap(),
            Status::Managed {
                health: Health::Applied,
                ..
            }
        ));
        let mut changed = switched.clone();
        changed["env"]["OTHER"] = "changed".into();
        fs::write(&path, changed.to_string()).unwrap();
        assert!(disable(&dir, client).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), changed.to_string());
        fs::write(&path, switched.to_string()).unwrap();
        disable(&dir, client).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), before);

        enable(&dir, client, &path, 1234, KEY, &routes, "chosen").unwrap();
        switched.as_object_mut().unwrap().remove("model");
        fs::write(&path, switched.to_string()).unwrap();
        disable(&dir, client).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), before);
    }

    #[test]
    fn claude_reapply_preserves_external_gateway_as_the_restore_target() {
        let (tmp, dir) = fixture();
        let client = Client::ClaudeCode;
        let path = tmp.path().join(file_name(client));
        fs::write(&path, r#"{"model":"before","env":{"OTHER":"keep"}}"#).unwrap();
        let routes = [route(client, Wire::Messages, "selected")];
        enable_test(&dir, client, &path, &routes).unwrap();

        let mut external = read_json(&path);
        external["model"] = "external-model".into();
        external["env"]["ANTHROPIC_BASE_URL"] = "https://external.test".into();
        external["env"]["ANTHROPIC_API_KEY"] = "external-key".into();
        external["env"]["OTHER"] = "edited".into();
        external["permissions"] = serde_json::json!({"allow":["Read"]});
        fs::write(&path, external.to_string()).unwrap();

        assert!(
            reapply(&dir, client, 17864, KEY, &routes, |_| &routes[0])
                .unwrap()
                .0
        );
        let applied = read_json(&path);
        assert_eq!(
            applied["env"]["ANTHROPIC_BASE_URL"],
            "http://127.0.0.1:17864/claude-code"
        );
        assert_eq!(applied["env"]["ANTHROPIC_AUTH_TOKEN"], KEY);
        assert!(applied["env"].get("ANTHROPIC_API_KEY").is_none());
        assert_eq!(applied["model"], "selected");
        assert_eq!(applied["env"]["OTHER"], "edited");
        assert_eq!(applied["permissions"], external["permissions"]);

        disable(&dir, client).unwrap();
        assert_eq!(
            read_json(&path),
            serde_json::json!({
                "model":"external-model", "env":{
                    "OTHER":"edited", "ANTHROPIC_BASE_URL":"https://external.test",
                    "ANTHROPIC_API_KEY":"external-key"
                }, "permissions":{"allow":["Read"]}
            })
        );
    }

    #[test]
    fn vscode_reapply_preserves_external_group_and_rejects_modifying_the_vulcan_group() {
        let (tmp, dir) = fixture();
        let client = Client::Vscode;
        let path = tmp.path().join(file_name(client));
        let settings = path.with_file_name("settings.json");
        let routes = [route(client, Wire::Responses, "selected")];
        enable_test(&dir, client, &path, &routes).unwrap();
        let group = serde_json::json!({"name":"External","vendor":"customendpoint","models":[{"id":"external-model"}]});
        let mut catalog = read_json(&path);
        catalog.as_array_mut().unwrap().insert(0, group.clone());
        let external =
            serde_json::json!({"chat.defaultModel":"external-model","editor.fontSize":17});
        fs::write(&path, catalog.to_string()).unwrap();
        fs::write(&settings, external.to_string()).unwrap();

        assert!(
            reapply(&dir, client, 17864, KEY, &routes, |_| &routes[0])
                .unwrap()
                .0
        );
        let installed = read_json(&path);
        assert_eq!(installed[0], group);
        assert_eq!(
            installed[1]["models"][0]["url"],
            "http://127.0.0.1:17864/vscode/v1/responses"
        );
        let current_settings = read_json(&settings);
        assert_eq!(current_settings["chat.defaultModel"], "vulcan/selected");
        assert_eq!(current_settings["editor.fontSize"], 17);

        let mut protected = installed.clone();
        protected[1]["apiKey"] = "external-key".into();
        fs::write(&path, protected.to_string()).unwrap();
        let journal = fs::read(journal_path(&dir, client)).unwrap();
        assert!(reapply(&dir, client, 17864, KEY, &routes, |_| &routes[0]).is_err());
        assert_eq!(read_json(&path), protected);
        assert_eq!(read_json(&settings), current_settings);
        assert_eq!(fs::read(journal_path(&dir, client)).unwrap(), journal);

        // Restore the precise last write so normal disable can proceed.
        let saved = load_journal(&journal_path(&dir, client)).unwrap().unwrap();
        fs::write(&path, &saved.files[0].after).unwrap();
        disable(&dir, client).unwrap();
        assert_eq!(read_json(&path), serde_json::json!([group]));
        assert_eq!(read_json(&settings), external);
    }

    #[test]
    fn codex_picker_allows_reapplying_effort_but_not_other_edits() {
        let (tmp, dir) = fixture();
        let c = Client::Codex;
        let path = tmp.path().join(file_name(c));
        let mut routes = [
            route(c, Wire::Responses, "first"),
            route(c, Wire::Responses, "second"),
        ];
        fs::write(&path, "model_reasoning_effort = \"none\"\n").unwrap();
        enable_test(&dir, c, &path, &routes).unwrap();
        let original = fs::read_to_string(&path).unwrap();
        let picked = original.replacen("\"first\"", "\"second\"", 1);
        assert_ne!(original, picked);
        for invalid in [
            picked.replace("second", "unknown"),
            format!("{picked}# unrelated\n"),
        ] {
            fs::write(&path, invalid).unwrap();
            assert!(disable(&dir, c).is_err());
        }
        fs::write(&path, picked).unwrap();
        routes[0].reasoning_effort = Some("medium".into());
        routes[1].reasoning_effort = Some("high".into());
        // Both the picker change and subsequent unchanged reapplications keep the selection.
        for _ in 0..2 {
            let Status::Managed {
                health: Health::Applied,
                codex_model: Some(alias),
                ..
            } = status(&dir, c).unwrap()
            else {
                panic!("expected managed Codex selection");
            };
            assert_eq!(alias, "second");
            disable(&dir, c).unwrap();
            enable(&dir, c, &path, 1234, KEY, &routes, &alias).unwrap();
            let doc = fs::read_to_string(&path)
                .unwrap()
                .parse::<toml_edit::DocumentMut>()
                .unwrap();
            assert_eq!(doc["model"].as_str(), Some("second"));
            assert_eq!(doc["model_reasoning_effort"].as_str(), Some("high"));
        }
    }
    #[test]
    fn codex_has_local_auth_and_a_reversible_model_catalog() {
        let (tmp, dir) = fixture();
        let client = Client::Codex;
        let main = tmp.path().join(file_name(client));
        let mut routes = [
            route(client, Wire::Responses, "r"),
            route(client, Wire::Responses, "fast"),
        ];
        routes[0].reasoning_effort = Some("high".into());
        routes[1].reasoning_effort = Some("low".into());
        let before = "# preserved comment\nmodel = 'old'\nmodel_reasoning_effort = 'medium'\n[model_providers.existing]\nname = 'Existing'\n";
        fs::write(&main, before).unwrap();
        enable_test(&dir, client, &main, &routes).unwrap();
        let source = fs::read_to_string(&main).unwrap();
        assert!(source.contains("# preserved comment"));
        let doc = source.parse::<toml_edit::DocumentMut>().unwrap();
        assert_eq!(doc["model"].as_str(), Some("r"));
        assert_eq!(doc["model_reasoning_effort"].as_str(), Some("high"));
        assert_eq!(
            doc["model_providers"]["existing"]["name"].as_str(),
            Some("Existing")
        );
        let p = doc["model_provider"].as_str().unwrap();
        assert_eq!(
            doc["model_providers"][p]["experimental_bearer_token"].as_str(),
            Some(KEY)
        );
        assert_eq!(
            doc["model_providers"][p]["base_url"].as_str(),
            Some("http://127.0.0.1:1234/codex/v1")
        );
        assert_eq!(
            doc["model_providers"][p]["requires_openai_auth"].as_bool(),
            Some(false)
        );
        let path = Path::new(doc["model_catalog_json"].as_str().unwrap());
        let catalog: Value = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
        assert_eq!(catalog["models"].as_array().unwrap().len(), 2);
        assert_eq!(catalog["models"][0]["display_name"], "可见名称 r");
        assert_eq!(catalog["models"][1]["slug"], "fast");
        assert_eq!(catalog["models"][1]["display_name"], "可见名称 fast");
        assert_eq!(catalog["models"][0]["default_reasoning_level"], "high");
        assert_eq!(
            catalog["models"][0]["supported_reasoning_levels"][0]["effort"],
            "high"
        );
        assert_eq!(catalog["models"][1]["default_reasoning_level"], "low");
        // Simulate interruption halfway through restoring multiple files.
        fs::remove_file(path).unwrap();
        assert!(matches!(
            status(&dir, client).unwrap(),
            Status::Managed {
                health: Health::Partial,
                ..
            }
        ));
        let (recovered, selected) =
            reapply(&dir, client, 2345, KEY, &routes, |_| &routes[1]).unwrap();
        assert!(recovered);
        assert_eq!(selected.alias, "fast");
        assert!(path.is_file());
        assert!(
            fs::read_to_string(&main)
                .unwrap()
                .contains("127.0.0.1:2345")
        );
        disable(&dir, client).unwrap();
        assert_eq!(fs::read_to_string(main).unwrap(), before);
        assert!(!path.exists());
    }

    #[test]
    fn codex_reapply_preflights_the_merged_config_before_changing_files() {
        let (tmp, dir) = fixture();
        let client = Client::Codex;
        let path = tmp.path().join(file_name(client));
        let catalog = path.with_file_name(codex::CATALOG_FILE);
        let mut routes = [route(client, Wire::Responses, "vulcan-model")];
        enable_test(&dir, client, &path, &routes).unwrap();
        let external = format!(
            "model_reasoning_effort = 4\n{}",
            fs::read_to_string(&path).unwrap()
        );
        fs::write(&path, &external).unwrap();
        let old_catalog = fs::read(&catalog).unwrap();
        let record = journal_path(&dir, client);
        let old_record = fs::read(&record).unwrap();
        routes[0].reasoning_effort = Some("high".into());
        assert!(reapply(&dir, client, 1234, KEY, &routes, |_| &routes[0]).is_err());
        assert_eq!(fs::read_to_string(path).unwrap(), external);
        assert_eq!(fs::read(catalog).unwrap(), old_catalog);
        assert_eq!(fs::read(record).unwrap(), old_record);
    }

    #[test]
    fn codex_can_reenable_after_an_external_provider_switch() {
        let (tmp, dir) = fixture();
        let client = Client::Codex;
        let main = tmp.path().join(file_name(client));
        let catalog = main.with_file_name(codex::CATALOG_FILE);
        let auth = main.with_file_name("auth.json");
        fs::write(&auth, "untouched login state").unwrap();
        let original = "model = 'old'\nmodel_provider = 'old-provider'\n[model_providers.old-provider]\nname = 'Old provider'\n";
        fs::write(&main, original).unwrap();
        let routes = [route(client, Wire::Responses, "vulcan-model")];
        enable_test(&dir, client, &main, &routes).unwrap();

        // An external manager changes the active route and removes the catalog
        // reference, but leaves the previous provider entry and file in place.
        let mut doc = fs::read_to_string(&main)
            .unwrap()
            .parse::<toml_edit::DocumentMut>()
            .unwrap();
        doc["model"] = toml_edit::value("external-model");
        doc["model_provider"] = toml_edit::value("external-provider");
        doc.remove("model_catalog_json");
        doc["openai_base_url"] = toml_edit::value("https://external.test/v1");
        doc["model_providers"]["external-provider"]["name"] = toml_edit::value("External");
        let external = format!("# Keep this comment\n{doc}");
        fs::write(&main, &external).unwrap();
        let old_record = fs::read(journal_path(&dir, client)).unwrap();
        let old_catalog = fs::read_to_string(&catalog).unwrap();
        assert!(matches!(
            status(&dir, client).unwrap(),
            Status::Managed {
                health: Health::Conflict,
                ..
            }
        ));
        assert!(disable(&dir, client).is_err());
        assert_eq!(fs::read_to_string(&main).unwrap(), external);

        let (recovered, preferred) =
            reapply(&dir, client, 1234, KEY, &routes, |_| &routes[0]).unwrap();
        assert!(recovered);
        assert_eq!(preferred.alias, "vulcan-model");
        assert!(matches!(
            status(&dir, client).unwrap(),
            Status::Managed {
                health: Health::Applied,
                ..
            }
        ));
        let reapplied = fs::read_to_string(&main)
            .unwrap()
            .parse::<toml_edit::DocumentMut>()
            .unwrap();
        assert_eq!(reapplied["model_provider"].as_str(), Some("vulcan-router"));
        assert_eq!(reapplied["model"].as_str(), Some("vulcan-model"));
        disable(&dir, client).unwrap();
        assert!(matches!(status(&dir, client).unwrap(), Status::Off));
        assert!(!catalog.exists());
        let kept = fs::read_to_string(&main).unwrap();
        let kept_doc = kept.parse::<toml_edit::DocumentMut>().unwrap();
        assert!(kept.contains("# Keep this comment"));
        assert_eq!(kept_doc["model"].as_str(), Some("external-model"));
        assert_eq!(
            kept_doc["model_provider"].as_str(),
            Some("external-provider")
        );
        assert_eq!(
            kept_doc["openai_base_url"].as_str(),
            Some("https://external.test/v1")
        );
        assert!(!kept_doc.contains_key("model_catalog_json"));
        assert!(kept_doc["model_providers"].get("vulcan-router").is_none());
        assert_eq!(
            kept_doc["model_providers"]["external-provider"]["name"].as_str(),
            Some("External")
        );
        assert_eq!(
            kept_doc["model_providers"]["old-provider"]["name"].as_str(),
            Some("Old provider")
        );
        assert_eq!(fs::read_to_string(&auth).unwrap(), "untouched login state");
        let backup = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .find(|f| {
                f.file_name()
                    .to_string_lossy()
                    .starts_with("client-switch-codex-recovery-")
            })
            .unwrap()
            .path();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&backup).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        let backup: Value = serde_json::from_slice(&fs::read(backup).unwrap()).unwrap();
        assert_eq!(backup["current_config"]["text"], external);
        assert_eq!(backup["current_catalog"]["text"], old_catalog);
        assert_eq!(
            backup["previous_journal"],
            serde_json::from_slice::<Value>(&old_record).unwrap()
        );
    }

    #[test]
    fn codex_recovery_restores_only_untouched_routing_fields() {
        let (tmp, dir) = fixture();
        let client = Client::Codex;
        let main = tmp.path().join(file_name(client));
        fs::write(
            &main,
            "model = 'old'\nmodel_reasoning_effort = 'medium'\nmodel_catalog_json = 'original.json'\n",
        )
        .unwrap();
        let mut route = route(client, Wire::Responses, "r");
        route.reasoning_effort = Some("high".into());
        enable_test(&dir, client, &main, &[route]).unwrap();
        let mut doc = fs::read_to_string(&main)
            .unwrap()
            .parse::<toml_edit::DocumentMut>()
            .unwrap();
        doc["model"] = toml_edit::value("new-external-model");
        doc["approval_policy"] = toml_edit::value("never");
        fs::write(&main, format!("\u{feff}{doc}")).unwrap();

        preserve_changes_and_disable(&dir).unwrap();
        let kept = fs::read_to_string(&main).unwrap();
        let doc = kept
            .strip_prefix('\u{feff}')
            .unwrap()
            .parse::<toml_edit::DocumentMut>()
            .unwrap();
        assert_eq!(doc["model"].as_str(), Some("new-external-model"));
        assert_eq!(doc["model_catalog_json"].as_str(), Some("original.json"));
        assert_eq!(doc["model_reasoning_effort"].as_str(), Some("medium"));
        assert_eq!(doc["approval_policy"].as_str(), Some("never"));
        assert!(!doc.contains_key("model_provider"));
        assert!(!doc.contains_key("model_providers"));
    }

    #[test]
    fn codex_recovery_refuses_to_delete_modified_assets_or_live_references() {
        let (tmp, dir) = fixture();
        let client = Client::Codex;
        let main = tmp.path().join(file_name(client));
        let catalog = main.with_file_name(codex::CATALOG_FILE);
        let routes = [route(client, Wire::Responses, "r")];
        enable_test(&dir, client, &main, &routes).unwrap();
        let applied_config = fs::read_to_string(&main).unwrap();
        let applied_catalog = fs::read_to_string(&catalog).unwrap();
        let assert_refuses = |config: &str, models: &str| {
            fs::write(&main, config).unwrap();
            fs::write(&catalog, models).unwrap();
            assert!(preserve_changes_and_disable(&dir).is_err());
            assert!(reapply(&dir, client, 1234, KEY, &routes, |_| &routes[0]).is_err());
            assert_eq!(fs::read_to_string(&main).unwrap(), config);
            assert_eq!(fs::read_to_string(&catalog).unwrap(), models);
            assert!(journal_path(&dir, client).exists());
        };
        assert_refuses(&applied_config, "{}\n");
        let mut doc = applied_config.parse::<toml_edit::DocumentMut>().unwrap();
        doc["model_providers"]["vulcan-router"]["base_url"] =
            toml_edit::value("https://other.test/v1");
        assert_refuses(&doc.to_string(), &applied_catalog);
        assert_refuses(
            &format!("{applied_config}\n[profiles.user]\nmodel_provider = 'vulcan-router'\n"),
            &applied_catalog,
        );
        assert_refuses(
            &format!(
                "{applied_config}\n[profiles.user]\nmodel_catalog_json = './vulcan-router-models.json'\n"
            ),
            &applied_catalog,
        );
        assert_refuses("model = [invalid syntax\n", &applied_catalog);
    }

    #[test]
    fn vscode_extensions_can_take_over_independently() {
        let (tmp, dir) = fixture();
        let clients = [Client::Vscode, Client::Codex, Client::ClaudeCode];
        let routes = [
            route(Client::Vscode, Wire::Responses, "copilot"),
            route(Client::Codex, Wire::Responses, "codex"),
            route(Client::ClaudeCode, Wire::Messages, "claude"),
        ];
        let paths = clients.map(|client| {
            let parent = tmp.path().join(client.slug());
            fs::create_dir(&parent).unwrap();
            parent.join(file_name(client))
        });
        fs::write(
            paths[0].with_file_name("settings.json"),
            "{\"editor.fontSize\":14}",
        )
        .unwrap();
        for (client, path) in clients.into_iter().zip(&paths) {
            enable_test(&dir, client, path, &routes).unwrap();
        }
        for client in clients {
            assert!(matches!(
                status(&dir, client).unwrap(),
                Status::Managed {
                    health: Health::Applied,
                    ..
                }
            ));
        }
        let others = [fs::read(&paths[0]).unwrap(), fs::read(&paths[2]).unwrap()];
        disable(&dir, Client::Codex).unwrap();
        assert!(!paths[1].exists());
        assert_eq!(fs::read(&paths[0]).unwrap(), others[0]);
        assert_eq!(fs::read(&paths[2]).unwrap(), others[1]);
        disable(&dir, Client::ClaudeCode).unwrap();
        disable(&dir, Client::Vscode).unwrap();
        assert_eq!(
            fs::read_to_string(paths[0].with_file_name("settings.json")).unwrap(),
            "{\"editor.fontSize\":14}"
        );
    }

    #[test]
    fn harness_merges_profile_and_credential_refs_keeps_backup_on_conflict() {
        let (tmp, dir) = fixture();
        let client = Client::DeepseekHarness;
        let base = tmp.path().join("profiles/test");
        fs::create_dir_all(&base).unwrap();
        let patch = base.join(file_name(client));
        let refs = tmp.path().join(".credentials.yaml");
        let original_patch = "- id: llm-pi-ai\n  config:\n    providers:\n      existing:\n        apiKeyEnv: EXISTING\n";
        let original_refs = "version: 1\nrefs:\n  EXISTING: existing-key\n";
        fs::write(&patch, original_patch).unwrap();
        fs::write(&refs, original_refs).unwrap();
        let routes = [
            route(client, Wire::Chat, "c"),
            route(client, Wire::Messages, "m"),
        ];
        enable_test(&dir, client, &patch, &routes).unwrap();
        let applied = fs::read_to_string(&patch).unwrap();
        let after_refs = fs::read_to_string(&refs).unwrap();
        let yaml: serde_yaml_ng::Value = serde_yaml_ng::from_str(&applied).unwrap();
        let providers = &yaml[0]["config"]["providers"];
        assert_eq!(
            providers["existing"]["apiKeyEnv"].as_str(),
            Some("EXISTING")
        );
        assert_eq!(
            providers["vulcan-messages"]["baseURL"].as_str(),
            Some("http://127.0.0.1:1234/deepseek-harness")
        );
        assert_eq!(yaml[1]["config"]["provider"].as_str(), Some("vulcan-chat"));
        assert_eq!(yaml[1]["config"]["model"].as_str(), Some("c"));
        assert!(after_refs.contains(KEY) && after_refs.contains("existing-key"));
        assert!(!applied.contains(KEY));
        fs::write(&refs, "version: 1\n").unwrap();
        assert!(disable(&dir, client).is_err());
        assert_eq!(fs::read_to_string(&patch).unwrap(), applied);
        fs::write(&refs, after_refs).unwrap();
        disable(&dir, client).unwrap();
        assert_eq!(fs::read_to_string(&patch).unwrap(), original_patch);
        assert_eq!(fs::read_to_string(&refs).unwrap(), original_refs);
    }

    #[test]
    fn harness_reapply_preserves_external_patches_and_refs() {
        use serde_yaml_ng::Value as Yaml;
        let (tmp, dir) = fixture();
        let client = Client::DeepseekHarness;
        let profile = tmp.path().join("profiles/test");
        fs::create_dir_all(&profile).unwrap();
        let path = profile.join(file_name(client));
        let refs_path = tmp.path().join(".credentials.yaml");
        let routes = [route(client, Wire::Chat, "selected")];
        let read_yaml =
            |path: &Path| -> Yaml { serde_yaml_ng::from_slice(&fs::read(path).unwrap()).unwrap() };
        let write_yaml = |path: &Path, value: &Yaml| {
            fs::write(path, serde_yaml_ng::to_string(value).unwrap()).unwrap();
        };
        enable_test(&dir, client, &path, &routes).unwrap();

        let external_patch: Yaml = serde_yaml_ng::from_str("id: unrelated\nflag: true\n").unwrap();
        let mut profile = read_yaml(&path);
        profile[0]["config"]["providers"]["external"] =
            serde_yaml_ng::from_str("apiKeyEnv: EXTERNAL\n").unwrap();
        profile[1]["config"]["provider"] = "external".into();
        profile[1]["config"]["model"] = "external-model".into();
        profile[1]["config"]["reasoningEffort"] = "low".into();
        profile
            .as_sequence_mut()
            .unwrap()
            .push(external_patch.clone());
        write_yaml(&path, &profile);
        let mut refs = read_yaml(&refs_path);
        refs["refs"]["EXTERNAL"] = "external-key".into();
        write_yaml(&refs_path, &refs);

        assert!(
            reapply(&dir, client, 17864, KEY, &routes, |_| &routes[0])
                .unwrap()
                .0
        );
        let applied_profile = read_yaml(&path);
        let applied_refs = read_yaml(&refs_path);
        assert_eq!(
            applied_profile[0]["config"]["providers"]["external"]["apiKeyEnv"].as_str(),
            Some("EXTERNAL")
        );
        assert_eq!(
            applied_profile[0]["config"]["providers"]["vulcan-chat"]["baseURL"].as_str(),
            Some("http://127.0.0.1:17864/deepseek-harness/v1")
        );
        assert_eq!(
            applied_profile[1]["config"]["model"].as_str(),
            Some("selected")
        );
        assert_eq!(applied_profile[2], external_patch);
        assert_eq!(
            applied_refs["refs"]["EXTERNAL"].as_str(),
            Some("external-key")
        );
        assert_eq!(
            applied_refs["refs"]["VULCAN_DSH_CHAT_KEY"].as_str(),
            Some(KEY)
        );

        let saved = fs::read(journal_path(&dir, client)).unwrap();
        let patch_text = fs::read_to_string(&path).unwrap();
        let refs_text = fs::read_to_string(&refs_path).unwrap();
        let mut protected = applied_refs;
        protected["refs"]["VULCAN_DSH_CHAT_KEY"] = "changed".into();
        write_yaml(&refs_path, &protected);
        assert!(reapply(&dir, client, 17864, KEY, &routes, |_| &routes[0]).is_err());
        assert_eq!(read_yaml(&refs_path), protected);
        assert_eq!(fs::read_to_string(&path).unwrap(), patch_text);
        assert_eq!(fs::read(journal_path(&dir, client)).unwrap(), saved);
        fs::write(&refs_path, &refs_text).unwrap();
        let mut protected = applied_profile;
        protected[0]["config"]["providers"]["vulcan-chat"]["baseURL"] =
            "https://external.test".into();
        write_yaml(&path, &protected);
        assert!(reapply(&dir, client, 17864, KEY, &routes, |_| &routes[0]).is_err());
        assert_eq!(read_yaml(&path), protected);
        assert_eq!(fs::read_to_string(&refs_path).unwrap(), refs_text);
        assert_eq!(fs::read(journal_path(&dir, client)).unwrap(), saved);
        fs::write(&path, patch_text).unwrap();

        disable(&dir, client).unwrap();
        let restored = read_yaml(&path);
        assert_eq!(restored[0]["id"].as_str(), Some("llm-pi-ai"));
        assert_eq!(
            restored[0]["config"]["providers"]["external"]["apiKeyEnv"].as_str(),
            Some("EXTERNAL")
        );
        assert!(
            restored[0]["config"]["providers"]
                .get("vulcan-chat")
                .is_none()
        );
        assert_eq!(restored[1]["id"].as_str(), Some("agent-default-model"));
        assert_eq!(restored[1]["config"], profile[1]["config"]);
        assert_eq!(restored[2], external_patch);
        assert_eq!(
            read_yaml(&refs_path),
            serde_yaml_ng::from_str::<Yaml>("version: 1\nrefs:\n  EXTERNAL: external-key\n")
                .unwrap()
        );
    }

    #[test]
    fn openclaw_keeps_unrelated_settings_and_extends_existing_allowlist() {
        let (tmp, dir) = fixture();
        let client = Client::Openclaw;
        let path = tmp.path().join(file_name(client));
        let before = "{models:{mode:'replace',providers:{other:{baseUrl:'https://test.example'}}},\n agents:{defaults:{model:'other/model',models:{'other/model':{}}}}, // comments\n }";
        fs::write(&path, before).unwrap();
        let routes = [route(client, Wire::Responses, "r")];
        enable_test(&dir, client, &path, &routes).unwrap();
        let json: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(json["models"]["mode"], "replace");
        assert_eq!(
            json["models"]["providers"]["other"]["baseUrl"],
            "https://test.example"
        );
        assert_eq!(
            json["models"]["providers"]["vulcan-responses"]["apiKey"],
            KEY
        );
        assert_eq!(
            json["agents"]["defaults"]["model"]["primary"],
            "vulcan-responses/r"
        );
        assert!(
            json["agents"]["defaults"]["models"]
                .get("vulcan-responses/r")
                .is_some()
        );
        disable(&dir, client).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), before);
    }

    #[test]
    fn openclaw_reapply_retains_external_fallbacks_and_protects_provider() {
        let (tmp, dir) = fixture();
        let client = Client::Openclaw;
        let path = tmp.path().join(file_name(client));
        fs::write(
            &path,
            r#"{"agents":{"defaults":{"model":"external/model"}}}"#,
        )
        .unwrap();
        let routes = [route(client, Wire::Responses, "selected")];
        enable_test(&dir, client, &path, &routes).unwrap();

        let mut external = read_json(&path);
        external["agents"]["defaults"]["model"]["fallbacks"] =
            serde_json::json!(["external/fallback"]);
        fs::write(&path, external.to_string()).unwrap();
        assert!(
            reapply(&dir, client, 17864, KEY, &routes, |_| &routes[0])
                .unwrap()
                .0
        );
        let applied = fs::read_to_string(&path).unwrap();
        let active = read_json(&path);
        assert_eq!(
            active["agents"]["defaults"]["model"],
            serde_json::json!({
                "primary":"vulcan-responses/selected", "fallbacks":["external/fallback"]
            })
        );
        assert_eq!(
            active["models"]["providers"]["vulcan-responses"]["baseUrl"],
            "http://127.0.0.1:17864/openclaw/v1"
        );

        let mut protected = active;
        protected["models"]["providers"]["vulcan-responses"]["apiKey"] = "external-key".into();
        fs::write(&path, protected.to_string()).unwrap();
        let journal = fs::read(journal_path(&dir, client)).unwrap();
        assert!(reapply(&dir, client, 17864, KEY, &routes, |_| &routes[0]).is_err());
        assert_eq!(read_json(&path), protected);
        assert_eq!(fs::read(journal_path(&dir, client)).unwrap(), journal);
        fs::write(&path, applied).unwrap();

        disable(&dir, client).unwrap();
        assert_eq!(
            read_json(&path),
            serde_json::json!({
                "agents":{"defaults":{"model":{"primary":"external/model","fallbacks":["external/fallback"]}}}
            })
        );
    }

    #[test]
    fn invalid_configuration_or_routes_do_not_change_files() {
        let (tmp, dir) = fixture();
        let client = Client::ClaudeCode;
        let path = tmp.path().join(file_name(client));
        let invalid = "{ 'never-show-this-secret': ";
        fs::write(&path, invalid).unwrap();
        assert!(enable_test(&dir, client, &path, &[]).is_err());
        let routes = [route(client, Wire::Messages, "m")];
        let err = enable_test(&dir, client, &path, &routes).unwrap_err();
        assert!(!format!("{err:#}").contains("never-show-this-secret"));
        assert_eq!(fs::read_to_string(path).unwrap(), invalid);
        assert!(!journal_path(&dir, client).exists());
        let own = dir.join("settings.json");
        assert!(enable_test(&dir, client, &own, &routes).is_err());
        assert!(!own.exists());
        let new = tmp.path().join("new");
        fs::create_dir(&new).unwrap();
        let new = new.join(file_name(client));
        enable_test(&dir, client, &new, &routes).unwrap();
        assert!(new.is_file());
        disable(&dir, client).unwrap();
        assert!(!new.exists());
    }
}
