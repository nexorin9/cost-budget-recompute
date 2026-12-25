//! 错误类型：失败必须显式、可操作、可定位到行。

use thiserror::Error;

/// 成本复算内核的错误类型。
#[derive(Debug, Error)]
pub enum CostReviewError {
    #[error("文件读取失败：{path}（{source}）")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },

    #[error("编码不可判定：{path} 既不是合法 UTF-8，也不是合法 GB18030")]
    Encoding { path: String },

    #[error("缺少必需列：{missing:?}（实际表头：{actual:?}）")]
    MissingColumns {
        missing: Vec<String>,
        actual: Vec<String>,
    },

    #[error("材料形态错配：{path} 不符合 {expected} 的字段结构（实际表头前 5 列：{actual:?}）")]
    ShapeMismatch {
        path: String,
        expected: String,
        actual: Vec<String>,
    },

    #[error("未知材料形态：{path} 既不是明细 CSV、预算表，也不是差异说明，也未显式声明扩展形态（实际表头：{header:?}）")]
    UnknownMaterial { path: String, header: Vec<String> },

    #[error("预算表读取失败：{0}")]
    Workbook(String),

    #[error("差异说明解析失败：{path}（{reason}）")]
    NoteParse { path: String, reason: String },

    #[error("配置解析失败：{path}（{reason}）")]
    ConfigParse { path: String, reason: String },

    #[error("院内制度输入缺失或非法，拒绝计算（不退回默认权重）：{path}（{reason}）")]
    HospitalPolicyMissing { path: String, reason: String },

    #[error("复算一致性闸门拒发：{count} 个单元格不一致（压缩视图 vs 原文重算），详见 {path}")]
    RecomputeMismatch { count: usize, path: String },

    #[error("证据句柄取不回原文：{0}")]
    UnresolvableHandle(String),

    #[error("数据库视图取数失败 [{code}]：{message}")]
    DbView { code: String, message: String },

    #[error("正式接口取数失败 [{code}]：{message}")]
    Api { code: String, message: String },
}

/// 内核统一返回类型。
pub type Result<T> = std::result::Result<T, CostReviewError>;
