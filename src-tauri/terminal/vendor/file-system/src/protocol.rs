// [qingqian] 最小子集：exec-server-protocol 的 FsOpenMode（本地实现只用到这一个枚举）
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FsOpenMode {
    #[default]
    Read,
    Replace,
}
