//! `pricing.json` is the source of truth. The running proxy uses an immutable
//! snapshot per request and only swaps snapshots after a full, valid reload.
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

use crate::{billing::Price, config};

pub const FILE: &str = "pricing.json";
const MAX_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    rules: Vec<Price>,
}
impl Document {
    fn validate(&self) -> Result<()> {
        ensure!(self.rules.len() <= 2000, "计价规则不能超过 2000 条");
        for (index, rule) in self.rules.iter().enumerate() {
            let validate = || -> Result<()> {
                ensure!(
                    config::slug(&rule.upstream) && config::text(&rule.model, 256),
                    "上游 ID 或模型 ID 无效"
                );
                rule.validate()
            };
            validate().with_context(|| format!("rules[{}]", index))?;
        }
        Ok(())
    }
    fn read(path: &Path) -> Result<Self> {
        let kind = std::fs::metadata(path).context("无法读取计价文件")?;
        ensure!(kind.is_file(), "计价路径必须是普通文件");
        let file = File::open(path).context("无法读取计价文件")?;
        let mut bytes = Vec::new();
        file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
        ensure!(bytes.len() as u64 <= MAX_BYTES, "计价文件超过 4 MiB");
        let doc: Self =
            serde_json::from_slice(bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes))
                .context("计价 JSON 格式错误")?;
        doc.validate()?;
        Ok(doc)
    }
}

#[derive(Serialize, Deserialize)]
pub struct Pricing {
    #[serde(skip)]
    path: PathBuf,
    pub rules: Vec<Price>,
    pub error: Option<String>,
}
impl Pricing {
    pub fn initialize(path: PathBuf, legacy: Option<Value>) -> Result<Self> {
        if !path.try_exists()? {
            let doc = if let Some(legacy) = legacy {
                let doc = Document {
                    rules: serde_json::from_value(legacy).context("无法迁移旧计价规则")?,
                };
                doc.validate()?;
                doc
            } else {
                Document::default()
            };
            config::save(&path, &doc).context("无法创建 pricing.json")?;
        }
        let mut state = Self {
            path,
            rules: Vec::new(),
            error: None,
        };
        state.reload();
        Ok(state)
    }
    pub fn reload(&mut self) {
        match Document::read(&self.path) {
            Ok(doc) => {
                self.rules = doc.rules;
                self.error = None;
            }
            Err(e) => self.error = Some(format!("{e:#}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn migrates_preserves_last_good_and_accepts_explicit_empty_rules() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        let legacy = json!([{"label":"标准","upstream":"u","model":"m","currency":"CNY",
                            "input":"2","output":"3","cache_read":"0","cache_write":"0"}]);
        let mut pricing = Pricing::initialize(path.clone(), Some(legacy.clone())).unwrap();
        assert_eq!(pricing.rules.len(), 1);
        assert_eq!(Document::read(&path).unwrap().rules[0].input, "2");
        for invalid in ["{", "{}", "{\"rules\":[],\"priorty\":1}"] {
            std::fs::write(&path, invalid).unwrap();
            pricing.reload();
            assert!(pricing.error.is_some());
            assert_eq!(pricing.rules.len(), 1);
        }
        let mut typo = legacy[0].clone();
        typo["priorty"] = json!(1);
        std::fs::write(&path, json!({"rules":[typo]}).to_string()).unwrap();
        pricing.reload();
        assert!(pricing.error.as_deref().unwrap().contains("priorty"));
        assert_eq!(pricing.rules.len(), 1);
        std::fs::write(&path, "{\"rules\":[]}").unwrap();
        pricing.reload();
        assert!(pricing.error.is_none() && pricing.rules.is_empty());
        let pricing = Pricing::initialize(path, Some(legacy)).unwrap();
        assert!(
            pricing.rules.is_empty(),
            "existing file must win over legacy rules"
        );
    }
}
