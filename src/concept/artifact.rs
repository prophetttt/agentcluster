//! 不可变输入产物引用、S3 最终产物上传目标与发布清单元数据。

use super::{
    Failure,
    ids::{
        valid_file_name, valid_http_header, valid_http_url, valid_id, valid_object_key,
        valid_relative_path, valid_sha256_hex,
    },
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

pub const MAX_INPUT_ARTIFACTS: usize = 64;
pub const MAX_INPUT_BYTES: u64 = 256 << 20;
pub const MAX_PRESIGNED_UPLOADS: usize = 64;

/// 外部微服务传入的只读输入产物引用（含版本号与强校验哈希）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InputArtifact {
    pub artifact_id: String,
    pub version: u64,
    pub mount_name: String,
    pub sha256: String,
    #[serde(default)]
    pub size_bytes: Option<u64>,
    #[serde(default)]
    pub media_type: Option<String>,
    pub download_url: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
}

impl InputArtifact {
    pub fn validate(&self) -> Result<(), Failure> {
        if !valid_id(&self.artifact_id)
            || self.version == 0
            || !valid_relative_path(&self.mount_name)
            || !valid_sha256_hex(&self.sha256)
            || !valid_http_url(&self.download_url)
            || self.size_bytes.is_some_and(|n| n > MAX_INPUT_BYTES)
            || self.headers.len() > 16
            || !self.headers.iter().all(|(k, v)| valid_http_header(k, v))
        {
            return Err(Failure::Invalid);
        }
        Ok(())
    }
}

/// 单个最终产物的 S3 预签名 PUT 目标。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PresignedUpload {
    pub file_name: String,
    pub object_key: String,
    pub upload_url: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
}

impl PresignedUpload {
    pub fn validate(&self) -> Result<(), Failure> {
        if !valid_file_name(&self.file_name)
            || !valid_object_key(&self.object_key)
            || !valid_http_url(&self.upload_url)
            || self.headers.len() > 16
            || !self.headers.iter().all(|(k, v)| valid_http_header(k, v))
        {
            return Err(Failure::Invalid);
        }
        Ok(())
    }
}

/// Run 完成时将 `$ARTIFACT_DIR` 最终产物上传到用户 S3 / 对象存储的动态目标。
/// 仅驻留内存并在上传结束后丢弃，绝不写入 Nix 表达式或节点 SQLite。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum ArtifactUploadTarget {
    /// 按文件名逐一指定 S3 SigV4 预签名 PUT URL。
    PresignedPut { files: Vec<PresignedUpload> },
    /// S3 兼容网关或带短期授权头的对象上传前缀：`PUT {endpoint}/{objectPrefix}/{fileName}`。
    HttpPut {
        endpoint: String,
        #[serde(default, rename = "objectPrefix")]
        object_prefix: Option<String>,
        #[serde(default)]
        headers: BTreeMap<String, String>,
    },
}

impl ArtifactUploadTarget {
    pub fn validate(&self) -> Result<(), Failure> {
        match self {
            Self::PresignedPut { files } => {
                if files.is_empty() || files.len() > MAX_PRESIGNED_UPLOADS {
                    return Err(Failure::Invalid);
                }
                let mut seen = HashSet::with_capacity(files.len());
                for item in files {
                    item.validate()?;
                    if !seen.insert(&item.file_name) {
                        return Err(Failure::Invalid);
                    }
                }
                Ok(())
            }
            Self::HttpPut {
                endpoint,
                object_prefix,
                headers,
            } => {
                if !valid_http_url(endpoint)
                    || endpoint.contains('?')
                    || headers.len() > 16
                    || !headers.iter().all(|(k, v)| valid_http_header(k, v))
                {
                    return Err(Failure::Invalid);
                }
                if let Some(prefix) = object_prefix
                    && !valid_object_key(prefix)
                {
                    return Err(Failure::Invalid);
                }
                Ok(())
            }
        }
    }

    pub fn resolve(&self, file_name: &str) -> Option<(String, String, BTreeMap<String, String>)> {
        match self {
            Self::PresignedPut { files } => {
                files.iter().find(|f| f.file_name == file_name).map(|f| {
                    (
                        f.upload_url.clone(),
                        f.object_key.clone(),
                        f.headers.clone(),
                    )
                })
            }
            Self::HttpPut {
                endpoint,
                object_prefix,
                headers,
            } => {
                let base = endpoint.trim_end_matches('/');
                let object_key = match object_prefix {
                    Some(prefix) => format!("{prefix}/{file_name}"),
                    None => file_name.to_owned(),
                };
                let url = format!("{base}/{object_key}");
                Some((url, object_key, headers.clone()))
            }
        }
    }
}

/// 节点上传到用户 S3 后返回给上游微服务的不可变最终产物元数据。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PublishedArtifact {
    pub original_name: String,
    pub object_key: String,
    pub sha256: String,
    pub media_type: String,
    pub size_bytes: u64,
    pub producer_run_id: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::concept::ids::sha256_hex;

    #[test]
    fn validates_input_artifact_and_upload_targets() {
        let input = InputArtifact {
            artifact_id: "art_01".into(),
            version: 2,
            mount_name: "docs/spec.md".into(),
            sha256: sha256_hex(b"spec"),
            size_bytes: Some(4),
            media_type: Some("text/markdown".into()),
            download_url: "https://s3.example.com/bucket/spec.md?X-Amz-Signature=abc".into(),
            headers: BTreeMap::new(),
        };
        assert_eq!(input.validate(), Ok(()));

        let mut bad = input.clone();
        bad.version = 0;
        assert_eq!(bad.validate(), Err(Failure::Invalid));

        let target = ArtifactUploadTarget::HttpPut {
            endpoint: "https://s3.example.com/bucket".into(),
            object_prefix: Some("runs/run_1".into()),
            headers: BTreeMap::new(),
        };
        assert_eq!(target.validate(), Ok(()));
        let (url, key, _) = target.resolve("report.txt").unwrap();
        assert_eq!(url, "https://s3.example.com/bucket/runs/run_1/report.txt");
        assert_eq!(key, "runs/run_1/report.txt");
    }
}
