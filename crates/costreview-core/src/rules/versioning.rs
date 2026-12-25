//! 预算版本可比性 versioning：存在性检查 + 可比性判定。
//!
//! 依据 2025 年按病种付费管理暂行办法第四条、第六条：预算执行须严格、调整须按程序
//! ⇒ **口径版本必须带**。本模块落两个判定算子之一——版本存在性与可比性：两期版本
//! 不同即标「口径不可比」而非硬算同比；版本缺失即不可比。
//!
//! **版本串比较不假设单一格式**：task 18 合成数据已警示 budget_version 写法分裂
//! （压力集 `BV-2026-03`/`BV-2025-11` vs make_samples `V2026.03`/`V2025.12`），
//! 故只做**字符串相等**比较，不解析、不排序、不假设前缀格式。

use rust_decimal::Decimal;

/// 版本可比性判定结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VersionComparability {
    /// 两期都带版本且版本串相同 → 可比，可出同比。
    Comparable,
    /// 任一期版本缺失（None 或 trim 后为空）→ 不可比（缺失即不可比）。
    MissingVersion,
    /// 两期都带版本但版本串不同 → 不可比（不硬算同比）。
    VersionMismatch,
}

/// 判定两期预算版本的可比性。
///
/// - 任一期版本缺失（`None` 或 trim 后为空）→ [`VersionComparability::MissingVersion`]；
/// - 版本串不同 → [`VersionComparability::VersionMismatch`]（不硬算同比）；
/// - 版本串相同 → [`VersionComparability::Comparable`]。
///
/// 只看版本串，**不看内容（金额）**——内容差异属数据质量问题（重复检测/版本一致性
/// 由别的算子管），不在版本可比性判定里硬算。
pub fn compare_versions(prev: Option<&str>, curr: Option<&str>) -> VersionComparability {
    let prev_t = prev.map(str::trim).filter(|s| !s.is_empty());
    let curr_t = curr.map(str::trim).filter(|s| !s.is_empty());
    match (prev_t, curr_t) {
        (None, _) | (_, None) => VersionComparability::MissingVersion,
        (Some(p), Some(c)) => {
            if p == c {
                VersionComparability::Comparable
            } else {
                VersionComparability::VersionMismatch
            }
        }
    }
}

/// 一方预算条目（供版本可比性判定）：版本串 + 金额。
///
/// 金额**不参与**版本可比性判定，仅用于「版本不同但内容相同 / 版本相同内容不同」
/// 边界对照——证明判定只看版本串。
#[derive(Debug, Clone)]
pub struct VersionedBudget {
    /// 预算版本号（缺失为 None）。
    pub budget_version: Option<String>,
    /// 预算金额（十进制；不参与版本判定）。
    pub budget_amount: Decimal,
}

impl VersionedBudget {
/// 便捷构造。
    pub fn new(version: Option<&str>, amount: Decimal) -> Self {
        Self {
            budget_version: version.map(|s| s.to_string()),
            budget_amount: amount,
        }
    }
}

/// 判定两期预算条目的版本可比性（委托 [`compare_versions`]，忽略金额）。
pub fn compare_budget_versions(prev: &VersionedBudget, curr: &VersionedBudget) -> VersionComparability {
    compare_versions(
        prev.budget_version.as_deref(),
        curr.budget_version.as_deref(),
    )
}

/// 能否出同比：版本须存在且一致。
pub fn can_compare(prev: Option<&str>, curr: Option<&str>) -> bool {
    compare_versions(prev, curr) == VersionComparability::Comparable
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    /// 边界一：版本缺失 → 不可比（缺失即不可比）。
    #[test]
    fn missing_version_is_incomparable() {
        assert_eq!(
            compare_versions(None, Some("BV-2026-03")),
            VersionComparability::MissingVersion
        );
        assert_eq!(
            compare_versions(Some("BV-2026-03"), None),
            VersionComparability::MissingVersion
        );
        // 空白字符串版本视同缺失（trim 后为空）
        assert_eq!(
            compare_versions(Some("  "), Some("BV-2026-03")),
            VersionComparability::MissingVersion
        );
        assert!(!can_compare(None, Some("BV-2026-03")));
    }

    /// 边界二：版本不同但内容（金额）相同 → 仍不可比（判定只看版本串，不硬算同比）。
    #[test]
    fn different_versions_not_comparable_even_same_content() {
        let prev = VersionedBudget::new(Some("BV-2026-03"), d("15000.00"));
        let curr = VersionedBudget::new(Some("BV-2025-11"), d("15000.00")); // 金额相同
        assert_eq!(
            compare_budget_versions(&prev, &curr),
            VersionComparability::VersionMismatch,
            "版本不同即不可比，金额相同也不硬算同比"
        );
        assert!(!can_compare(Some("BV-2026-03"), Some("BV-2025-11")));
    }

    /// 边界三：版本相同但内容（金额）不同 → 版本层面可比（内容差异不属版本判定）。
    #[test]
    fn same_versions_comparable_even_different_content() {
        let prev = VersionedBudget::new(Some("BV-2026-03"), d("15000.00"));
        let curr = VersionedBudget::new(Some("BV-2026-03"), d("16250.00")); // 金额不同
        assert_eq!(
            compare_budget_versions(&prev, &curr),
            VersionComparability::Comparable,
            "版本相同即可比，内容（金额）差异不属版本判定"
        );
        assert!(can_compare(Some("BV-2026-03"), Some("BV-2026-03")));
    }

    /// 单测断言：版本不同的两期不产同比（can_compare=false）。
    #[test]
    fn different_versions_no_yoy() {
        // 覆盖 task 18 警示的写法分裂：BV- 与 V 前缀都不假设，只串比较
        assert!(!can_compare(Some("BV-2026-03"), Some("V2026.03")));
        assert!(!can_compare(Some("BV-2025-11"), Some("BV-2026-03")));
        // 同格式同串才可比
        assert!(can_compare(Some("BV-2026-03"), Some("BV-2026-03")));
        assert!(can_compare(Some("V2026.03"), Some("V2026.03")));
    }
}