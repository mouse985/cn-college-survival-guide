//! 工具箱：定义、校验、执行、落盘只写一份，各助手按开关取用。

pub mod host;
pub mod outcome;
pub mod registry;
pub mod runs;
pub mod tools;

pub use host::ToolHost;
pub use outcome::Outcome;
pub use registry::AgentKind;
pub use registry::Caps;
pub use registry::ToolDesc;
