// [qingqian] vendored from codex-rs/protocol：只挂载沙箱体系与终端执行栈用到的模块子集。
// permissions / permissions/ / exec_output / sandbox 为整文件原样复制；
// models / protocol / config_types / shell_environment 为裁剪版（见各文件头注释）。
pub mod config_types;
pub mod exec_output;
pub mod models;
pub mod permissions;
pub mod protocol;
pub mod sandbox;
pub mod shell_environment;
