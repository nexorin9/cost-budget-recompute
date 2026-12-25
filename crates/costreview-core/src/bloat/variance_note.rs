//! 冗余估计器 · 科室差异说明 txt/docx：长文本段占比 + 近似重复段落占比。
//!
//! 第三套判据面向自由文本的科室差异说明。这套材料是**非权威输入**（只作解释线索，
//! 不得作为数字来源），它的冗余估计只服务于「压缩后给模型看的上下文有多大」，
//! **不参与金额计算**。
//!
//! - 判据一（长文本段占比）：超阈值字节数的段落占比——冗长段落是上下文膨胀的主因；
//! - 判据二（近似重复段落占比）：段落归一化（去首尾空白 + 压缩内部空白）后按内容 hash
//!   去重，重复段落占比——科室说明里反复粘贴的同一段话。
//!
//! 冗余比 `ratio = max(两判据)`，与明细 CSV / 预算表同一哲学。
//! txt 与 docx 两种载体都解析；**解析失败显式报错，不静默产出空文本**。

use crate::error::{CostReviewError, Result};
use crate::ingest::file_drop::decode_bytes;
use std::io::Read as _;
use std::path::Path;
use std::time::Instant;

/// 长文本段默认阈值（UTF-8 字节数）。可由 `config/pipeline.toml` 覆盖（task id 22）。
pub const DEFAULT_LONG_PARAGRAPH_BYTES: usize = 256;

/// 差异说明冗余估算结果。
#[derive(Debug, Clone, PartialEq)]
pub struct NoteEstimate {
    /// 冗余比 0.0–1.0（= max(长文本段占比, 近似重复段落占比)）。
    pub ratio: f64,
    /// 段落总数（已滤空段）。
    pub total_paragraphs: usize,
    /// 超长段落数（字节数 > 阈值）。
    pub long_paragraphs: usize,
    /// 唯一段落数（归一化后按内容 hash 去重）。
    pub unique_paragraphs: usize,
    /// 近似重复段落数（段落总数 − 唯一段落数）。
    pub duplicate_paragraphs: usize,
    /// 全文字节数。
    pub total_bytes: usize,
    /// 采用的长文本段阈值（字节）。
    pub long_threshold_bytes: usize,
    /// 估算耗时（毫秒）。
    pub elapsed_ms: u128,
    /// 人可读分项明细（台账与报错用）。
    pub detail: String,
}

impl NoteEstimate {
    /// 长文本段占比 0.0–1.0。
    pub fn long_ratio(&self) -> f64 {
        if self.total_paragraphs == 0 {
            0.0
        } else {
            self.long_paragraphs as f64 / self.total_paragraphs as f64
        }
    }

    /// 近似重复段落占比 0.0–1.0。
    pub fn duplicate_ratio(&self) -> f64 {
        if self.total_paragraphs == 0 {
            0.0
        } else {
            self.duplicate_paragraphs as f64 / self.total_paragraphs as f64
        }
    }
}

