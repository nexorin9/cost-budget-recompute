//! 取数适配层：三种真实取数形态共用同一套内部结构（CostRow）。
//!
//! - 文件投递（file_drop）：CSV / xlsx 解析 + 编码探测 + 多表头 + 合并单元格 + 脏行隔离。
//! - 只读数据库视图（db_view）：只读 SQL，凭据环境变量，失败路径分类。
//! - 正式接口（http_api）：分页 + 令牌轮换 + 回执错误码。
//! 三路产出逐字段相等的 CostRow（conformance 由 task 32 对拍）。

pub mod db_view;
pub mod file_drop;
pub mod header;
pub mod http_api;
