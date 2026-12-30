use anyhow::{Context, Result, anyhow, bail, ensure};
use reqwest::{Url, header::HeaderValue};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    io::Write,
    path::Path,
};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Client {
    Vscode,
    ClaudeCode,
    Codex,
    Openclaw,
    DeepseekHarness,
    Generic,
}
impl Client {
    pub const ALL: [Self; 6] = [
        Self::Vscode,
        Self::ClaudeCode,
        Self::Codex,
        Self::Openclaw,
        Self::DeepseekHarness,
        Self::Generic,
    ];
    pub fn slug(self) -> &'static str {
        match self {
            Self::Vscode => "vscode",
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
            Self::Openclaw => "openclaw",
            Self::DeepseekHarness => "deepseek-harness",
            Self::Generic => "generic",
        }
    }
    pub fn allows(self, wire: Wire) -> bool {
        match self {
            Self::ClaudeCode => wire == Wire::Messages,
            Self::Codex => wire == Wire::Responses,
            _ => true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Wire {
    Chat,
    Responses,
    Messages,
}
impl Wire {
    pub fn is_anthropic(self) -> bool {
        self == Self::Messages
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Upstream {
    pub id: String,
    pub name: String,
    pub base_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    pub protocols: Vec<Wire>,
    #[serde(default)]
    pub request_chat_usage: bool,
    #[serde(default)]
    pub models: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub model_output_limits: BTreeMap<String, u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
}
impl Upstream {
    pub fn output_limit(&self, model: &str) -> u32 {
        self.model_output_limits
            .get(model)
            .copied()
            .filter(|&n| n > 0)
            .unwrap_or(u32::MAX)
    }
    pub fn default_output_limit(&self, model: &str) -> u32 {
        self.output_limit(model).min(1_000_000)
    }

    pub fn base(&self) -> Result<Url> {
        let mut url = Url::parse(&self.base_url).context("上游 Base URL 无效")?;
        ensure!(
            matches!(url.scheme(), "http" | "https") && url.host().is_some(),
            "上游必须使用 HTTP(S)"
        );
        ensure!(
            url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none(),
            "上游 Base URL 不能含凭证、查询参数或片段"
        );
        let path = url.path().trim_end_matches('/').to_owned();
        let path = if self.protocols == [Wire::Messages] && path.is_empty() {
            "/v1"
        } else {
            &path
        };
        url.set_path(&format!("{path}/"));
        Ok(url)
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Route {
    pub client: Client,
    pub alias: String,
    pub display_name: String,
    pub upstream: String,
    pub model: String,
    pub wire: Wire,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub upstreams: Vec<Upstream>,
    #[serde(default)]
    pub routes: Vec<Route>,
}
impl Settings {
    pub const MAX_ROUTES: usize = 500;

    pub fn actual(&self, id: &str) -> Option<&Upstream> {
        self.upstreams.iter().find(|u| u.id == id)
    }
    pub fn preserve_secrets(&mut self, previous: &Self) {
        for u in &mut self.upstreams {
            if u.api_key.is_none() {
                u.api_key = previous.actual(&u.id).and_then(|p| p.api_key.clone());
            }
        }
    }
    pub fn public(&self) -> Self {
        let mut cfg = self.clone();
        cfg.upstreams.iter_mut().for_each(|u| u.api_key = None);
        cfg
    }
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.upstreams.len() <= 100 && self.routes.len() <= Self::MAX_ROUTES,
            "配置条目过多"
        );
        let mut ids = HashSet::new();
        for u in &self.upstreams {
            ensure!(slug(&u.id) && ids.insert(&u.id), "上游 ID 无效或重复");
            ensure!(
                text(&u.name, 100) && u.base_url.len() <= 2048,
                "上游名称或 URL 无效"
            );
            u.base()?;
            ensure!(
                !u.protocols.is_empty()
                    && u.protocols.iter().collect::<HashSet<_>>().len() == u.protocols.len(),
                "上游协议为空或重复"
            );
            // Discovery/auth is per protocol family. Register a second upstream if the same gateway offers both.
            ensure!(
                !u.protocols.contains(&Wire::Messages) || u.protocols.len() == 1,
                "Messages 请单独配置上游"
            );
            if let Some(key) = &u.api_key {
                ensure!(
                    key.len() <= 4096
                        && HeaderValue::from_str(key).is_ok()
                        && key.bytes().all(|b| b.is_ascii_graphic()),
                    "上游 API Key 含无效字符"
                );
            }
            ensure!(
                u.models.len() <= 5000 && u.models.iter().all(|m| text(m, 256)),
                "上游模型列表无效或过长"
            );
            ensure!(
                u.default_model
                    .as_deref()
                    .is_none_or(|m| m == m.trim() && text(m, 256)),
                "上游默认模型 ID 无效或过长"
            );
        }
        let mut aliases = HashSet::new();
        for r in &self.routes {
            ensure!(
                r.max_output_tokens != Some(0),
                "路由 {} 的输出 token 上限必须大于 0",
                r.alias
            );
            ensure!(
                r.reasoning_effort.as_deref().is_none_or(|effort| {
                    !effort.is_empty()
                        && effort.len() <= 32
                        && effort.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
                }),
                "路由 {} 的推理强度无效",
                r.alias
            );
            let u = self
                .actual(&r.upstream)
                .ok_or_else(|| anyhow!("别名 {} 引用了不存在的上游", r.alias))?;
            ensure!(
                slug(&r.alias) && aliases.insert((r.client, &r.alias)),
                "别名无效或在同一客户端内重复"
            );
            ensure!(
                text(&r.display_name, 100) && text(&r.model, 256),
                "模型 ID 或显示名无效"
            );
            ensure!(
                r.client.allows(r.wire) && u.protocols.contains(&r.wire),
                "客户端、路由与上游协议不匹配"
            );
        }
        Ok(())
    }
}

pub(crate) fn text(s: &str, max: usize) -> bool {
    !s.trim().is_empty() && s.len() <= max && !s.chars().any(char::is_control)
}
pub(crate) fn slug(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 96
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
}

// Slash cannot appear in configured aliases. Keep Copilot's model IDs distinct
// from other model providers without changing the alias stored in the ledger.
const VSCODE_MODEL_PREFIX: &str = "vulcan/";
pub(crate) fn vscode_model_id(alias: &str) -> String {
    format!("{VSCODE_MODEL_PREFIX}{alias}")
}
pub(crate) fn route_alias(client: Client, id: &str) -> &str {
    if client == Client::Vscode {
        id.strip_prefix(VSCODE_MODEL_PREFIX).unwrap_or(id)
    } else {
        id
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Credentials {
    pub admin: String,
    pub clients: std::collections::BTreeMap<String, String>,
}
impl Credentials {
    pub fn load_or_create(path: &Path) -> Result<Self> {
        match fs::read(path) {
            Ok(bytes) => {
                let keys: Self = serde_json::from_slice(&bytes).context("本地密钥文件损坏")?;
                ensure!(
                    !keys.admin.is_empty()
                        && Client::ALL
                            .iter()
                            .all(|c| keys.clients.get(c.slug()).is_some_and(|k| !k.is_empty())),
                    "本地密钥缺失"
                );
                Ok(keys)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let keys = Self {
                    admin: format!(
                        "vtr-admin-{}{}",
                        Uuid::new_v4().simple(),
                        Uuid::new_v4().simple()
                    ),
                    clients: Client::ALL
                        .into_iter()
                        .map(|c| {
                            (
                                c.slug().to_owned(),
                                format!(
                                    "sk-vulcan-{}{}",
                                    Uuid::new_v4().simple(),
                                    Uuid::new_v4().simple()
                                ),
                            )
                        })
                        .collect(),
                };
                save(path, &keys)?;
                Ok(keys)
            }
            Err(e) => Err(e.into()),
        }
    }
}

pub fn load(path: &Path) -> Result<(Settings, Option<serde_json::Value>)> {
    let mut value: serde_json::Value = match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).context("配置文件损坏")?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok((Settings::default(), None));
        }
        Err(e) => bail!(e),
    };
    let legacy = value.as_object_mut().and_then(|obj| obj.remove("prices"));
    let cfg: Settings = serde_json::from_value(value).context("配置文件损坏")?;
    cfg.validate()?;
    Ok((cfg, legacy))
}

pub fn save(path: &Path, value: &impl Serialize) -> Result<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(path.parent().context("找不到配置目录")?)?;
    serde_json::to_writer_pretty(&mut tmp, value)?;
    tmp.write_all(b"\n")?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preserves_gateway_prefix_and_encoded_path() {
        let u = Upstream {
            id: "x".into(),
            name: "x".into(),
            base_url: "https://example.com/foo%20bar/v1/".into(),
            api_key: None,
            protocols: vec![Wire::Chat],
            request_chat_usage: false,
            models: vec![],
            model_output_limits: Default::default(),
            default_model: None,
        };
        assert_eq!(
            u.base().unwrap().join("chat/completions").unwrap().as_str(),
            "https://example.com/foo%20bar/v1/chat/completions"
        );
    }
}
