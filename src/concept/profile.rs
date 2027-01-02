//! 用户显式授权的临时 Profile 动态挂载声明（Cookies、authToken、CLI 配置等）。
//! 仅驻留内存与临时挂载区，绝不持久化到节点 SQLite 或宿主机持久磁盘。

use super::{
    Failure,
    ids::{
        valid_file_name, valid_http_header, valid_http_url, valid_id, valid_relative_path,
        valid_sha256_hex,
    },
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const MAX_PROFILES_PER_RUN: usize = 16;
pub const MAX_INLINE_PROFILE_FILES: usize = 32;
pub const MAX_INLINE_PROFILE_BYTES: usize = 1 << 20;

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProfileMountInput {
    pub name: String,
    #[serde(default = "default_true")]
    pub read_only: bool,
    pub source: ProfileSource,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProfileSource {
    /// 由外部 Profile 微服务签发的短期单次拉取链接（节点拉取后只写入内存挂载区）。
    HttpGet {
        url: String,
        #[serde(default)]
        sha256: Option<String>,
        #[serde(default)]
        headers: BTreeMap<String, String>,
        #[serde(default, rename = "fileName")]
        file_name: Option<String>,
    },
    /// 经认证内部接口直接注入的小型文件集合（如 `cookies.json`、`token`）。
    InlineFiles { files: BTreeMap<String, String> },
}

/// 对外返回的已挂载 Profile 视图，绝不回显凭据正文、请求头或拉取链接。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MountedProfileView {
    pub name: String,
    pub mount_path: String,
    pub read_only: bool,
    pub mounted_at: i64,
}

pub fn valid_profile_name(name: &str) -> bool {
    valid_id(name) && name.len() <= 64 && !name.starts_with(['.', '-'])
}

impl ProfileMountInput {
    pub fn validate(&self) -> Result<(), Failure> {
        if !valid_profile_name(&self.name) {
            return Err(Failure::Invalid);
        }
        self.source.validate()
    }
}

impl ProfileSource {
    pub fn validate(&self) -> Result<(), Failure> {
        match self {
            Self::HttpGet {
                url,
                sha256,
                headers,
                file_name,
            } => {
                if !valid_http_url(url)
                    || headers.len() > 16
                    || !headers.iter().all(|(k, v)| valid_http_header(k, v))
                {
                    return Err(Failure::Invalid);
                }
                if let Some(hash) = sha256
                    && !valid_sha256_hex(hash)
                {
                    return Err(Failure::Invalid);
                }
                if let Some(name) = file_name
                    && !valid_file_name(name)
                {
                    return Err(Failure::Invalid);
                }
                Ok(())
            }
            Self::InlineFiles { files } => {
                if files.is_empty() || files.len() > MAX_INLINE_PROFILE_FILES {
                    return Err(Failure::Invalid);
                }
                let mut total = 0usize;
                for (path, content) in files {
                    if !valid_relative_path(path) {
                        return Err(Failure::Invalid);
                    }
                    total = total.saturating_add(content.len());
                    if total > MAX_INLINE_PROFILE_BYTES {
                        return Err(Failure::Invalid);
                    }
                }
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_profile_names_and_sources() {
        let mut files = BTreeMap::new();
        files.insert("cookies.json".into(), "[]".into());
        let ok = ProfileMountInput {
            name: "douyin-browser".into(),
            read_only: true,
            source: ProfileSource::InlineFiles { files },
        };
        assert_eq!(ok.validate(), Ok(()));

        let mut traversal = BTreeMap::new();
        traversal.insert("../escape".into(), "x".into());
        let bad = ProfileMountInput {
            name: "douyin-browser".into(),
            read_only: true,
            source: ProfileSource::InlineFiles { files: traversal },
        };
        assert_eq!(bad.validate(), Err(Failure::Invalid));
    }
}
