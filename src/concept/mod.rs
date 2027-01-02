//! 概念层：纯领域模型、值对象与业务不变量。
//! 不依赖应用层或实现层，不引入数据库、HTTP/OpenAPI、异步运行时或容器命令。

pub mod artifact;
pub mod environment;
pub mod events;
mod failure;
pub mod ids;
pub mod lease;
pub mod network;
pub mod profile;
pub mod resources;

pub use failure::Failure;
