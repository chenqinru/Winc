//! 产品版本号。
//!
//! 编译时优先取 `WINC_BUILD_VERSION`，否则读取仓库根目录的 `VERSION`，与发布脚本
//! `release/common/version.mjs` 一致。各 crate 的包版本（`CARGO_PKG_VERSION`）不随发布变化：
//! 包版本参与编译产物的散列，一变所有 crate 都要从头重新编译，旧产物留在 `target` 里。

/// 产品版本号，例如 `0.1.592`。
pub const VERSION: &str = match option_env!("WINC_BUILD_VERSION") {
    Some(version) if !version.trim_ascii().is_empty() => version.trim_ascii(),
    _ => include_str!("../../../VERSION").trim_ascii(),
};
