//! v2 `agent.nix` 静态语法子集解析与单文件打包适配器。绝不求值上传的 Nix 代码。

mod nix;
mod pack;

pub use pack::pack;

use crate::{
    application::runtime::PackageParser,
    concept::environment::{Environment, Package},
};

pub struct NixPackageParser;

impl PackageParser for NixPackageParser {
    fn parse(&self, package: &Package) -> Result<Environment, String> {
        preview(package)
    }
}

pub fn preview(package: &Package) -> Result<Environment, String> {
    let source = package.files.get("agent.nix").ok_or("缺少 agent.nix")?;
    if package.files.len() != 1 || source.len() > 256 * 1024 || source.contains('\0') {
        return Err("环境只接受一个不超过 256 KiB 的 agent.nix".into());
    }
    let spec: Environment = serde_json::from_value(nix::parse(source)?)
        .map_err(|err| format!("环境配置无效：{err}"))?;
    spec.validate(include_str!("../../../nix/allowed-packages.txt"))?;
    Ok(spec)
}