/// 解析一份差异说明（txt 或 docx）为段落列表。解析失败显式报错。
///
/// - `.docx`：解压取 `word/document.xml`，按 `<w:p>` 段 + `<w:t>` 文本轻量抽取；
/// - 其余（`.txt` / `.md`）：按编码探测（UTF-8 / GB18030）解码后按空行分段。
pub fn parse_note(path: &Path) -> Result<Vec<String>> {
    let path_str = path.display().to_string();
    let bytes = std::fs::read(path).map_err(|source| CostReviewError::Io {
        path: path_str.clone(),
        source,
    })?;
    let ext = path
        .extension()
        .map(|s| s.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    if ext == "docx" {
        let xml = extract_docx_xml(&bytes, &path_str)?;
        Ok(docx_paragraphs(&xml))
    } else {
        let (_encoding, text) = decode_bytes(&bytes, &path_str)?;
        Ok(paragraphs_from_text(&text))
    }
}

/// 按空行（连续空白行）把文本分成段落；滤掉全空段。无换行的单行文本 → 1 段。
pub fn paragraphs_from_text(text: &str) -> Vec<String> {
    let mut paras: Vec<String> = Vec::new();
    for block in text.split('\n') {
        // 以空行（去空白后为空）为段落分隔；这里按「连续非空行聚成一段」更贴近说明文，
        // 但科室说明常以单换行分段，故采用：每个非空白行即一段（保守，不过度合并）。
        let line = block.trim();
        if !line.is_empty() {
            paras.push(line.to_string());
        }
    }
    // 若整份文本只有一个空行结构（纯空白），返回空。
    paras
}

/// 从 docx 字节流抽取 `word/document.xml` 文本。解压失败 / 缺 document.xml 显式报错。
fn extract_docx_xml(bytes: &[u8], path_str: &str) -> Result<String> {
    let reader = std::io::Cursor::new(bytes);
    let mut archive = zip::ZipArchive::new(reader).map_err(|e| CostReviewError::NoteParse {
        path: path_str.to_string(),
        reason: format!("docx 解压失败（不是合法 zip 容器）：{e}"),
    })?;
    let mut xml_file =
        archive.by_name("word/document.xml").map_err(|e| CostReviewError::NoteParse {
            path: path_str.to_string(),
            reason: format!("缺少 word/document.xml 正文：{e}"),
        })?;
    let mut xml = String::new();
    xml_file.read_to_string(&mut xml).map_err(|e| CostReviewError::NoteParse {
        path: path_str.to_string(),
        reason: format!("document.xml 读取失败：{e}"),
    })?;
    Ok(xml)
}

/// 从 document.xml 轻量抽取段落文本：按 `</w:p>` 分段，段内抽 `<w:t>…</w:t>`。
///
/// 不引完整 XML 解析器（说明文非权威输入，抽取服务于上下文规模估算）；
/// 处理 `<w:t>` 与带属性的 `<w:t xml:space="preserve">`，避开 `<w:tbl>/<w:tc>/<w:tr>` 误匹配。
fn docx_paragraphs(xml: &str) -> Vec<String> {
    let mut paras: Vec<String> = Vec::new();
    for chunk in xml.split("</w:p>") {
        let text = extract_wt_text(chunk);
        let decoded = decode_basic_entities(text.trim());
        if !decoded.is_empty() {
            paras.push(decoded);
        }
    }
    paras
}

/// 抽取一段 XML 里所有 `<w:t>…</w:t>` 的文本并拼接。
fn extract_wt_text(chunk: &str) -> String {
    let mut text = String::new();
    let mut pos = 0;
    while let Some(rel) = chunk[pos..].find("<w:t") {
        let tag_start = pos + rel;
        let after_tag_name = &chunk[tag_start + 4..];
        // `<w:t` 后必须紧跟 `>` 或空白或 `/`，否则是 `<w:tbl>/<w:tc>/<w:tr>` 等误匹配。
        let Some(next_ch) = after_tag_name.chars().next() else {
            break;
        };
        if !(next_ch == '>' || next_ch == ' ' || next_ch == '\t' || next_ch == '\n' || next_ch == '\r' || next_ch == '/') {
            pos = tag_start + 4;
            continue;
        }
        let Some(gt_rel) = after_tag_name.find('>') else {
            break;
        };
        let content_start = tag_start + gt_rel + 1;
        let rest = &chunk[content_start..];
        match rest.find("</w:t>") {
            Some(close_rel) => {
                text.push_str(&rest[..close_rel]);
                pos = content_start + close_rel + 6;
            }
            None => break,
        }
    }
    text
}

/// 解码 docx 常见 XML 实体（&amp; &lt; &gt; &quot; &apos;）。
fn decode_basic_entities(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// 段落归一化（去首尾空白 + 压缩内部空白），用于近似重复判定。
fn normalize(paragraph: &str) -> String {
    paragraph.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 冗余估算：长文本段占比 + 近似重复段落占比。
///
/// 空段落列表返回 ratio=0，不 panic。`long_threshold_bytes` 为长文本段阈值（UTF-8 字节）。
pub fn estimate(paragraphs: &[String], long_threshold_bytes: usize) -> NoteEstimate {
    let start = Instant::now();
    // 滤空段（归一化后为空的不计）。
    let meaningful: Vec<&String> = paragraphs
        .iter()
        .filter(|p| !normalize(p).is_empty())
        .collect();
    let total_paragraphs = meaningful.len();

    // 判据一：长文本段占比（UTF-8 字节数超阈值）。
    let long_paragraphs = meaningful
        .iter()
        .filter(|p| p.len() > long_threshold_bytes)
        .count();

    // 判据二：近似重复段落占比（归一化后内容 hash 去重）。
    let mut hashes: std::collections::HashSet<String> = std::collections::HashSet::new();
    for p in &meaningful {
        hashes.insert(crate::ccr::compute_key(normalize(p).as_bytes()));
    }
    let unique_paragraphs = hashes.len();
    let duplicate_paragraphs = total_paragraphs.saturating_sub(unique_paragraphs);

    let total_bytes: usize = meaningful.iter().map(|p| p.len()).sum();
    let long_ratio = if total_paragraphs == 0 {
        0.0
    } else {
        long_paragraphs as f64 / total_paragraphs as f64
    };
    let dup_ratio = if total_paragraphs == 0 {
        0.0
    } else {
        duplicate_paragraphs as f64 / total_paragraphs as f64
    };
    let ratio = long_ratio.max(dup_ratio);
    let elapsed_ms = start.elapsed().as_millis();

    NoteEstimate {
        ratio,
        total_paragraphs,
        long_paragraphs,
        unique_paragraphs,
        duplicate_paragraphs,
        total_bytes,
        long_threshold_bytes,
        elapsed_ms,
        detail: format!(
            "差异说明冗余：{} 段中超长 {} 段（占比 {:.4}，阈值 {} 字节），近似重复 {} 段（占比 {:.4}，唯一 {}），取较大者 {:.4}",
            total_paragraphs,
            long_paragraphs,
            long_ratio,
            long_threshold_bytes,
            duplicate_paragraphs,
            dup_ratio,
            unique_paragraphs,
            ratio
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 边界一：空文件（0 段）——ratio=0，不 panic。
    #[test]
    fn empty_note_estimates_zero() {
        let est = estimate(&[], DEFAULT_LONG_PARAGRAPH_BYTES);
        assert_eq!(est.total_paragraphs, 0);
        assert_eq!(est.ratio, 0.0);
        assert_eq!(est.long_ratio(), 0.0);
        assert_eq!(est.duplicate_ratio(), 0.0);
    }

    /// 边界二：纯空白文本——滤空段后 0 段，ratio=0。
    #[test]
    fn whitespace_only_note_estimates_zero() {
        let paras = paragraphs_from_text("   \n\n\t  \n   ");
        assert!(paras.is_empty(), "纯空白应滤成 0 段");
        let est = estimate(&paras, DEFAULT_LONG_PARAGRAPH_BYTES);
        assert_eq!(est.ratio, 0.0);
    }

    /// 边界三：GB18030 生僻字文本——编码探测解码后段落含生僻字。
    #[test]
    fn gb18030_rare_char_note_parsed() {
        let dir = std::env::temp_dir().join("costreview-task21-gb18030");
        std::fs::create_dir_all(&dir).expect("临时目录应可建");
        let path = dir.join("note_gb18030.txt");
        // 用 encoding_rs 把含生僻字 𠮷 的文本编成 GB18030 落盘
        let text = "𠮷星重症医学科本月卫生材料超支明显。\n低值耗材与卫生材料口径不同，不得互推。\n";
        let (cow, _, _) = encoding_rs::GB18030.encode(text);
        std::fs::write(&path, &cow[..]).expect("写入应成功");
        let paras = parse_note(&path).expect("GB18030 说明应可解析");
        assert_eq!(paras.len(), 2);
        assert!(paras[0].contains('𠮷'), "生僻字应被正确解码：{}", paras[0]);
        assert!(paras[0].contains("卫生材料"));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// 边界四：超长单段（>100KB）——计入超长段，ratio 体现。
    #[test]
    fn oversized_single_paragraph_counted() {
        // 100KB+ 单段
        let big = "x".repeat(100 * 1024 + 10);
        let paras = vec![big.clone(), "短段。".to_string()];
        let est = estimate(&paras, DEFAULT_LONG_PARAGRAPH_BYTES);
        assert_eq!(est.total_paragraphs, 2);
        assert_eq!(est.long_paragraphs, 1, "100KB 段应判超长");
        assert!((est.long_ratio() - 0.5).abs() < 1e-9);
        assert!(est.total_bytes > 100 * 1024);
    }

    /// 边界五：无换行的单行文本——1 段。
    #[test]
    fn single_line_without_newline_is_one_paragraph() {
        let paras = paragraphs_from_text("本科室本月无重大差异，详见系统台账。");
        assert_eq!(paras.len(), 1);
        let est = estimate(&paras, DEFAULT_LONG_PARAGRAPH_BYTES);
        assert_eq!(est.total_paragraphs, 1);
        assert_eq!(est.ratio, 0.0);
    }

    /// 人工计数对拍一：冗余比 0.9（长文本段判据）——10 段中 9 段超阈值。
    #[test]
    fn manual_count_long_bloat_09() {
        let threshold = 10;
        let mut paras = Vec::new();
        for i in 0..9 {
            // 每段 20 字节 > 阈值 10 → 超长
            paras.push(format!("段{}的内容超过阈值", i));
        }
        paras.push("短。".to_string()); // 不超长
        // 确保 9 段互不相同（避免重复判据干扰）：上面已含 i 区分
        let est = estimate(&paras, threshold);
        // 人工计数：10 段，超长 9（每段 UTF-8 字节 > 10），重复 0
        assert_eq!(est.total_paragraphs, 10);
        assert_eq!(est.long_paragraphs, 9);
        assert_eq!(est.duplicate_paragraphs, 0);
        assert!((est.long_ratio() - 0.9).abs() < 1e-9);
        assert!((est.ratio - 0.9).abs() < 1e-9, "ratio = max(0.9, 0.0) = 0.9");
    }

    /// 人工计数对拍二：冗余比 0.2（近似重复判据）——10 段中 2 段重复。
    /// 重复用「首尾空白变体」构造（normalize 去首尾空白 + 压缩内部空白后相等）。
    #[test]
    fn manual_count_dup_bloat_02() {
        let threshold = 10_000; // 阈值很高 → 无超长段
        let mut paras: Vec<String> = Vec::new();
        for i in 0..8 {
            paras.push(format!("第{i}个差异说明段落内容"));
        }
        paras.push(format!("  {}  ", paras[0])); // 首尾空白 → 与第 0 段归一化后同
        paras.push(format!("\t{}", paras[1]));   // 制表符前导 → 与第 1 段归一化后同
        let est = estimate(&paras, threshold);
        // 人工计数：10 段，唯一 8（两段重复），重复 2，超长 0
        assert_eq!(est.total_paragraphs, 10);
        assert_eq!(est.unique_paragraphs, 8);
        assert_eq!(est.duplicate_paragraphs, 2);
        assert_eq!(est.long_paragraphs, 0);
        assert!((est.duplicate_ratio() - 0.2).abs() < 1e-9);
        assert!((est.ratio - 0.2).abs() < 1e-9, "ratio = max(0.0, 0.2) = 0.2");
    }

    /// 归一化语义：去首尾空白 + 压缩内部连续空白为单空格；内部单空格保留。
    #[test]
    fn normalization_collapses_whitespace() {
        assert_eq!(normalize("  本月  卫生材料  "), normalize("本月 卫生材料"));
        assert_eq!(normalize("第0个差异"), normalize("  第0个差异  "));
        // 内部单空格不删除：「第 1 个」与「第1个」归一化后仍不同（避免过度合并）
        assert_ne!(normalize("第 1 个"), normalize("第1个"));
    }

    /// docx 载体解析：构造最小 docx（zip + word/document.xml），抽段落文本。
    #[test]
    fn docx_carrier_parsed() {
        use std::io::Write as _;
        use zip::write::SimpleFileOptions;
        use zip::ZipWriter;

        let xml = "<?xml version=\"1.0\" encoding=\"UTF-8\"?><w:document><w:body>\
            <w:p><w:r><w:t>心脏大血管外科本月检查费超支。</w:t></w:r></w:p>\
            <w:p><w:r><w:t>低值耗材与卫生材料口径不同。</w:t></w:r></w:p>\
            <w:p><w:r><w:t xml:space=\"preserve\">含 &amp; 实体的段落。</w:t></w:r></w:p>\
            </w:body></w:document>";

        let dir = std::env::temp_dir().join("costreview-task21-docx");
        std::fs::create_dir_all(&dir).expect("临时目录应可建");
        let path = dir.join("note.docx");
        let file = std::fs::File::create(&path).expect("创建 docx 应成功");
        let mut writer = ZipWriter::new(file);
        writer
            .start_file("word/document.xml", SimpleFileOptions::default())
            .expect("start_file 应成功");
        writer.write_all(xml.as_bytes()).expect("写入应成功");
        writer.finish().expect("finish 应成功");

        let paras = parse_note(&path).expect("docx 说明应可解析");
        assert_eq!(paras.len(), 3, "应抽出 3 段：{paras:?}");
        assert!(paras[0].contains("检查费超支"));
        assert!(paras[1].contains("低值耗材"));
        assert!(paras[2].contains("含 & 实体"), "XML 实体应被解码：{}", paras[2]);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// docx 解析失败显式报错（非 zip 容器），不静默产出空文本。
    #[test]
    fn broken_docx_errors_explicitly() {
        let dir = std::env::temp_dir().join("costreview-task21-broken");
        std::fs::create_dir_all(&dir).expect("临时目录应可建");
        let path = dir.join("broken.docx");
        std::fs::write(&path, b"this is not a zip file").expect("写入应成功");
        let err = parse_note(&path).expect_err("非 zip 容器应显式报错");
        let msg = err.to_string();
        assert!(msg.contains("差异说明解析失败"), "错误信息：{msg}");
        assert!(msg.contains("broken.docx"), "错误应含路径：{msg}");
        std::fs::remove_dir_all(&dir).ok();
    }
}