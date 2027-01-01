//! 手表维修报价核心：价目库数据模型、查价、精确改价、新增/修改/改名/删除、工作清单报价与客户版文案。
//!
//! 本模块是 `watch-quote-agent-preset/lib/quote-core.js` 的纯 Rust 移植，不依赖文件系统、
//! 不依赖 GPUI，也不引入除 `serde` / `serde_json` 之外的 crate。独立桌面应用（UI）与 agent
//! 工具共用这里的同一套规则与数据结构。
//!
//! # 与 JS 版的刻意差异（均已在此文件与 `tests/quote_core.rs` 中锁定）
//!
//! * 没有 NFKC：`norm` 手工折叠全角 ASCII（`Ａ-Ｚ`、`ａ-ｚ`、`０-９`、全角标点）、全角空格
//!   `U+3000` 与全角 `￥`，再做小写并只保留 Unicode 字母/数字。因此全角数字的序列号/金额
//!   （如 `０８５９`、`８８`）比 JS 版更宽容，能被识别；JS 版只认同半角数字。
//! * `apply_action("quote")` 在 `text` 非空时会把 `text` 写回 `work_list`
//!   （`work_list_changed = true`），让 UI 右侧清单跟随 agent 收到的新清单；JS 版不改清单文件。
//! * `apply_action("quote")` 在 `work_list` 为空时返回空清单文案
//!   （`已确认 0 条，合计 ¥0。` / `清单是空的。`），而不是像 JS 的 `dispatchAction` 那样抛错。
//! * 价格四舍五入到两位小数后若变成 0（例如 `0.004`）会被拒绝；JS 的 `cleanPrice` 只检查
//!   舍入前的值，会把这种价格存成 0。
//! * 错误以 `Result<_, String>` 返回中文消息，代替 JS 的 `QuoteToolError`；不读写磁盘、不备份。
//!
//! 业务规则（别名、颜色限制、项目评分、相近候选、序列号、显式金额覆盖、客户版文案）与
//! JS 版保持一致。

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;

// ===========================================================================
// 数据模型（与 data/quote-data.json 完全兼容）
// ===========================================================================

/// 店铺信息。对应 JSON 的 `shop` 对象。
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct Shop {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub phone: String,
    #[serde(default)]
    pub note: String,
}

/// 整本价目库。对应 `data/quote-data.json` 的顶层结构。
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct QuoteBook {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub shop: Shop,
    #[serde(default)]
    pub categories: Vec<String>,
    #[serde(default)]
    pub models: Vec<Model>,
}

/// 一个手表型号（如 `GT6/46`）。`order` 仅随数据保存，本模块不按它重排。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Model {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub order: i32,
    #[serde(default)]
    pub items: Vec<Item>,
}

/// 一条维修报价。`color`、`remark` 缺失时按空串读入。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Item {
    pub id: String,
    pub repair_item: String,
    #[serde(default)]
    pub color: String,
    pub price: f64,
    #[serde(default)]
    pub remark: String,
}

/// 扁平化的一行报价（型号 + 条目），供 UI 列表与改价结果使用。
#[derive(Clone, Debug, PartialEq)]
pub struct BookRow {
    pub model_id: String,
    pub model_name: String,
    pub category: String,
    pub item_id: String,
    pub repair_item: String,
    pub color: String,
    pub price: f64,
    pub remark: String,
}

/// `QuoteBook::add_item` 的输入。未提供的可选字段请传空串。
#[derive(Clone, Debug)]
pub struct AddItemInput {
    /// 现有型号名或型号 id；配合 `category` 时也可作为新模型名。
    pub model: String,
    /// 维修项目名；会按价目库既有叫法归一（如 `换外屏` → `更换外屏`）。
    pub item: String,
    pub color: String,
    pub remark: String,
    /// 仅当 `model` 不存在且需要新建型号时使用；已有型号会忽略它。
    pub category: String,
    pub price: f64,
}

/// 新增成功的回执。
#[derive(Clone, Debug)]
pub struct AddOutcome {
    pub model_name: String,
    pub model_id: String,
    pub created_model: bool,
    pub item: Item,
}

/// 手动删除一条报价后的回执。
///
/// `removed_model` 为 `true` 表示这是该型号最后一条报价，空型号也随之一并移除。
#[derive(Clone, Debug)]
pub struct DeleteOutcome {
    pub row: BookRow,
    pub removed_model: bool,
}

/// 按 id 改价的结果。
///
/// * `row`：改后的行；价格未变（本来就是该价）时是当前行。
/// * 判断是否真的写入：`message` 以 `已改价：` 还是 `未修改：` 开头（等价地，改价场景下
///   `old_price == new_price` 表示未变；对原本存了超过两位小数的旧价格，请以 `message`
///   为准，因为不会把旧价静默写回）。
#[derive(Clone, Debug)]
pub struct PriceChange {
    pub row: BookRow,
    pub old_price: f64,
    pub new_price: f64,
    pub message: String,
}

/// 型号改名的回执（只改 `Model::name`，id、系列与全部条目保持不变）。
#[derive(Clone, Debug)]
pub struct ModelRename {
    pub model_id: String,
    pub old_name: String,
    pub new_name: String,
    pub item_count: usize,
}

/// 删除整个型号（连同该型号的全部维修项目）后的回执。
#[derive(Clone, Debug)]
pub struct DeleteModelOutcome {
    /// 被删除型号的完整快照（含全部条目），供界面提示与测试核对。
    pub model: Model,
    /// 一并移除的维修项目条数。
    pub removed_items: usize,
    /// 删除后价目表剩余的型号数。
    pub remaining_models: usize,
}

/// 报价明细里的一条命中条目。
#[derive(Clone, Debug, PartialEq)]
pub struct LineItem {
    pub id: String,
    /// 库内项目名（如 `更换中框组件`）。
    pub name: String,
    pub color: String,
    pub price: f64,
    pub remark: String,
    /// 数量：清单里写 `换外屏*7个` / `换外屏×7` 等时大于 1，默认为 1。
    pub qty: u32,
}

/// 已确认的一行清单。
#[derive(Clone, Debug)]
pub struct ConfirmedLine {
    /// 原清单中的 1 起始行号（空行、注释行也计数）。
    pub line_no: usize,
    /// 原条（去除首尾空白，保留用户写法）。
    pub raw: String,
    /// 四位数字序列号（去掉前导 `#`/`＃`），没有则为 `None`。
    pub serial: Option<String>,
    pub model_id: String,
    /// 库内型号名（如 `watchUlitmate一代`）。
    pub model_name: String,
    /// 对客显示名（`watchUlitmate一代` → `非凡大师一代`）。
    pub display_name: String,
    /// 用户写的颜色/规格原文；没写为 `None`。
    pub color: Option<String>,
    /// 用户写的维修项目原文，多项目以单个空格连接（如 `换屏幕 换心率玻璃`）。
    pub repair_text: String,
    pub items: Vec<LineItem>,
    /// 本行最终金额（店主在行尾写了显式金额时取该金额）。
    pub amount: f64,
    /// 命中条目的目录价合计。
    pub catalog_sum: f64,
}

/// 待确认的一行清单（不计入合计）。
#[derive(Clone, Debug)]
pub struct PendingLine {
    pub line_no: usize,
    pub raw: String,
    pub serial: Option<String>,
    pub reason: String,
}

/// 一次清单报价的完整结果。
#[derive(Clone, Debug)]
pub struct QuoteResult {
    pub confirmed: Vec<ConfirmedLine>,
    pub pending: Vec<PendingLine>,
    /// 已确认金额合计（两位小数），不含待确认行。
    pub total: f64,
    /// 客户版正文：`### 序列号 …｜…` / `### 无序列号｜…` 分组标题与客户话术，
    /// 不含店主摘要、`## 客户版（可直接复制）` 标题和待确认段；没有已确认行时为空串。
    /// 末尾带换行。
    pub customer_markdown: String,
    /// 完整的店主版 Markdown，与 JS `quoteMarkdown` 输出一致（摘要 + 客户版 + 待确认）。
    pub markdown: String,
}

/// `apply_action` 的统一回执。
///
/// * `changed`：价目库是否被修改（仅 `set_price` 实际改价、`add_item` 成功时为 `true`）。
/// * `work_list_changed`：`work_list` 是否被 `quote` 的 `text` 覆盖。
/// * `activity`：给 UI 活动记录用的短句。
#[derive(Clone, Debug)]
pub struct ActionOutcome {
    pub message: String,
    pub changed: bool,
    pub work_list_changed: bool,
    pub activity: String,
}

// ===========================================================================
// 常量
// ===========================================================================

/// 价目库里真实型号名的对客显示名。
const CUSTOMER_MODEL_NAMES: &[(&str, &str)] = &[
    ("watchUlitmate一代", "非凡大师一代"),
    ("watchUlitmate二代", "非凡大师二代"),
];

/// 型号别名（大小写、空格、标点在 `norm` 后匹配）。顺序与原 JS 一致。
const MODEL_ALIASES: &[(&str, &str)] = &[
    ("gt5pro陶瓷", "GT5Pro陶瓷款"),
    ("非凡大师一代", "watchUlitmate一代"),
    ("非凡大师1代", "watchUlitmate一代"),
    ("非凡大师二代", "watchUlitmate二代"),
    ("非凡大师2代", "watchUlitmate二代"),
    ("watch非凡大师一代", "watchUlitmate一代"),
    ("watch非凡大师1代", "watchUlitmate一代"),
    ("watch非凡大师二代", "watchUlitmate二代"),
    ("watch非凡大师2代", "watchUlitmate二代"),
    ("watchultimate一代", "watchUlitmate一代"),
    ("watchultimate1代", "watchUlitmate一代"),
    ("watchultimate二代", "watchUlitmate二代"),
    ("watchultimate2代", "watchUlitmate二代"),
    ("watchultimate2", "watchUlitmate二代"),
    ("gt6男款", "GT6/46"),
    ("gt6女款", "GT6/41"),
    ("gt5男款", "GT5/46"),
    ("gt5女款", "GT5/41"),
    ("gt4男款", "GT4/46"),
    ("gt4女款", "GT4/41"),
];

const BASE_COLOR_WORDS: &[&str] = &[
    "太空银", "香槟金", "玫瑰金", "黑色", "银色", "金色", "绿色", "蓝色", "棕色", "白色", "灰色",
    "粉色", "紫色", "橙色", "黄色", "红色", "黑", "银", "金", "绿", "蓝", "棕", "白", "灰", "粉",
    "紫", "橙", "黄", "红",
];

/// 规格/材质词：不是颜色，但常写在颜色位置（如 `watch5/46 钛合金 0236 …`）。
/// 它们和颜色一样从维修项目里剔除；只有条目本身限定了颜色或备注限定了颜色时才判为不适用。
const SPEC_WORDS: &[&str] = &["钛合金", "钛金属", "不锈钢", "铝合金"];

/// 备注里会被当作颜色限制的完整颜色词（不含单字，避免把「黑」误判进备注）。
const REMARK_COLOR_WORDS: &[&str] = &[
    "太空银", "香槟金", "玫瑰金", "黑色", "银色", "金色", "绿色", "蓝色", "棕色", "白色", "灰色",
    "粉色", "紫色", "橙色", "黄色", "红色",
];

/// 改价 query 里会被忽略的虚词/动词。
const STOP_WORDS: &[&str] = &[
    "把", "将", "的", "价格", "价钱", "报价", "改价", "修改", "调整", "更新", "设置", "一下",
    "这个", "那个", "这条", "那条", "项目", "维修项目", "手表", "元", "块", "钱",
];

const REPAIR_ALIAS_TARGET: &str = "整机拆件调换配件";

const PRICE_ERROR: &str = "price 必须是大于 0 的数字。";
pub(crate) const ACTION_ERROR: &str = "action 必须是 quote、find、set_price、add_item、update_item、delete_item、rename_model 或 delete_model。";

const STRING_FIELDS: &[&str] = &[
    "text", "query", "id", "model", "item", "color", "remark", "category", "new_name",
];

const ALLOWED_FIELDS: &[&str] = &[
    "action", "text", "query", "id", "price", "model", "item", "color", "remark", "category",
    "new_name",
];

// ===========================================================================
// 基础文本 / 金额 / 价格工具
// ===========================================================================

/// 把一个字符折叠为 NFKC 近似形式：全角 ASCII → 半角 ASCII，全角空格 → 空格，`￥` → `¥`。
/// 该映射保持字符个数不变（1 个字符 → 1 个字符），因此可在折叠后的字符串上按字符下标定位，
/// 再切回原文。
fn fold_width_char(c: char) -> char {
    match c {
        '\u{FF01}'..='\u{FF5E}' => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
        '\u{3000}' => ' ',
        '\u{FFE5}' => '¥',
        _ => c,
    }
}

/// 仅做全角折叠，返回新字符串；字符数与原文一一对应。
fn fold_width(value: &str) -> String {
    value.chars().map(fold_width_char).collect()
}

/// 查价/改价/新增用的归一化：全角折叠、转小写、去掉所有非字母数字字符。
///
/// 这是 JS `norm`（NFKC + lower-case + 删除 `[^\p{L}\p{N}]`）的 Rust 近似；全角数字/字母/
/// 标点与全角 `￥` 会被折叠，其余非字母数字（空格、`/`、`-`、`¥`、标点、emoji 等）全部删除。
pub fn norm(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        let folded = fold_width_char(c);
        for lower in folded.to_lowercase() {
            if lower.is_alphanumeric() {
                out.push(lower);
            }
        }
    }
    out
}

/// 与 JS `Math.round` 对齐的舍入（正数半值向上；负数半值向 +∞）。
fn js_round(x: f64) -> f64 {
    if !x.is_finite() || x == 0.0 {
        return x;
    }
    if x.fract() == 0.0 {
        return x;
    }
    if x > 0.0 {
        x.round()
    } else {
        (x + 0.5).floor()
    }
}

/// 四舍五入到分（两位小数）：`(value * 100).round() / 100` 的 JS 等价物。
fn round2(value: f64) -> f64 {
    js_round(value * 100.0) / 100.0
}

/// 金额格式化，与 JS `money` 一致：整数不带 `.0`，非整数保留必要小数，最多两位。
///
/// ```
/// # use quote_agent::quote::money;
/// assert_eq!(money(70.0), "70");
/// assert_eq!(money(88.5), "88.5");
/// assert_eq!(money(12.55), "12.55");
/// assert_eq!(money(0.1 + 0.2), "0.3");
/// ```
pub fn money(value: f64) -> String {
    let n = round2(value);
    if n == 0.0 {
        return "0".to_string();
    }
    if !n.is_finite() {
        return format!("{n}");
    }
    let s = format!("{:.2}", n);
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() || s == "-0" {
        "0".to_string()
    } else {
        s.to_string()
    }
}

/// 校验并规范化价格：必须是有限、大于 0 的数字；四舍五入到两位小数后返回。
///
/// 与 JS `cleanPrice` 的差异：舍入后变成 `0.00` 的极小正数（如 `0.004`）也会被拒绝，
/// 避免把 0 元写入价目库。
pub fn validate_price(value: f64) -> Result<f64, String> {
    if !value.is_finite() || value <= 0.0 {
        return Err(PRICE_ERROR.to_string());
    }
    let rounded = round2(value);
    if !rounded.is_finite() || rounded <= 0.0 {
        return Err(PRICE_ERROR.to_string());
    }
    Ok(rounded)
}

// ===========================================================================
// QuoteBook 的查询与编辑
// ===========================================================================

impl QuoteBook {
    /// 全库报价条目总数（真实数据为 215）。
    pub fn total_items(&self) -> usize {
        self.models.iter().map(|m| m.items.len()).sum()
    }

    /// 按条目 id 查行（id 会 trim；空 id 返回 `None`）。同 id 重复时返回最靠前的。
    pub fn row(&self, item_id: &str) -> Option<BookRow> {
        let wanted = item_id.trim();
        if wanted.is_empty() {
            return None;
        }
        for model in &self.models {
            if let Some(item) = model.items.iter().find(|it| it.id == wanted) {
                return Some(book_row(model, item));
            }
        }
        None
    }

    /// UI 按条目 id 直接改价。
    ///
    /// * 价格先经 [`validate_price`] 校验并四舍五入到两位小数；非法价格返回 `Err`，价目库不变。
    /// * `id` 为空 → `Err("缺少条目 id。")`；找不到 → `Err("未修改：找不到条目 id「…」。")`。
    /// * 新价格与现价（四舍五入到分后）相同 → 不写入，返回 `Ok`，`message` 以 `未修改：` 开头，
    ///   `old_price` 为库内原值、`new_price` 为传入价格（通常相等），`row` 为当前行。
    /// * 真正改价 → 写入并返回 `Ok`，`row` 为改后行，`message` 以 `已改价：` 开头。
    ///
    /// 任何 `Err` 或未修改路径都不会改动价目库。
    pub fn set_price(&mut self, id: &str, price: f64) -> Result<PriceChange, String> {
        let wanted = id.trim();
        if wanted.is_empty() {
            validate_price(price)?;
            return Err("缺少条目 id。".to_string());
        }
        match set_price_internal(self, Some(wanted), None, price)? {
            PriceAttempt::Edit(edit) => Ok(PriceChange {
                row: edit.row,
                old_price: edit.old_price,
                new_price: edit.new_price,
                message: edit.message,
            }),
            PriceAttempt::Reject { message, .. } => Err(message),
        }
    }

    /// UI 完整编辑一条报价（项目名、颜色/规格、备注、价格）。
    ///
    /// * 各文本字段先 trim；`repair_item` 为空 → `Err("维修项目不能为空。")`。
    /// * 价格经 [`validate_price`] 校验并四舍五入到两位小数；非法 → `Err`。
    /// * id 为空/不存在 → `Err`。
    /// * 同型号内已有另一条 `norm(repair_item)` 与 `norm(color)` 都相同的条目 → `Err`；
    ///   排除自身，所以把某条原样保存或只改价格/备注不会撞自己。
    /// * 本项目名按输入原样保存（trim 后），**不做**口语归一；只有 `add_item` 才会把
    ///   `换外屏` 归一到库内既有叫法。
    /// * 所有校验都在写入前完成；返回 `Err` 时价目库不变。成功返回更新后的 [`BookRow`]。
    pub fn update_item(
        &mut self,
        id: &str,
        repair_item: &str,
        color: &str,
        remark: &str,
        price: f64,
    ) -> Result<BookRow, String> {
        let new_price = validate_price(price)?;
        let wanted = id.trim();
        if wanted.is_empty() {
            return Err("缺少条目 id。".to_string());
        }
        let repair = repair_item.trim();
        if repair.is_empty() {
            return Err("维修项目不能为空。".to_string());
        }
        let color = color.trim();
        let remark = remark.trim();
        let Some((mi, ii)) = find_item_by_id(self, wanted) else {
            return Err(format!("找不到条目 id「{wanted}」。"));
        };
        let new_name_norm = norm(repair);
        let new_color_norm = norm(color);
        let mut duplicate: Option<(String, String, String, f64)> = None;
        for (idx, it) in self.models[mi].items.iter().enumerate() {
            if idx == ii {
                continue;
            }
            if norm(&it.repair_item) == new_name_norm && norm(&it.color) == new_color_norm {
                duplicate = Some((it.id.clone(), it.repair_item.clone(), it.color.clone(), it.price));
                break;
            }
        }
        if let Some((dup_id, dup_name, dup_color, dup_price)) = duplicate {
            let color_part = if dup_color.is_empty() {
                String::new()
            } else {
                format!("（{dup_color}）")
            };
            return Err(format!(
                "同型号同项目同颜色已存在：{} {} {}{} ¥{}；请直接修改该条目。",
                self.models[mi].name,
                dup_id,
                dup_name,
                color_part,
                money(dup_price)
            ));
        }
        let snapshot = {
            let item = &mut self.models[mi].items[ii];
            item.repair_item = repair.to_string();
            item.color = color.to_string();
            item.remark = remark.to_string();
            item.price = new_price;
            item.clone()
        };
        Ok(book_row(&self.models[mi], &snapshot))
    }

    /// 手动删除一条报价；若它是该型号的最后一条，空型号也一并移除。
    ///
    /// * `id` 为空 → `Err("缺少条目 id。")`；找不到 → `Err("找不到条目 id「…」。")`。
    /// * 删除前先记录被删条目的完整 [`BookRow`]，供界面提示与测试核对。
    /// * 只删除条目（及因此变空的型号），不改动工作清单；工作清单里仍引用它的行
    ///   会在下一次核价时显示为待确认。
    /// * 任何失败路径都不会改动价目库。
    pub fn delete_item(&mut self, id: &str) -> Result<DeleteOutcome, String> {
        let wanted = id.trim();
        if wanted.is_empty() {
            return Err("缺少条目 id。".to_string());
        }
        let Some((mi, ii)) = find_item_by_id(self, wanted) else {
            return Err(format!("找不到条目 id「{wanted}」。"));
        };
        let row = book_row(&self.models[mi], &self.models[mi].items[ii]);
        self.models[mi].items.remove(ii);
        let removed_model = self.models[mi].items.is_empty();
        if removed_model {
            self.models.remove(mi);
        }
        Ok(DeleteOutcome { row, removed_model })
    }

    /// 新增一条报价；必要时（且提供了 `category`）新建型号。
    ///
    /// 与 JS `addItemInData` 的对应关系：
    /// * 成功 → `Ok(AddOutcome)`；型号、条目、是否新建型号都可从返回值取得。
    /// * 重复（同型号同项目同颜色）、型号不唯一、新型号未提供 `category` → `Err("未新增：…")`；
    ///   这是本方法相对 JS 返回 `changed:false` 的等价表达，`apply_action` 会把它转成
    ///   `Ok(ActionOutcome { changed: false, .. })` 供 agent 查看原因。
    /// * 缺少 `model` / `item`、价格非法 → `Err`。
    /// * 任何失败路径都不会改动价目库（新建型号、categories 追加、条目追加都在全部校验通过后）。
    ///
    /// 规则细节：
    /// * `model` 可以是型号 id、库内型号名或别名（如 `gt6男款`）；也会走无空格紧凑匹配。
    /// * 新条目的项目名按 `canonical_repair_name` 归一到本型号既有叫法；新型号则归一到全库
    ///   最常用的叫法（如 `换中框` → `更换中框组件`），全库都没有相近叫法时保留原样。
    /// * 新 id：型号取 `m{最大数字+1}`，条目取 `{model.id}-{最大尾号+1}`，并跳过已占用 id。
    /// * 新型号追加在 `models` 末尾，`order = 原 models.len()`，`categories` 去重追加。
    pub fn add_item(&mut self, input: AddItemInput) -> Result<AddOutcome, String> {
        match add_item_internal(self, input)? {
            AddInternalOutcome::Added { outcome, .. } => Ok(outcome),
            AddInternalOutcome::Rejected { message } => Err(message),
        }
    }

    /// 给型号改名（只改 `Model::name`，型号 id、所属系列与全部条目不变）。
    ///
    /// * `model_ref` 可以是型号 id、库内型号名、别名或紧凑写法（与 `add_item` 的型号解析一致）。
    /// * `new_name` 先 trim；为空、含换行或只含符号（`norm` 后为空）→ `Err`。
    /// * 与其它型号 `norm` 后重名 → `Err`；找不到/不唯一 → `Err`。
    /// * 新名称与原名称完全一致时也返回 `Ok`（`old_name == new_name`），价目库不变。
    /// * 任何失败路径都不会改动价目库。
    pub fn rename_model(&mut self, model_ref: &str, new_name: &str) -> Result<ModelRename, String> {
        let new_name = new_name.trim();
        if new_name.is_empty() {
            return Err("型号名称不能为空。".to_string());
        }
        if new_name.contains(['\n', '\r']) {
            return Err("型号名称不能包含换行。".to_string());
        }
        let new_key = norm(new_name);
        if new_key.is_empty() {
            return Err("型号名称不能只包含符号。".to_string());
        }
        let mi = resolve_model_ref(self, model_ref)?;
        if let Some((_, other)) = self
            .models
            .iter()
            .enumerate()
            .find(|(idx, model)| *idx != mi && norm(&model.name) == new_key)
        {
            return Err(format!("型号「{}」已存在，不能重名。", other.name));
        }
        let old_name = self.models[mi].name.clone();
        let item_count = self.models[mi].items.len();
        self.models[mi].name = new_name.to_string();
        Ok(ModelRename {
            model_id: self.models[mi].id.clone(),
            old_name,
            new_name: new_name.to_string(),
            item_count,
        })
    }

    /// 删除整个型号及其全部维修项目；`categories` 保持原样（可能留下空系列）。
    ///
    /// * `model_ref` 解析规则同 [`Self::rename_model`]。
    /// * 找不到/不唯一 → `Err`，价目库不变。
    /// * 不改动工作清单；清单里引用被删型号的行会在下一次核价时变成待确认。
    pub fn delete_model(&mut self, model_ref: &str) -> Result<DeleteModelOutcome, String> {
        let mi = resolve_model_ref(self, model_ref)?;
        let model = self.models.remove(mi);
        let removed_items = model.items.len();
        Ok(DeleteModelOutcome {
            model,
            removed_items,
            remaining_models: self.models.len(),
        })
    }
}

// ===========================================================================
// 清单报价
// ===========================================================================

/// 解析并计算一份工作清单，返回逐条结果与合计。不会修改价目库。
///
/// 空清单返回 `confirmed = []`、`pending = []`、`total = 0`，`markdown` 为
/// `已确认 0 条，合计 ¥0。\n\n清单是空的。\n`，`customer_markdown` 为空串。
pub fn quote_result(book: &QuoteBook, text: &str) -> QuoteResult {
    let (confirmed, pending, total) = collect_quote(book, text);

    let mut out: Vec<String> = Vec::new();
    let summary = if pending.is_empty() {
        format!("已确认 {} 条，合计 ¥{}。", confirmed.len(), money(total))
    } else {
        format!(
            "已确认 {} 条，合计 ¥{}；待确认 {} 条（未计入）。",
            confirmed.len(),
            money(total),
            pending.len()
        )
    };
    out.push(summary);
    out.push(String::new());

    let mut customer_lines: Vec<String> = Vec::new();
    if !confirmed.is_empty() {
        out.push("## 客户版（可直接复制）".to_string());
        out.push(String::new());

        // 按序列号首次出现的顺序分组；无序列号行按原顺序排在所有序列号组之后。
        let mut serial_groups: Vec<(String, Vec<usize>)> = Vec::new();
        let mut without_serial: Vec<usize> = Vec::new();
        for (idx, row) in confirmed.iter().enumerate() {
            match &row.serial {
                Some(serial) => {
                    if let Some((_, indices)) = serial_groups.iter_mut().find(|(s, _)| s == serial) {
                        indices.push(idx);
                    } else {
                        serial_groups.push((serial.clone(), vec![idx]));
                    }
                }
                None => without_serial.push(idx),
            }
        }

        for (serial, indices) in &serial_groups {
            let rows: Vec<&ConfirmedLine> = indices.iter().map(|&i| &confirmed[i]).collect();
            let mut labels: Vec<String> = Vec::new();
            for row in &rows {
                let label = customer_label(row);
                if !labels.contains(&label) {
                    labels.push(label);
                }
            }
            customer_lines.push(format!("### 序列号 {}｜{}", serial, labels.join(" / ")));
            customer_lines.push(String::new());
            let sentence = if rows.len() == 1 {
                customer_sentence(rows[0])
            } else {
                multi_row_sentence(&rows)
            };
            customer_lines.push(sentence);
            customer_lines.push(String::new());
        }
        for &idx in &without_serial {
            let row = &confirmed[idx];
            customer_lines.push(format!("### 无序列号｜{}", customer_label(row)));
            customer_lines.push(String::new());
            customer_lines.push(customer_sentence(row));
            customer_lines.push(String::new());
        }
        out.extend(customer_lines.iter().cloned());
    }

    if !pending.is_empty() {
        if out.last().map(|s| !s.is_empty()).unwrap_or(false) {
            out.push(String::new());
        }
        out.push("## 待确认（未计入合计）".to_string());
        out.push(String::new());
        for row in &pending {
            out.push(format!("- **{}**：{}", row.raw, row.reason));
        }
        out.push(String::new());
    }
    if confirmed.is_empty() && pending.is_empty() {
        out.push("清单是空的。".to_string());
    }

    let markdown = format!("{}\n", out.join("\n").trim());
    let customer_markdown = if customer_lines.is_empty() {
        String::new()
    } else {
        format!("{}\n", customer_lines.join("\n").trim())
    };

    QuoteResult {
        confirmed,
        pending,
        total,
        customer_markdown,
        markdown,
    }
}

/// 只要店主版 Markdown（与 JS `quoteMarkdown` 输出一致）。等价于 [`quote_result`]`.markdown`。
pub fn quote_markdown(book: &QuoteBook, text: &str) -> String {
    quote_result(book, text).markdown
}

/// 「核价结果」里一条已确认行的标题：`型号 · 颜色`（清单没写颜色时只有型号）。
pub fn confirmed_title(line: &ConfirmedLine) -> String {
    match &line.color {
        Some(color) => format!("{} · {color}", line.display_name),
        None => line.display_name.clone(),
    }
}

/// 「核价结果」里一条已确认行的明细：`序列号 0447 · 维修后盖`。
///
/// 单项目只列名称（数量大于 1 时追加 ` ×N`）；多项目逐项列价并用 ` + ` 连接；
/// 店主指定了与目录合计不同的金额时追加 `指定金额，目录合计 ¥…`。
pub fn confirmed_detail(line: &ConfirmedLine) -> String {
    let item_label = |item: &LineItem| {
        format!(
            "{}{}{}",
            item.name,
            if item.color.is_empty() {
                String::new()
            } else {
                format!("（{}）", item.color)
            },
            if item.qty > 1 {
                format!(" ×{}", item.qty)
            } else {
                String::new()
            }
        )
    };
    let mut parts: Vec<String> = Vec::new();
    parts.push(
        line.serial
            .as_ref()
            .map(|serial| format!("序列号 {serial}"))
            .unwrap_or_else(|| "无序列号".to_string()),
    );
    if line.items.len() == 1 {
        parts.push(item_label(&line.items[0]));
    } else {
        parts.push(
            line.items
                .iter()
                .map(|item| format!("{} ¥{}", item_label(item), money(item.price)))
                .collect::<Vec<_>>()
                .join(" + "),
        );
    }
    if (line.amount - line.catalog_sum).abs() > 0.005 {
        parts.push(format!("指定金额，目录合计 ¥{}", money(line.catalog_sum)));
    }
    parts.join(" · ")
}

/// 报价单「核价结果」的纯文本，供「复制」按钮写入剪贴板。
///
/// 与左侧列表一致：每条已确认行两行——`型号 · 颜色  ¥金额` 与明细（见
/// [`confirmed_detail`]），条目之间空一行，末尾一行 `合计 ¥…`。待确认行不包含在内；
/// 没有已确认行时返回空串。
pub fn quote_copy_text(result: &QuoteResult) -> String {
    if result.confirmed.is_empty() {
        return String::new();
    }
    let mut blocks: Vec<String> = result
        .confirmed
        .iter()
        .map(|line| {
            format!(
                "{}  ¥{}\n{}",
                confirmed_title(line),
                money(line.amount),
                confirmed_detail(line)
            )
        })
        .collect();
    blocks.push(format!("合计 ¥{}", money(result.total)));
    format!("{}\n", blocks.join("\n\n"))
}

/// 查型号/项目/id，返回给店主与 agent 的紧凑 Markdown（与 JS `findMarkdown` 输出一致）。
///
/// `raw_query` 为空（或全空白）时列出全部型号：`型号名（分类，N 条）` 每行一个。
/// 最多展示 30 行，超出时追加 `……还有 N 条`。
pub fn find_markdown(book: &QuoteBook, raw_query: &str) -> String {
    let query = raw_query.trim();
    if query.is_empty() {
        let lines: Vec<String> = book
            .models
            .iter()
            .map(|model| format!("{}（{}，{} 条）", model.name, model.category, model.items.len()))
            .collect();
        return format!("{}\n", lines.join("\n"));
    }

    let tokens: Vec<String> = query.split_whitespace().map(|s| s.to_string()).collect();
    let detected = detect_model_from_tokens(book, &tokens);
    if !detected.ambiguous.is_empty() {
        return format!(
            "型号不唯一：{}。请指定完整型号。\n",
            model_names(book, &detected.ambiguous).join("、")
        );
    }

    let mut rows: Vec<(usize, usize)>;
    let title: String;
    let mut note = String::new();

    if let Some(mi) = detected.model {
        rows = (0..book.models[mi].items.len())
            .map(|ii| (mi, ii))
            .collect();
        let forms = color_forms(book);
        let rest: Vec<String> = detected
            .rest_tokens
            .iter()
            .filter(|token| !is_pure_color(token, &forms))
            .cloned()
            .collect();
        let keyword = norm(&rest.join(""));
        if !keyword.is_empty() {
            let phrase = rest.join("");
            let strict: Vec<(usize, usize)> = rows
                .iter()
                .copied()
                .filter(|&(m, i)| {
                    let item = &book.models[m].items[i];
                    let haystack = norm(
                        &[
                            item.id.as_str(),
                            item.repair_item.as_str(),
                            item.color.as_str(),
                            item.remark.as_str(),
                        ]
                        .join(" "),
                    );
                    repair_score(&phrase, &norm(&item.repair_item)) > 0
                        || haystack.contains(&keyword)
                        || norm(&item.repair_item).contains(&keyword)
                })
                .collect();
            if !strict.is_empty() {
                rows = strict;
            } else {
                note = "该关键词没有精确命中，以下列出该型号全部报价供确认。".to_string();
            }
        }
        title = book.models[mi].name.clone();
    } else {
        let compact = norm(query);
        let fallback = detect_model_from_compact(book, &compact);
        if !fallback.ambiguous.is_empty() {
            return format!(
                "型号不唯一：{}。请指定完整型号。\n",
                model_names(book, &fallback.ambiguous).join("、")
            );
        }
        if let Some(mi) = fallback.model {
            rows = (0..book.models[mi].items.len())
                .map(|ii| (mi, ii))
                .collect();
            title = book.models[mi].name.clone();
        } else {
            let suggestions = model_name_suggestions(book, query);
            if !suggestions.is_empty() {
                return format!(
                    "没有找到「{query}」。相近型号：{}。\n",
                    suggestions.join("、")
                );
            }
            rows = all_row_indices(book)
                .into_iter()
                .filter(|&(mi, ii)| {
                    let model = &book.models[mi];
                    let item = &model.items[ii];
                    let haystack = norm(
                        &[
                            model.name.as_str(),
                            item.id.as_str(),
                            item.repair_item.as_str(),
                            item.color.as_str(),
                            item.remark.as_str(),
                        ]
                        .join(" "),
                    );
                    haystack.contains(&compact)
                })
                .collect();
            title = format!("搜索「{query}」");
            if rows.is_empty() {
                return format!("没有匹配「{query}」的报价。\n");
            }
        }
    }

    const LIMIT: usize = 30;
    let mut lines: Vec<String> = vec![format!("{}（{} 条）", title, rows.len())];
    if !note.is_empty() {
        lines.push(note);
    }
    for &(mi, ii) in rows.iter().take(LIMIT) {
        let item = &book.models[mi].items[ii];
        let color = if item.color.is_empty() {
            String::new()
        } else {
            format!("（{}）", item.color)
        };
        let remark = if item.remark.is_empty() {
            String::new()
        } else {
            format!("｜{}", item.remark)
        };
        lines.push(format!(
            "{}｜{}{}｜¥{}{}",
            item.id,
            item.repair_item,
            color,
            money(item.price),
            remark
        ));
    }
    if rows.len() > LIMIT {
        lines.push(format!("……还有 {} 条", rows.len() - LIMIT));
    }
    format!("{}\n", lines.join("\n"))
}

// ===========================================================================
// agent 工具入口
// ===========================================================================

/// 执行一次 agent 工具调用：`quote` / `find` / `set_price` / `add_item` / `update_item` /
/// `delete_item` / `rename_model` / `delete_model`。
///
/// `args` 形如 `{action:"quote", text?}`、`{action:"find", query?}`、
/// `{action:"set_price", query?/id?, price}`、`{action:"add_item", model, item, color?, remark?, category?, price}`、
/// `{action:"update_item", id?/query?, new_name?, color?, remark?, price?}`、
/// `{action:"delete_item", id?/query?}`、`{action:"rename_model", model, new_name}`、
/// `{action:"delete_model", model}`。
///
/// # 返回约定
///
/// * 参数结构不合法（非对象、未知字段、字段类型错、价格缺失/非法、`set_price`/`update_item`/`delete_item`
///   既无 query 也无 id、`add_item` 缺 model/item、`rename_model` 缺 model/new_name、`delete_model`
///   缺 model、`update_item` 没有提供任何要修改的字段、未知 action）→ `Err(中文原因)`。
/// * `quote`：恒 `Ok`。`text` 去空白后非空时用 `text` 报价，并把**原始 `text`** 写入
///   `*work_list`，`work_list_changed = true`（即使内容与原来相同）；否则用当前 `work_list`，
///   `work_list_changed = false`。`changed` 恒为 `false`（价目库不变）。`message` 与
///   [`quote_markdown`] 一致；存在待确认行时末尾追加一段给模型的核对提示（先用 `find`
///   查目录、改写后重新 `quote`，仍不确定再问用户）。`activity`：`报价 · 已确认 N 条` /
///   `报价 · N 条待确认` / `报价 · 已确认 N 条，M 条待确认` / `报价 · 清单为空`。
/// * `find`：恒 `Ok`（`query` 缺省或空白时列出全部型号）。`activity`：`查价 · <query>` 或
///   `查价 · 全部型号`。
/// * `set_price`：唯一匹配且价格变化 → `Ok(changed = true)`，`message` 以 `已改价：` 开头，
///   `activity` 形如 `改价 · GT6/46 更换中框组件 ¥100 → ¥80`；本来同价 → `Ok(changed = false)`，
///   `message` 以 `未修改：` 开头且含 `本来就是 ¥N`；找不到 id / 无匹配 / 不唯一 / 颜色不适用 →
///   `Ok(changed = false)`，`message` 以 `未修改：` 开头，`activity` 为 `改价 · 未修改（目标）`。
///   非法价格 → `Err`。
/// * `add_item`：成功 → `Ok(changed = true)`，`message` 以 `已新增：` 开头，`activity` 为
///   `新增报价 · <型号> <项目> ¥<价格>`；重复、型号不唯一、新型号缺 category → `Ok(changed = false)`，
///   `message` 以 `未新增：` 开头，`activity` 为 `新增报价 · 未新增（<model>）`；缺字段/非法价格 →
///   `Err`。
/// * `update_item`：`id` 或 `query` 定位一条，`new_name` / `color` / `remark` / `price` 只修改传入的
///   字段（`color`/`remark` 传空串表示清空；`new_name` 传空串 → `Err`）。有变化且通过校验 →
///   `Ok(changed = true)`，`message` 为 `已修改：<改前> → <改后>。`；没变化、找不到/不唯一、与同型号
///   另一条同项目同颜色冲突 → `Ok(changed = false)`，`message` 以 `未修改：` 开头，`activity` 为
///   `修改报价 · 未修改（…）`。成功时 `activity` 为 `修改报价 · <型号> <项目>`（改名时为
///   `修改报价 · <型号> <旧名> → <新名>`）。
/// * `delete_item`：`id` 或 `query` 定位并删除单条；删掉型号最后一条时型号一并移除。成功 →
///   `Ok(changed = true)`，`message` 以 `已删除：` 开头并注明型号剩余条数或已一并移除，且说明工作
///   清单未改动；找不到/不唯一 → `Ok(changed = false)`，`message` 以 `未删除：` 开头。
/// * `rename_model`：`model`（id/名称/别名）定位型号，`new_name` 为新名称。成功且名称变化 →
///   `Ok(changed = true)`，`message` 为 `已改型号名：「旧」→「新」（N 条报价保持不变）。`，`activity`
///   为 `改型号 · 旧 → 新`；名称本来就相同或找不到/不唯一 → `Ok(changed = false)`，`message` 以
///   `未修改：` 开头；空名/重名/只含符号 → `Err`。
/// * `delete_model`：`model` 定位并删除整个型号及其全部维修项目。成功 → `Ok(changed = true)`，
///   `message` 以 `已删除型号：` 开头并注明移除条数、剩余型号数与工作清单未改动；找不到/不唯一 →
///   `Ok(changed = false)`，`message` 以 `未删除：` 开头。
///
/// 所有分支都不会破坏价目库：`Err` 与未修改/拒绝路径不写入；成功路径先完成全部校验再写入。
pub fn apply_action(
    book: &mut QuoteBook,
    work_list: &mut String,
    args: &Value,
) -> Result<ActionOutcome, String> {
    let obj = args.as_object().ok_or_else(|| "参数必须是对象。".to_string())?;
    for key in obj.keys() {
        if !ALLOWED_FIELDS.contains(&key.as_str()) {
            return Err(format!("未知参数：{key}"));
        }
    }
    let action = match obj.get("action").and_then(Value::as_str) {
        Some(a)
            if matches!(
                a,
                "quote"
                    | "find"
                    | "set_price"
                    | "add_item"
                    | "update_item"
                    | "delete_item"
                    | "rename_model"
                    | "delete_model"
            ) =>
        {
            a
        }
        _ => return Err(ACTION_ERROR.to_string()),
    };
    for field in STRING_FIELDS {
        if let Some(value) = obj.get(*field) {
            if !value.is_string() {
                return Err(format!("{field} 必须是字符串。"));
            }
        }
    }
    if let Some(value) = obj.get("price") {
        let finite_number = matches!(value, Value::Number(n) if n.as_f64().map(f64::is_finite).unwrap_or(false));
        if !finite_number {
            return Err(PRICE_ERROR.to_string());
        }
    }

    let get_str = |field: &str| -> String {
        obj.get(field)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let require_price = || -> Result<f64, String> {
        match obj.get("price") {
            Some(Value::Number(n)) => match n.as_f64() {
                Some(value) if value.is_finite() => Ok(value),
                _ => Err(PRICE_ERROR.to_string()),
            },
            _ => Err(PRICE_ERROR.to_string()),
        }
    };

    match action {
        "quote" => {
            let text_arg = obj.get("text").and_then(Value::as_str).map(str::to_string);
            let mut work_list_changed = false;
            let effective: String = match text_arg {
                Some(text) if !text.trim().is_empty() => {
                    *work_list = text.clone();
                    work_list_changed = true;
                    text
                }
                _ => work_list.clone(),
            };
            let result = quote_result(book, &effective);
            let confirmed = result.confirmed.len();
            let pending = result.pending.len();
            let activity = if confirmed == 0 && pending == 0 {
                "报价 · 清单为空".to_string()
            } else if pending == 0 {
                format!("报价 · 已确认 {confirmed} 条")
            } else if confirmed == 0 {
                format!("报价 · {pending} 条待确认")
            } else {
                format!("报价 · 已确认 {confirmed} 条，{pending} 条待确认")
            };
            // 给模型的核对提示只出现在工具结果里，不进入 quote_result/右侧报价单。
            let mut message = result.markdown;
            if pending > 0 {
                message.push_str(
                    "\n提示：对「待确认」行逐条用 find 查该型号目录（query 写型号，或型号+该行项目词）；能确定对应目录项的，把该行改成目录里的正式项目后重新 quote（text 传修改后的完整清单）；仍不确定再列具体候选问用户。\n",
                );
            }
            Ok(ActionOutcome {
                message,
                changed: false,
                work_list_changed,
                activity,
            })
        }
        "find" => {
            let query = get_str("query");
            let message = find_markdown(book, &query);
            let trimmed = query.trim();
            let activity = if trimmed.is_empty() {
                "查价 · 全部型号".to_string()
            } else {
                format!("查价 · {trimmed}")
            };
            Ok(ActionOutcome {
                message,
                changed: false,
                work_list_changed: false,
                activity,
            })
        }
        "set_price" => {
            let price = require_price()?;
            let id = get_str("id");
            let query = get_str("query");
            let id_opt = if id.trim().is_empty() {
                None
            } else {
                Some(id.as_str())
            };
            let query_opt = if query.trim().is_empty() {
                None
            } else {
                Some(query.as_str())
            };
            match set_price_internal(book, id_opt, query_opt, price)? {
                PriceAttempt::Edit(edit) => Ok(ActionOutcome {
                    message: edit.message,
                    changed: edit.changed,
                    work_list_changed: false,
                    activity: edit.activity,
                }),
                PriceAttempt::Reject { message, target } => Ok(ActionOutcome {
                    message,
                    changed: false,
                    work_list_changed: false,
                    activity: format!("改价 · 未修改（{target}）"),
                }),
            }
        }
        "add_item" => {
            let price = require_price()?;
            let input = AddItemInput {
                model: get_str("model"),
                item: get_str("item"),
                color: get_str("color"),
                remark: get_str("remark"),
                category: get_str("category"),
                price,
            };
            let model_for_activity = input.model.trim().to_string();
            match add_item_internal(book, input)? {
                AddInternalOutcome::Added { outcome, message } => {
                    let activity = format!(
                        "新增报价 · {} {} ¥{}",
                        outcome.model_name,
                        outcome.item.repair_item,
                        money(outcome.item.price)
                    );
                    Ok(ActionOutcome {
                        message,
                        changed: true,
                        work_list_changed: false,
                        activity,
                    })
                }
                AddInternalOutcome::Rejected { message } => Ok(ActionOutcome {
                    message,
                    changed: false,
                    work_list_changed: false,
                    activity: format!("新增报价 · 未新增（{model_for_activity}）"),
                }),
            }
        }
        "update_item" => {
            let id = get_str("id");
            let query = get_str("query");
            let new_name = obj.get("new_name").and_then(Value::as_str);
            let color_arg = obj.get("color").and_then(Value::as_str);
            let remark_arg = obj.get("remark").and_then(Value::as_str);
            let has_price = obj.contains_key("price");
            if new_name.is_none() && color_arg.is_none() && remark_arg.is_none() && !has_price {
                return Err(
                    "update_item 需要至少提供 new_name、color、remark 或 price 之一。".to_string(),
                );
            }
            let price_arg = if has_price {
                Some(validate_price(require_price()?)?)
            } else {
                None
            };
            let label = target_label(&id, &query);
            let (mi, ii) = match locate_item_row(book, &id, &query, "update_item")? {
                RowTarget::Found(mi, ii) => (mi, ii),
                RowTarget::Missing(reason) => {
                    return Ok(ActionOutcome {
                        message: format!("未修改：{reason}"),
                        changed: false,
                        work_list_changed: false,
                        activity: format!("修改报价 · 未修改（{label}）"),
                    });
                }
            };
            let before = candidate_text(book, mi, ii);
            let current = book.models[mi].items[ii].clone();
            let repair = match new_name {
                Some(raw) => {
                    let trimmed = raw.trim();
                    if trimmed.is_empty() {
                        return Err("维修项目不能为空。".to_string());
                    }
                    trimmed.to_string()
                }
                None => current.repair_item.clone(),
            };
            let color = color_arg
                .map(|value| value.trim().to_string())
                .unwrap_or_else(|| current.color.clone());
            let remark = remark_arg
                .map(|value| value.trim().to_string())
                .unwrap_or_else(|| current.remark.clone());
            let price = price_arg.unwrap_or(current.price);
            let price_changed = price_arg.is_some() && round2(price) != round2(current.price);
            if repair == current.repair_item
                && color == current.color
                && remark == current.remark
                && !price_changed
            {
                return Ok(ActionOutcome {
                    message: format!("未修改：{before}（内容没有变化）。"),
                    changed: false,
                    work_list_changed: false,
                    activity: format!("修改报价 · 未修改（{}）", current.id),
                });
            }
            let item_id = current.id.clone();
            let old_repair = current.repair_item.clone();
            match book.update_item(&item_id, &repair, &color, &remark, price) {
                Ok(row) => {
                    let after = row_summary(&row);
                    let activity = if row.repair_item != old_repair {
                        format!(
                            "修改报价 · {} {} → {}",
                            row.model_name, old_repair, row.repair_item
                        )
                    } else {
                        format!("修改报价 · {} {}", row.model_name, row.repair_item)
                    };
                    Ok(ActionOutcome {
                        message: format!("已修改：{before} → {after}。"),
                        changed: true,
                        work_list_changed: false,
                        activity,
                    })
                }
                Err(error) => Ok(ActionOutcome {
                    message: format!("未修改：{error}"),
                    changed: false,
                    work_list_changed: false,
                    activity: format!("修改报价 · 未修改（{item_id}）"),
                }),
            }
        }
        "delete_item" => {
            let id = get_str("id");
            let query = get_str("query");
            let (mi, ii) = match locate_item_row(book, &id, &query, "delete_item")? {
                RowTarget::Found(mi, ii) => (mi, ii),
                RowTarget::Missing(reason) => {
                    return Ok(ActionOutcome {
                        message: format!("未删除：{reason}"),
                        changed: false,
                        work_list_changed: false,
                        activity: format!("删除报价 · 未删除（{}）", target_label(&id, &query)),
                    });
                }
            };
            let before = candidate_text(book, mi, ii);
            let item_id = book.models[mi].items[ii].id.clone();
            let model_name = book.models[mi].name.clone();
            let repair_item = book.models[mi].items[ii].repair_item.clone();
            let item_count = book.models[mi].items.len();
            let outcome = book.delete_item(&item_id)?;
            let extra = if outcome.removed_model {
                format!(
                    "「{}」已没有其他报价，型号一并移除。",
                    outcome.row.model_name
                )
            } else {
                format!(
                    "「{}」还剩 {} 条报价。",
                    outcome.row.model_name,
                    item_count.saturating_sub(1)
                )
            };
            Ok(ActionOutcome {
                message: format!("已删除：{before}。{extra}工作清单未改动。"),
                changed: true,
                work_list_changed: false,
                activity: format!("删除报价 · {model_name} {repair_item}"),
            })
        }
        "rename_model" => {
            let model_ref = get_str("model");
            let new_name = get_str("new_name");
            if model_ref.trim().is_empty() {
                return Err("rename_model 需要 model（型号名或型号 id）。".to_string());
            }
            if new_name.trim().is_empty() {
                return Err("rename_model 需要 new_name（新型号名称）。".to_string());
            }
            let mi = match resolve_model_ref(book, &model_ref) {
                Ok(mi) => mi,
                Err(reason) => {
                    return Ok(ActionOutcome {
                        message: format!("未修改：{reason}"),
                        changed: false,
                        work_list_changed: false,
                        activity: format!("改型号 · 未修改（{}）", model_ref.trim()),
                    });
                }
            };
            let model_id = book.models[mi].id.clone();
            let outcome = book.rename_model(&model_id, &new_name)?;
            if outcome.old_name == outcome.new_name {
                return Ok(ActionOutcome {
                    message: format!("未修改：型号名本来就是「{}」。", outcome.old_name),
                    changed: false,
                    work_list_changed: false,
                    activity: format!("改型号 · 未修改（{}）", outcome.old_name),
                });
            }
            let activity = format!("改型号 · {} → {}", outcome.old_name, outcome.new_name);
            Ok(ActionOutcome {
                message: format!(
                    "已改型号名：「{}」→「{}」（{} 条报价保持不变）。",
                    outcome.old_name, outcome.new_name, outcome.item_count
                ),
                changed: true,
                work_list_changed: false,
                activity,
            })
        }
        "delete_model" => {
            let model_ref = get_str("model");
            if model_ref.trim().is_empty() {
                return Err("delete_model 需要 model（型号名或型号 id）。".to_string());
            }
            let mi = match resolve_model_ref(book, &model_ref) {
                Ok(mi) => mi,
                Err(reason) => {
                    return Ok(ActionOutcome {
                        message: format!("未删除：{reason}"),
                        changed: false,
                        work_list_changed: false,
                        activity: format!("删除型号 · 未删除（{}）", model_ref.trim()),
                    });
                }
            };
            let model_id = book.models[mi].id.clone();
            let outcome = book.delete_model(&model_id)?;
            let removed = outcome.removed_items;
            let name = outcome.model.name.clone();
            Ok(ActionOutcome {
                message: format!(
                    "已删除型号：{}（{} 条报价全部移除）。价目表剩余 {} 个型号；工作清单未改动，引用该型号的行会在下次核价时变为待确认。",
                    name, removed, outcome.remaining_models
                ),
                changed: true,
                work_list_changed: false,
                activity: format!("删除型号 · {name}（{removed} 条）"),
            })
        }
        _ => Err(ACTION_ERROR.to_string()),
    }
}

// ===========================================================================
// 内部实现：行/型号索引、别名与评分
// ===========================================================================

/// 把型号与条目组装成 [`BookRow`]。
fn book_row(model: &Model, item: &Item) -> BookRow {
    BookRow {
        model_id: model.id.clone(),
        model_name: model.name.clone(),
        category: model.category.clone(),
        item_id: item.id.clone(),
        repair_item: item.repair_item.clone(),
        color: item.color.clone(),
        price: item.price,
        remark: item.remark.clone(),
    }
}

/// 按条目 id 查 `(model_idx, item_idx)`；id 会 trim。
fn find_item_by_id(book: &QuoteBook, wanted: &str) -> Option<(usize, usize)> {
    let wanted = wanted.trim();
    if wanted.is_empty() {
        return None;
    }
    for (mi, model) in book.models.iter().enumerate() {
        for (ii, item) in model.items.iter().enumerate() {
            if item.id == wanted {
                return Some((mi, ii));
            }
        }
    }
    None
}

/// 解析型号引用（型号 id、库内型号名、别名或紧凑写法）；找不到/不唯一返回中文原因。
/// 与 `add_item` 的已有型号解析规则一致。
fn resolve_model_ref(book: &QuoteBook, raw: &str) -> Result<usize, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("缺少型号（model，型号名或型号 id）。".to_string());
    }
    if let Some(mi) = book.models.iter().position(|model| model.id == raw) {
        return Ok(mi);
    }
    let tokens: Vec<String> = raw.split_whitespace().map(str::to_string).collect();
    let detected = detect_model_from_tokens(book, &tokens);
    if !detected.ambiguous.is_empty() {
        return Err(format!(
            "型号不唯一：{}；请写完整型号。",
            model_names(book, &detected.ambiguous).join("、")
        ));
    }
    if let Some(mi) = detected.model {
        return Ok(mi);
    }
    let compact = detect_model_from_compact(book, &norm(raw));
    if !compact.ambiguous.is_empty() {
        return Err(format!(
            "型号不唯一：{}；请写完整型号。",
            model_names(book, &compact.ambiguous).join("、")
        ));
    }
    if let Some(mi) = compact.model {
        return Ok(mi);
    }
    let suggestions = model_name_suggestions(book, raw);
    let hint = if suggestions.is_empty() {
        String::new()
    } else {
        format!("；相近型号：{}", suggestions.join("、"))
    };
    Err(format!("找不到型号「{raw}」{hint}。"))
}

/// 单条报价目标的定位结果。
enum RowTarget {
    Found(usize, usize),
    /// 找不到/无匹配/不唯一/颜色不适用；内容是给「未修改：」「未删除：」用的原因。
    Missing(String),
}

/// 按 `id` 优先、否则 `query`（可直接写条目 id，或「型号+颜色+项目」）定位唯一一条报价。
///
/// * 两者都为空 → `Err("<action> 需要 query 或 id。")`。
/// * 找不到/无匹配/不唯一/颜色不适用 → `Ok(RowTarget::Missing(原因))`，原因不带前缀。
fn locate_item_row(
    book: &QuoteBook,
    id: &str,
    query: &str,
    action: &str,
) -> Result<RowTarget, String> {
    let id_trim = id.trim();
    let query_trim = query.trim();
    if !id_trim.is_empty() {
        return Ok(match find_item_by_id(book, id_trim) {
            Some((mi, ii)) => RowTarget::Found(mi, ii),
            None => RowTarget::Missing(format!("找不到条目 id「{id_trim}」。")),
        });
    }
    if query_trim.is_empty() {
        return Err(format!("{action} 需要 query 或 id。"));
    }
    // 与 JS 一致：query 也可以直接写条目 id。
    match find_item_by_id(book, query_trim) {
        Some((mi, ii)) => Ok(RowTarget::Found(mi, ii)),
        None => match recommended_rows(book, query_trim) {
            Ok((mi, ii)) => Ok(RowTarget::Found(mi, ii)),
            Err(error) => Ok(RowTarget::Missing(error)),
        },
    }
}

/// 未修改/未删除活动记录里的目标描述：优先 id，其次 query。
fn target_label(id: &str, query: &str) -> String {
    let id = id.trim();
    if !id.is_empty() {
        return id.to_string();
    }
    let query = query.trim();
    if !query.is_empty() {
        return query.to_string();
    }
    "未指定目标".to_string()
}

/// 单条报价摘要：`型号 条目id 项目（颜色） ¥价格｜备注`（与 `candidate_text` 同形）。
fn row_summary(row: &BookRow) -> String {
    let color = if row.color.is_empty() {
        String::new()
    } else {
        format!("（{}）", row.color)
    };
    let remark = if row.remark.is_empty() {
        String::new()
    } else {
        format!("｜{}", row.remark)
    };
    format!(
        "{} {} {}{} ¥{}{}",
        row.model_name,
        row.item_id,
        row.repair_item,
        color,
        money(row.price),
        remark
    )
}

fn all_row_indices(book: &QuoteBook) -> Vec<(usize, usize)> {
    let mut rows = Vec::new();
    for (mi, model) in book.models.iter().enumerate() {
        for ii in 0..model.items.len() {
            rows.push((mi, ii));
        }
    }
    rows
}

fn model_names(book: &QuoteBook, indices: &[usize]) -> Vec<String> {
    indices.iter().map(|&i| book.models[i].name.clone()).collect()
}

/// 按型号 id 去重（保留首次出现的顺序），等价于 JS `uniqueModels` 的常见用法。
fn unique_model_indices(book: &QuoteBook, indices: impl IntoIterator<Item = usize>) -> Vec<usize> {
    let mut out: Vec<usize> = Vec::new();
    for idx in indices {
        if !out
            .iter()
            .any(|&existing| book.models[existing].id == book.models[idx].id)
        {
            out.push(idx);
        }
    }
    out
}

/// 型号名（norm 后）与别名（norm 后）→ 型号下标的候选表。真实型号名在前，手写别名其次，
/// 最后是按业务口径从型号名派生的口语别名（男款/女款/43 陶瓷款）。
fn model_alias_entries(book: &QuoteBook) -> Vec<(String, usize)> {
    let mut out: Vec<(String, usize)> = Vec::new();
    let mut by_norm: HashMap<String, usize> = HashMap::new();
    for (idx, model) in book.models.iter().enumerate() {
        let key = norm(&model.name);
        by_norm.insert(key.clone(), idx);
        out.push((key, idx));
    }
    for (alias, real_name) in MODEL_ALIASES {
        if let Some(&idx) = by_norm.get(&norm(real_name)) {
            out.push((norm(alias), idx));
        }
    }
    for (alias, idx) in derived_model_aliases(book) {
        if !out.iter().any(|(key, mi)| *key == alias && *mi == idx) {
            out.push((alias, idx));
        }
    }
    out
}

/// 按业务口径从型号名派生口语别名（跟着目录数据走，不用逐个手写）：
/// * 型号名以 `/46` 结尾 → 基名 + `男款`（如 `gt6男款` → GT6/46、`watch5男款` → watch5/46）；
/// * 型号名以 `/41` 结尾 → 基名 + `女款`（如 `gt6女款` → GT6/41）；
/// * 型号名含「陶瓷」（如 GT5Pro陶瓷款）→ 基名 + `43` / `43陶瓷` / `43陶瓷款` /
///   `43陶瓷女款` / `陶瓷女款` / `陶瓷43` 等写法都指向它（43 只出现在陶瓷款里，陶瓷款也是女款）。
fn derived_model_aliases(book: &QuoteBook) -> Vec<(String, usize)> {
    let mut out: Vec<(String, usize)> = Vec::new();
    let mut push = |alias: String, idx: usize| {
        if !alias.is_empty() && !out.iter().any(|(existing, m)| *m == idx && *existing == alias) {
            out.push((alias, idx));
        }
    };
    for (idx, model) in book.models.iter().enumerate() {
        if let Some(base) = model.name.strip_suffix("/46") {
            push(format!("{}男款", norm(base)), idx);
        } else if let Some(base) = model.name.strip_suffix("/41") {
            push(format!("{}女款", norm(base)), idx);
        }
        if let Some(pos) = model.name.find("陶瓷") {
            let base = norm(&model.name[..pos]);
            if !base.is_empty() {
                for suffix in [
                    "陶瓷女款",
                    "43",
                    "43陶瓷",
                    "43陶瓷款",
                    "43陶瓷女款",
                    "陶瓷43",
                    "陶瓷43款",
                ] {
                    push(format!("{base}{suffix}"), idx);
                }
            }
        }
    }
    out
}

/// 口语里的款式词（男款/女款）只描述型号，不是维修项目。
fn is_gender_marker(token: &str) -> bool {
    matches!(norm(token).as_str(), "男款" | "女款")
}

#[derive(Debug)]
struct TokenDetection {
    model: Option<usize>,
    ambiguous: Vec<usize>,
    rest_tokens: Vec<String>,
}

/// 按 token 序列识别型号：最多连续 5 个 token 的 `norm` 拼接匹配型号名/别名。
/// 取得分（匹配键字符数）最长的命中；同长命中若指向多个型号则判为不唯一。
fn detect_model_from_tokens(book: &QuoteBook, tokens: &[String]) -> TokenDetection {
    let entries = model_alias_entries(book);
    let mut alias_map: HashMap<String, usize> = HashMap::new();
    for (key, idx) in &entries {
        if key.is_empty() {
            continue;
        }
        match alias_map.get(key) {
            // 同一 key 已指向别的型号 id：保留先出现的（与 JS 一致）。
            Some(&old) if book.models[old].id != book.models[*idx].id => continue,
            _ => {
                alias_map.insert(key.clone(), *idx);
            }
        }
    }

    struct Hit {
        i: usize,
        j: usize,
        key: String,
        model_idx: usize,
    }
    let mut hits: Vec<Hit> = Vec::new();
    for i in 0..tokens.len() {
        let mut acc = String::new();
        let end = (i + 5).min(tokens.len());
        for j in i..end {
            acc.push_str(&norm(&tokens[j]));
            if acc.is_empty() {
                continue;
            }
            if let Some(&mi) = alias_map.get(&acc) {
                hits.push(Hit {
                    i,
                    j,
                    key: acc.clone(),
                    model_idx: mi,
                });
            }
        }
        // 口语里会在型号后带表径：`GT5Pro/46` → 基名 `GT5Pro`。
        if let Some((key, mi)) = size_suffix_model_hit(&alias_map, &tokens[i]) {
            hits.push(Hit {
                i,
                j: i,
                key,
                model_idx: mi,
            });
        }
    }
    if hits.is_empty() {
        return TokenDetection {
            model: None,
            ambiguous: Vec::new(),
            rest_tokens: tokens.to_vec(),
        };
    }
    // 最长匹配优先；同长取更靠前的起始 token；稳定排序保留更早的结束 token。
    hits.sort_by(|a, b| {
        b.key
            .chars()
            .count()
            .cmp(&a.key.chars().count())
            .then(a.i.cmp(&b.i))
    });
    let best_len = hits[0].key.chars().count();
    let top: Vec<&Hit> = hits.iter().filter(|h| h.key.chars().count() == best_len).collect();
    let models = unique_model_indices(book, top.iter().map(|h| h.model_idx));
    if models.len() != 1 {
        return TokenDetection {
            model: None,
            ambiguous: models,
            rest_tokens: tokens.to_vec(),
        };
    }
    let best = top[0];
    let mut rest: Vec<String> = Vec::with_capacity(tokens.len() - (best.j - best.i));
    rest.extend(tokens[..best.i].iter().cloned());
    rest.extend(tokens[best.j + 1..].iter().cloned());
    // 「GT6/46 男款 更换外屏」里的款式词不是维修项目。
    rest.retain(|token| !is_gender_marker(token));
    TokenDetection {
        model: Some(best.model_idx),
        ambiguous: Vec::new(),
        rest_tokens: rest,
    }
}

/// 型号 token 带表径后缀时的兜底：`GT5Pro/46`（norm 为 `gt5pro46`）匹配不到
/// 完整型号名时，取 `/` 前的基名再查一次；后缀必须是 1–2 位数字。
fn size_suffix_model_hit(
    alias_map: &HashMap<String, usize>,
    token: &str,
) -> Option<(String, usize)> {
    let folded = fold_width(token);
    let (base, size) = folded.rsplit_once('/')?;
    if size.is_empty() || size.len() > 2 || !size.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let key = norm(base);
    if key.is_empty() {
        return None;
    }
    alias_map.get(&key).map(|&mi| (key, mi))
}

#[derive(Debug)]
struct CompactDetection {
    model: Option<usize>,
    matched_key: Option<String>,
    ambiguous: Vec<usize>,
}

/// 无空格/标点粘连时的兜底：在归一化整串中查找型号名/别名。
/// 最长键优先；若存在互不包含的同长或其它型号命中，则判为不唯一。
fn detect_model_from_compact(book: &QuoteBook, compact: &str) -> CompactDetection {
    let entries = model_alias_entries(book);
    let mut hits: Vec<(String, usize)> = entries
        .into_iter()
        .filter(|(key, _)| !key.is_empty() && compact.contains(key.as_str()))
        .collect();
    if hits.is_empty() {
        return CompactDetection {
            model: None,
            matched_key: None,
            ambiguous: Vec::new(),
        };
    }
    hits.sort_by(|a, b| b.0.chars().count().cmp(&a.0.chars().count()));
    let best_len = hits[0].0.chars().count();
    let top_models = unique_model_indices(
        book,
        hits.iter()
            .filter(|(key, _)| key.chars().count() == best_len)
            .map(|(_, mi)| *mi),
    );
    if top_models.len() > 1 {
        return CompactDetection {
            model: None,
            matched_key: None,
            ambiguous: top_models,
        };
    }
    let primary_model_idx = top_models[0];
    let Some(primary) = hits.iter().find(|(key, mi)| {
        book.models[*mi].id == book.models[primary_model_idx].id
            && key.chars().count() == best_len
    }) else {
        return CompactDetection {
            model: None,
            matched_key: None,
            ambiguous: Vec::new(),
        };
    };
    let primary_key = primary.0.clone();
    let mut rivals: Vec<usize> = Vec::new();
    for (key, mi) in &hits {
        if book.models[*mi].id == book.models[primary_model_idx].id {
            continue;
        }
        // gt5pro 是 gt5pro陶瓷 的前缀：互为子串时不算竞争型号；
        // gt6 是一串无关型号的前缀，会留在 rivals 里保持歧义。
        if primary_key.contains(key.as_str()) || key.contains(primary_key.as_str()) {
            continue;
        }
        if !rivals
            .iter()
            .any(|&r| book.models[r].id == book.models[*mi].id)
        {
            rivals.push(*mi);
        }
    }
    if !rivals.is_empty() {
        let mut ambiguous = vec![primary_model_idx];
        for r in rivals {
            if !ambiguous
                .iter()
                .any(|&x| book.models[x].id == book.models[r].id)
            {
                ambiguous.push(r);
            }
        }
        return CompactDetection {
            model: None,
            matched_key: None,
            ambiguous,
        };
    }
    CompactDetection {
        model: Some(primary_model_idx),
        matched_key: Some(primary_key),
        ambiguous: Vec::new(),
    }
}

/// 从文本中取出第一个「像型号」的 ASCII 片段：`[a-z0-9]+(?:\/[a-z0-9]+)?`（大小写不敏感，
/// 全角先折叠），并整理成候选型号名前缀（如 `GT6/46`）。
fn first_model_like_token(text: &str) -> Option<String> {
    let folded = fold_width(text);
    let chars: Vec<char> = folded.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if !chars[i].is_ascii_alphanumeric() {
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len() && chars[i].is_ascii_alphanumeric() {
            i += 1;
        }
        // 可选 `/` + 至少一个 ASCII 字母数字。
        if i + 1 < chars.len() && chars[i] == '/' && chars[i + 1].is_ascii_alphanumeric() {
            i += 1;
            while i < chars.len() && chars[i].is_ascii_alphanumeric() {
                i += 1;
            }
        }
        return Some(chars[start..i].iter().collect());
    }
    None
}

/// 找不到型号时给相近型号提示：取 query 第一个像型号的片段做前缀匹配；
/// 带 `/` 时若整段无命中，退回用 `/` 前的基名匹配。最多 8 个，去重并保持候选表顺序。
fn model_name_suggestions(book: &QuoteBook, query: &str) -> Vec<String> {
    let Some(first) = first_model_like_token(query.trim()) else {
        return Vec::new();
    };
    let prefix = norm(&first);
    if prefix.is_empty() {
        return Vec::new();
    }
    let entries = model_alias_entries(book);
    let mut matches: Vec<usize> = entries
        .iter()
        .filter(|(key, _)| key.starts_with(&prefix))
        .map(|(_, mi)| *mi)
        .collect();
    if matches.is_empty() && first.contains('/') {
        let base = norm(first.split('/').next().unwrap_or(""));
        matches = entries
            .iter()
            .filter(|(key, _)| key.starts_with(&base))
            .map(|(_, mi)| *mi)
            .collect();
    }
    if matches.is_empty() && matches!(prefix.as_str(), "43" | "43mm") {
        // 业务口径：43 只出现在陶瓷款里；单独说「43 陶瓷」时提示陶瓷款候选。
        matches = book
            .models
            .iter()
            .enumerate()
            .filter(|(_, model)| model.name.contains("陶瓷"))
            .map(|(idx, _)| idx)
            .collect();
    }
    let mut names: Vec<String> = Vec::new();
    for mi in matches {
        let name = &book.models[mi].name;
        if !names.contains(name) {
            names.push(name.clone());
        }
        if names.len() >= 8 {
            break;
        }
    }
    names
}

/// 合法颜色词表：内置颜色词 + 规格/材质词 + 全库条目里出现过的 `color`；
/// norm 后去重并按字符数降序。
fn color_forms(book: &QuoteBook) -> Vec<String> {
    let mut forms: Vec<String> = Vec::new();
    let mut push = |word: &str| {
        let n = norm(word);
        if !n.is_empty() && !forms.contains(&n) {
            forms.push(n);
        }
    };
    for word in BASE_COLOR_WORDS {
        push(word);
    }
    for word in SPEC_WORDS {
        push(word);
    }
    for model in &book.models {
        for item in &model.items {
            if !item.color.is_empty() {
                push(&item.color);
            }
        }
    }
    // 稳定排序：同长度保持内置/首次出现的顺序（与 JS 一致）。
    forms.sort_by(|a, b| b.chars().count().cmp(&a.chars().count()));
    forms
}

fn is_pure_color(token: &str, forms: &[String]) -> bool {
    let n = norm(token);
    !n.is_empty() && forms.iter().any(|form| form == &n)
}

/// 颜色归一比较键：norm 后去掉「色」。`银色` → `银`，`黑色` → `黑`。
fn canon_color(value: &str) -> String {
    norm(value).replace('色', "")
}

fn same_color(a: &str, b: &str) -> bool {
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if a == b {
        return true;
    }
    a.contains(b) || b.contains(a)
}

/// 备注里出现的完整颜色词（canon 后），保持 `REMARK_COLOR_WORDS` 的遍历顺序并去重。
fn remark_colors(remark: &str) -> Vec<String> {
    let n = norm(remark);
    let mut found: Vec<String> = Vec::new();
    for word in REMARK_COLOR_WORDS {
        if n.contains(&norm(word)) {
            let color = canon_color(word);
            if !found.contains(&color) {
                found.push(color);
            }
        }
    }
    found
}

/// 用户颜色是否适用于该条目：
/// 条目有 `color` 时按 `same_color` 比较；否则看备注是否限定了颜色。
fn color_allowed(item: &Item, user_color: Option<&str>) -> bool {
    let Some(raw) = user_color else {
        return true;
    };
    if raw.is_empty() {
        return true;
    }
    let user = canon_color(raw);
    if !item.color.is_empty() {
        return same_color(&canon_color(&item.color), &user);
    }
    let restricted = remark_colors(&item.remark);
    restricted.is_empty()
        || restricted
            .iter()
            .any(|color| same_color(color.as_str(), user.as_str()))
}

/// 取出口语 token 的候选写法：原样；`换X` → `更换X`、`修X` → `维修X`；拆件类别名。
fn repair_variants(token: &str) -> Vec<String> {
    let n = norm(token);
    let mut out: Vec<String> = Vec::new();
    let mut push = |value: String| {
        if !value.is_empty() && !out.contains(&value) {
            out.push(value);
        }
    };
    push(n.clone());
    if let Some(rest) = n.strip_prefix('换') {
        if !n.starts_with("更换") {
            push(format!("更换{rest}"));
        }
    }
    if let Some(rest) = n.strip_prefix('修') {
        if !n.starts_with("维修") {
            push(format!("维修{rest}"));
        }
    }
    if n.contains("自备") {
        push(n.replace("自备", "自带"));
    }
    if matches!(n.as_str(), "拆配件" | "拆件" | "调换配件") {
        push(REPAIR_ALIAS_TARGET.to_string());
    }
    out
}

/// 去掉开头的「更换」或「维修」（只去一次）。
fn strip_repair_verb(value: &str) -> &str {
    if let Some(rest) = value.strip_prefix("更换") {
        rest
    } else if let Some(rest) = value.strip_prefix("维修") {
        rest
    } else {
        value
    }
}

/// 项目名同义词折叠：目录里叫「陶瓷表圈」，口语常写「陶瓷圈」。
fn fold_repair_words(value: &str) -> String {
    value.replace("表圈", "圈")
}

/// 去掉口语里的「自带配件」标记：`换中框自带配件` → `换中框`。
fn strip_self_parts_marker(value: &str) -> String {
    let mut out = value.to_string();
    for marker in ["自带配件", "自带件", "自带", "自备配件", "自备件", "自备"] {
        if let Some(pos) = out.find(marker) {
            out.replace_range(pos..pos + marker.len(), "");
        }
    }
    out
}

/// 去掉开头的「更换/维修/换/修」（只去一次）。
fn strip_any_repair_verb(value: &str) -> &str {
    let rest = strip_repair_verb(value);
    if let Some(rest) = rest.strip_prefix('换') {
        rest
    } else if let Some(rest) = rest.strip_prefix('修') {
        rest
    } else {
        rest
    }
}

/// 把项目写法切成可比较的核心词：去动词、去「自带」标记、同义词折叠，至少 2 字。
fn repair_core_variants(token: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for q in repair_variants(token) {
        let folded = fold_repair_words(&q);
        let core = if folded.contains("自带") {
            strip_any_repair_verb(&strip_self_parts_marker(&folded)).to_string()
        } else {
            strip_any_repair_verb(&folded).to_string()
        };
        if core.chars().count() >= 2 && !out.contains(&core) {
            out.push(core);
        }
    }
    out
}

/// 两个字符串的字符多重集是否完全相同（用来识别词序颠倒的写法）。
fn same_char_bag(a: &str, b: &str) -> bool {
    let mut left: Vec<char> = a.chars().collect();
    let mut right: Vec<char> = b.chars().collect();
    left.sort_unstable();
    right.sort_unstable();
    left == right
}

/// 口语项目 token 对库内项目名的评分（0 表示不匹配）：
/// 100 完全相同；95 去掉「更换/维修」后相同；92 字完全相同但词序相反
/// （`换外屏偏光` ↔ `更换偏光外屏`）；90 库内以该写法开头；
/// 85 带「自带」标记时核心词命中「自带…」条目（`换中框（自带配件）` ↔ `自带中框组件`）；
/// 80 去掉动词后包含且库内不是「自带…」。
/// 「自带」类条目只与带「自带」的写法相互匹配，避免把普通中框误配到自带中框。
fn repair_score(token: &str, item_norm: &str) -> i32 {
    let item_folded = fold_repair_words(item_norm);
    let item_norm = item_folded.as_str();
    let mut best: i32 = 0;
    for q in repair_variants(token) {
        let q = fold_repair_words(&q);
        let q_chars = q.chars().count();
        let q_own = q.contains("自带");
        if item_norm.starts_with("自带") && !q_own {
            continue;
        }
        if q_own && !item_norm.contains("自带") {
            continue;
        }
        if q == item_norm {
            best = best.max(100);
        }
        if q_chars >= 3 && item_norm.starts_with(&q) {
            best = best.max(90);
        }
        if q_chars >= 3 {
            let q_no_verb = strip_repair_verb(&q);
            let item_no_verb = strip_repair_verb(item_norm);
            if q_no_verb == item_no_verb {
                best = best.max(95);
            } else if q_no_verb.chars().count() >= 3
                && item_no_verb.contains(q_no_verb)
                && !item_no_verb.starts_with("自带")
            {
                best = best.max(80);
            } else if q_no_verb.chars().count() >= 3 && same_char_bag(q_no_verb, item_no_verb) {
                best = best.max(92);
            }
        }
        if q_own && item_norm.starts_with("自带") {
            let q_clean = strip_self_parts_marker(&q);
            let q_core = strip_repair_verb(&q_clean);
            let item_core = strip_repair_verb(item_norm.strip_prefix("自带").unwrap_or(item_norm));
            if q_core.chars().count() >= 2 && item_core.contains(q_core) {
                best = best.max(85);
            }
        }
    }
    best
}

/// 常规评分全部落空时的最后兜底：在型号内部按公共子串找对应条目。
/// 口语常把修饰语放在后面（`换后盖陶瓷` ↔ `更换陶瓷后圈`）；公共子串越长、
/// 在同一型号条目里越少见（独占的子串不扣分），得分越高。只在最高分唯一时
/// 被上层采用；并列时多个条目同分，仍会进入待确认。
fn fallback_repair_matches(
    book: &QuoteBook,
    rows: &[(usize, usize)],
    piece: &str,
) -> Vec<((usize, usize), i32)> {
    let q_cores = repair_core_variants(piece);
    if q_cores.is_empty() {
        return Vec::new();
    }
    let piece_norm = norm(piece);
    let q_own = piece_norm.contains("自带") || piece_norm.contains("自备");
    let mut cores: Vec<((usize, usize), String)> = Vec::new();
    for &(m, i) in rows {
        let item_folded = fold_repair_words(&norm(&book.models[m].items[i].repair_item));
        let item_own = item_folded.starts_with("自带");
        if item_own != q_own {
            continue;
        }
        let core = if item_own {
            strip_repair_verb(item_folded.strip_prefix("自带").unwrap_or(&item_folded)).to_string()
        } else {
            strip_repair_verb(&item_folded).to_string()
        };
        if !core.is_empty() {
            cores.push(((m, i), core));
        }
    }
    let mut out: Vec<((usize, usize), i32)> = Vec::new();
    for (row, core) in &cores {
        let mut best = 0i32;
        for q in &q_cores {
            let q_chars: Vec<char> = q.chars().collect();
            for start in 0..q_chars.len() {
                for end in (start + 2)..=q_chars.len() {
                    let sub: String = q_chars[start..end].iter().collect();
                    if !core.contains(sub.as_str()) {
                        continue;
                    }
                    let df = cores
                        .iter()
                        .filter(|(_, other)| other.contains(sub.as_str()))
                        .count()
                        .max(1) as i32;
                    let score = (sub.chars().count() as i32 * 100) / df;
                    best = best.max(score);
                }
            }
        }
        if best > 0 {
            out.push((*row, best));
        }
    }
    out
}

/// 按字符取二元组；长度 ≤ 1 时返回自身（空串返回空）。
fn bigrams(text: &str) -> Vec<String> {
    let s = norm(text);
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= 1 {
        return if chars.is_empty() {
            Vec::new()
        } else {
            vec![s]
        };
    }
    chars.windows(2).map(|w| w.iter().collect()).collect()
}

/// 二元组 Dice 相似度（多重集），范围 0..=1；任一为空返回 0。
fn dice_similarity(a: &str, b: &str) -> f64 {
    let aa = bigrams(a);
    let bb = bigrams(b);
    if aa.is_empty() || bb.is_empty() {
        return 0.0;
    }
    let mut counts: HashMap<String, usize> = HashMap::new();
    for part in &aa {
        *counts.entry(part.clone()).or_insert(0) += 1;
    }
    let mut shared = 0usize;
    for part in &bb {
        if let Some(count) = counts.get_mut(part) {
            if *count > 0 {
                shared += 1;
                *count -= 1;
            }
        }
    }
    (2 * shared) as f64 / (aa.len() + bb.len()) as f64
}

/// 相似度 ≥ 0.2 的相近项目，按相似度降序（稳定），最多 `limit` 个。
fn near_repairs(
    book: &QuoteBook,
    rows: &[(usize, usize)],
    token: &str,
    limit: usize,
) -> Vec<(usize, usize, f64)> {
    let mut scored: Vec<(usize, usize, f64)> = rows
        .iter()
        .map(|&(mi, ii)| {
            let similarity = dice_similarity(token, &book.models[mi].items[ii].repair_item);
            (mi, ii, similarity)
        })
        .filter(|(_, _, similarity)| *similarity >= 0.2)
        .collect();
    scored.sort_by(|a, b| b.2.partial_cmp(&a.2).unwrap_or(std::cmp::Ordering::Equal));
    scored.truncate(limit);
    scored
}

/// `型号 条目id 项目（颜色） ¥价格｜备注`
fn candidate_text(book: &QuoteBook, mi: usize, ii: usize) -> String {
    let model = &book.models[mi];
    let item = &model.items[ii];
    let color = if item.color.is_empty() {
        String::new()
    } else {
        format!("（{}）", item.color)
    };
    let remark = if item.remark.is_empty() {
        String::new()
    } else {
        format!("｜{}", item.remark)
    };
    format!(
        "{} {} {}{} ¥{}{}",
        model.name,
        item.id,
        item.repair_item,
        color,
        money(item.price),
        remark
    )
}

/// `项目（颜色） ¥价格（备注）`
fn candidate_text_brief(item: &Item) -> String {
    let color = if item.color.is_empty() {
        String::new()
    } else {
        format!("（{}）", item.color)
    };
    let remark = if item.remark.is_empty() {
        String::new()
    } else {
        format!("（{}）", item.remark)
    };
    format!("{}{} ¥{}{}", item.repair_item, color, money(item.price), remark)
}

// ===========================================================================
// 内部实现：清单行解析
// ===========================================================================

enum LineOutcome {
    Confirmed(ConfirmedLine),
    Pending(PendingLine),
}

/// 去掉行首的一个列表符号（`-`、`*`、`•`）及其后的空白；要求符号后至少有一个空白字符。
fn strip_bullet(line: &str) -> String {
    let mut chars = line.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    if matches!(first, '-' | '*' | '•') {
        let rest = chars.as_str();
        let trimmed = rest.trim_start();
        if trimmed.len() != rest.len() {
            return trimmed.to_string();
        }
    }
    line.to_string()
}

/// 校验一个「金额形状」的词（全角已折叠）：
/// `[¥￥]? 数字+(.数字+)? (元|块|块钱|钱)?`。`allow_qian` 决定是否接受单字 `钱`（改价 query 用）。
/// 返回数字部分（含小数点）的切片。
fn amount_parts(folded: &str, allow_qian: bool) -> Option<&str> {
    let s = folded
        .strip_prefix('¥')
        .or_else(|| folded.strip_prefix('￥'))
        .unwrap_or(folded);
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == 0 {
        return None;
    }
    if i < bytes.len() && bytes[i] == b'.' {
        let mut j = i + 1;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        if j == i + 1 {
            return None;
        }
        i = j;
    }
    let number = &s[..i];
    let rest = &s[i..];
    let suffix_ok = rest.is_empty()
        || rest == "元"
        || rest == "块"
        || rest == "块钱"
        || (allow_qian && rest == "钱");
    if suffix_ok {
        Some(number)
    } else {
        None
    }
}

/// 行尾显式金额：要求至少两个 token，最后一个必须是金额形状且数值有限、> 0。
/// 支持 `88`、`¥88`、`88.5`、`88元`、`88块`、`88块钱`（全角会先折叠）。
fn parse_trailing_amount(tokens: &[String]) -> Option<f64> {
    if tokens.len() < 2 {
        return None;
    }
    let last = fold_width(tokens.last()?);
    let number = amount_parts(&last, false)?;
    let price: f64 = number.parse().ok()?;
    if !price.is_finite() || price <= 0.0 {
        return None;
    }
    Some(price)
}

fn is_serial_token(token: &str) -> bool {
    token.len() == 4 && token.bytes().all(|b| b.is_ascii_digit())
}

/// 按 `+`（含全角 `＋`，全角折叠后都是 `+`）把项目片段拆开：
/// `换外屏+换陶瓷圈` → `换外屏`、`换陶瓷圈`。
fn split_repair_pieces(token: &str) -> Vec<String> {
    fold_width(token)
        .split('+')
        .map(str::trim)
        .filter(|piece| !piece.is_empty())
        .map(str::to_string)
        .collect()
}

/// 解析片段末尾的数量写法：`换外屏*7个`、`换外屏×7`、`换外屏x7`、`换外屏7只`。
/// 返回 `(项目片段, 数量)`；`*7个` 这种没有项目的纯数量标记返回 `("", 数量)`，
/// 由调用处挂到前一个项目上。数量必须是 1–999 的整数，否则不认。
fn split_trailing_quantity(piece: &str) -> Option<(String, u32)> {
    const UNITS: [char; 7] = ['个', '只', '台', '块', '件', '条', '套'];
    let folded = fold_width(piece);
    let chars: Vec<char> = folded.chars().collect();
    let n = chars.len();
    if n == 0 {
        return None;
    }
    let parse_tail = |tail: &str| -> Option<u32> {
        let tail = tail.trim();
        let tail = match tail.chars().last() {
            Some(last) if UNITS.contains(&last) => &tail[..tail.len() - last.len_utf8()],
            _ => tail,
        };
        let tail = tail.trim();
        if tail.is_empty() || tail.len() > 3 || !tail.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let qty: u32 = tail.parse().ok()?;
        if qty == 0 {
            None
        } else {
            Some(qty)
        }
    };
    // 1) 连接符写法：*7 / *7个 / ×7 / x7（× 不折叠，x/X 折叠后都按数量连接符看）
    let mut sep: Option<usize> = None;
    for (idx, ch) in chars.iter().enumerate() {
        if matches!(ch, '*' | '×' | 'x' | 'X') {
            sep = Some(idx);
        }
    }
    if let Some(idx) = sep {
        let tail: String = chars[idx + 1..].iter().collect();
        let qty = parse_tail(&tail)?;
        let base: String = chars[..idx].iter().collect();
        return Some((base.trim().to_string(), qty));
    }
    // 2) 无连接符写法：换外屏7个 / 换外屏7只 / 7个
    if UNITS.contains(&chars[n - 1]) {
        let mut start = n - 1;
        while start > 0 && chars[start - 1].is_ascii_digit() {
            start -= 1;
        }
        if start < n - 1 {
            let digits: String = chars[start..n - 1].iter().collect();
            if digits.len() <= 3 {
                if let Ok(qty) = digits.parse::<u32>() {
                    if qty > 0 {
                        let base: String = chars[..start].iter().collect();
                        return Some((base.trim().to_string(), qty));
                    }
                }
            }
        }
    }
    None
}

/// 解析一行清单。空行/注释行（`#` 开头）返回 `None`。
fn analyze_quote_line(book: &QuoteBook, raw_line: &str, line_no: usize) -> Option<LineOutcome> {
    let raw = raw_line.trim();
    let line = strip_bullet(raw);
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let mut tokens: Vec<String> = line.split_whitespace().map(|s| s.to_string()).collect();

    // 四位数字是序列号（后四位），不是金额，也不是客户编号。
    // 规则与 JS 相同：以 0 开头的四位数字即使位于行尾也算序列号；其它四位数字只有在
    // 后面还有「非金额词」时才算，否则留在 tokens 里按行尾金额处理。
    let mut serial: Option<String> = None;
    for i in 0..tokens.len() {
        let folded = fold_width(&tokens[i]);
        let token = folded
            .strip_prefix('#')
            .or_else(|| folded.strip_prefix('＃'))
            .unwrap_or(folded.as_str());
        if !is_serial_token(token) {
            continue;
        }
        let has_words_after = tokens[i + 1..]
            .iter()
            .any(|t| amount_parts(&fold_width(t), false).is_none());
        if has_words_after || token.starts_with('0') {
            serial = Some(token.to_string());
            tokens.remove(i);
            break;
        }
    }

    let fail = |reason: String, serial: &Option<String>| -> Option<LineOutcome> {
        Some(LineOutcome::Pending(PendingLine {
            line_no,
            raw: raw.to_string(),
            serial: serial.clone(),
            reason,
        }))
    };

    let given_amount = parse_trailing_amount(&tokens);
    if given_amount.is_some() {
        tokens.pop();
    }
    if tokens.is_empty() {
        return fail("缺少维修项目。".to_string(), &serial);
    }

    let detection = detect_model_from_tokens(book, &tokens);
    if !detection.ambiguous.is_empty() {
        return fail(
            format!(
                "型号不唯一：{}；请写完整型号。",
                model_names(book, &detection.ambiguous).join("、")
            ),
            &serial,
        );
    }
    let mut model_idx = detection.model;
    let mut rest: Vec<String> = detection.rest_tokens;
    let mut compact_color: Option<String> = None;

    if model_idx.is_none() {
        let compact = norm(&tokens.join(""));
        let fallback = detect_model_from_compact(book, &compact);
        if !fallback.ambiguous.is_empty() {
            return fail(
                format!(
                    "型号不唯一：{}；请写完整型号。",
                    model_names(book, &fallback.ambiguous).join("、")
                ),
                &serial,
            );
        }
        if let Some(mi) = fallback.model {
            model_idx = Some(mi);
            let matched_key = fallback.matched_key.clone().unwrap_or_default();
            let mut compact_rest = compact.replacen(&matched_key, "", 1);
            // 紧跟在型号后的表径数字（如 gt5pro46 里的 46）不是维修项目。
            let trimmed = compact_rest.trim_start_matches(|c: char| c.is_ascii_digit());
            if trimmed.len() != compact_rest.len() && !trimmed.is_empty() {
                compact_rest = trimmed.to_string();
            }
            for form in color_forms(book) {
                if form.chars().count() >= 2
                    && compact_rest.starts_with(&form)
                    && compact_rest.chars().count() > form.chars().count()
                {
                    compact_color = Some(form.clone());
                    compact_rest = compact_rest[form.len()..].to_string();
                    break;
                }
            }
            rest = vec![compact_rest];
        } else {
            let suggestions = model_name_suggestions(book, &line);
            let hint = if suggestions.is_empty() {
                String::new()
            } else {
                format!("；相近型号：{}", suggestions.join("、"))
            };
            return fail(format!("找不到这个型号{hint}。"), &serial);
        }
    }
    let Some(mi) = model_idx else {
        return fail("找不到这个型号。".to_string(), &serial);
    };
    let model_name = book.models[mi].name.clone();

    let forms = color_forms(book);
    let mut colors: Vec<String> = Vec::new();
    let mut repair_tokens: Vec<String> = Vec::new();
    if let Some(compact_color) = &compact_color {
        colors.push(compact_color.clone());
        repair_tokens = rest;
    } else {
        for token in rest {
            if is_pure_color(&token, &forms) {
                colors.push(token);
            } else {
                repair_tokens.push(token);
            }
        }
    }
    if colors.len() > 1 {
        let mut distinct: Vec<String> = Vec::new();
        for color in &colors {
            let key = canon_color(color);
            if !distinct.contains(&key) {
                distinct.push(key);
            }
        }
        if distinct.len() > 1 {
            return fail(
                format!("颜色写了多个（{}），无法确定按哪个颜色匹配。", colors.join("、")),
                &serial,
            );
        }
    }
    if repair_tokens.is_empty() {
        return fail("缺少维修项目。".to_string(), &serial);
    }
    // 一个 token 里可能写了多个项目（`换外屏+换陶瓷圈`）或数量（`换外屏*7个`）。
    let mut pieces: Vec<(String, u32)> = Vec::new();
    let mut pending_qty: u32 = 1;
    for token in &repair_tokens {
        for raw_piece in split_repair_pieces(token) {
            match split_trailing_quantity(&raw_piece) {
                Some((base, qty)) if base.is_empty() => {
                    if let Some(last) = pieces.last_mut() {
                        last.1 = last.1.saturating_mul(qty);
                    } else {
                        pending_qty = pending_qty.saturating_mul(qty);
                    }
                }
                Some((base, qty)) => {
                    pieces.push((base, qty.saturating_mul(pending_qty)));
                    pending_qty = 1;
                }
                None => {
                    pieces.push((raw_piece, pending_qty));
                    pending_qty = 1;
                }
            }
        }
    }
    if pieces.is_empty() {
        return fail("缺少维修项目。".to_string(), &serial);
    }
    let color_raw: Option<String> = colors.first().cloned();

    let rows: Vec<(usize, usize)> = (0..book.models[mi].items.len())
        .map(|ii| (mi, ii))
        .collect();
    let mut matched: Vec<((usize, usize), u32)> = Vec::new();
    for (token, qty) in &pieces {
        let mut scored: Vec<((usize, usize), i32)> = Vec::new();
        for &(m, i) in &rows {
            let score = repair_score(token, &norm(&book.models[m].items[i].repair_item));
            if score > 0 {
                scored.push(((m, i), score));
            }
        }
        if scored.is_empty() {
            scored = fallback_repair_matches(book, &rows, token);
        }
        if scored.is_empty() {
            let near = near_repairs(book, &rows, token, 3);
            let hint = if near.is_empty() {
                String::new()
            } else {
                format!(
                    "；相近：{}",
                    near.iter()
                        .map(|&(m, i, _)| candidate_text_brief(&book.models[m].items[i]))
                        .collect::<Vec<_>>()
                        .join("；")
                )
            };
            return fail(
                format!("{model_name} 没有匹配「{token}」的报价{hint}。"),
                &serial,
            );
        }
        let top_score = scored.iter().map(|(_, score)| *score).max().unwrap_or(0);
        let top: Vec<(usize, usize)> = scored
            .iter()
            .filter(|(_, score)| *score == top_score)
            .map(|(row, _)| *row)
            .collect();
        let allowed: Vec<(usize, usize)> = top
            .iter()
            .copied()
            .filter(|&(m, i)| color_allowed(&book.models[m].items[i], color_raw.as_deref()))
            .collect();
        if allowed.is_empty() {
            let list = top
                .iter()
                .map(|&(m, i)| candidate_text_brief(&book.models[m].items[i]))
                .collect::<Vec<_>>()
                .join("；");
            return fail(
                format!(
                    "「{token}」找到了报价，但颜色 {} 不适用：{list}。",
                    color_raw.clone().unwrap_or_default()
                ),
                &serial,
            );
        }
        if allowed.len() > 1 {
            let list = allowed
                .iter()
                .map(|&(m, i)| candidate_text_brief(&book.models[m].items[i]))
                .collect::<Vec<_>>()
                .join("；");
            return fail(
                format!("「{token}」有多个候选：{list}；请补颜色/规格。"),
                &serial,
            );
        }
        matched.push((allowed[0], *qty));
    }

    let items: Vec<LineItem> = matched
        .iter()
        .map(|&((m, i), qty)| {
            let item = &book.models[m].items[i];
            LineItem {
                id: item.id.clone(),
                name: item.repair_item.clone(),
                color: item.color.clone(),
                price: item.price,
                remark: item.remark.clone(),
                qty,
            }
        })
        .collect();
    let catalog_sum =
        round2(items.iter().map(|item| item.price * item.qty as f64).sum::<f64>());
    let amount = match given_amount {
        Some(value) => round2(value),
        None => catalog_sum,
    };
    let model = &book.models[mi];
    Some(LineOutcome::Confirmed(ConfirmedLine {
        line_no,
        raw: raw.to_string(),
        serial,
        model_id: model.id.clone(),
        model_name: model.name.clone(),
        display_name: customer_model_name(&model.name),
        color: color_raw,
        repair_text: repair_tokens.join(" "),
        items,
        amount,
        catalog_sum,
    }))
}

/// 按 `\r?\n` 切行（单独 `\r` 不切；行尾一个 `\r` 会被去掉）。
fn split_quote_lines(text: &str) -> Vec<&str> {
    text.split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect()
}

/// 解析整份清单并计算合计。返回 `(confirmed, pending, total)`。
fn collect_quote(book: &QuoteBook, text: &str) -> (Vec<ConfirmedLine>, Vec<PendingLine>, f64) {
    let mut confirmed: Vec<ConfirmedLine> = Vec::new();
    let mut pending: Vec<PendingLine> = Vec::new();
    for (idx, line) in split_quote_lines(text).into_iter().enumerate() {
        match analyze_quote_line(book, line, idx + 1) {
            Some(LineOutcome::Confirmed(row)) => confirmed.push(row),
            Some(LineOutcome::Pending(row)) => pending.push(row),
            None => {}
        }
    }
    let total = round2(confirmed.iter().map(|row| row.amount).sum::<f64>());
    (confirmed, pending, total)
}

// ===========================================================================
// 内部实现：客户版文案
// ===========================================================================

fn customer_model_name(model_name: &str) -> String {
    for (from, to) in CUSTOMER_MODEL_NAMES {
        if model_name == *from {
            return (*to).to_string();
        }
    }
    model_name.to_string()
}

/// 是否汉字（用于 `customerSentence` 里 `\p{Script=Han}$` 的判断）：覆盖常用汉字区、
/// 扩展 A/B 及兼容汉字，另加 `々`、`〇`。
fn is_han(c: char) -> bool {
    matches!(
        c as u32,
        0x3005
            | 0x3007
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0x20000..=0x2A6DF
            | 0x2A700..=0x2B73F
            | 0x2B740..=0x2B81F
            | 0x2B820..=0x2CEAF
            | 0x2CEB0..=0x2EBEF
            | 0x2F800..=0x2FA1F
    )
}

/// 客户版里的型号标签：对客型号名 + 有颜色时追加一个空格和颜色原文。
fn customer_label(row: &ConfirmedLine) -> String {
    match &row.color {
        Some(color) => format!("{} {}", row.display_name, color),
        None => row.display_name.clone(),
    }
}

/// 项目展示名：项目名 + 有颜色时追加 `（颜色）`。
fn item_display_name(item: &LineItem) -> String {
    if item.color.is_empty() {
        item.name.clone()
    } else {
        format!("{}（{}）", item.name, item.color)
    }
}

/// 多项目逐项列价时的单项文本：`更换外屏 ¥85`，数量大于 1 时追加 ` × 7`。
fn item_part_text(item: &LineItem) -> String {
    let qty = if item.qty > 1 {
        format!(" × {}", item.qty)
    } else {
        String::new()
    };
    format!("{} ¥{}{}", item_display_name(item), money(item.price), qty)
}

/// 店主改过价、只列项目名时的单项文本：数量大于 1 时追加 ` ×7`。
fn item_name_text(item: &LineItem) -> String {
    if item.qty > 1 {
        format!("{} ×{}", item_display_name(item), item.qty)
    } else {
        item_display_name(item)
    }
}

/// 单行（或同序列号组内单条）客户话术。规则与 JS `customerSentence` 一致：
/// 单项目用用户原话；多项目或带数量时逐项列价；店主改过价时只列项目与报价合计。
fn customer_sentence(row: &ConfirmedLine) -> String {
    let label = customer_label(row);
    let ends_han = label.chars().last().map(is_han).unwrap_or(false);
    // 没写颜色且标签不以汉字结尾时，在「手表」前补一个空格（如 `watch3 手表`、
    // `GT6/46 手表`）；写了颜色或标签以汉字结尾（如 `非凡大师一代手表`）则不补。
    let gap = if row.color.is_none() && !ends_han { " " } else { "" };
    let model_color = format!("{label}{gap}手表");
    if row.items.len() == 1 && row.items[0].qty <= 1 {
        return format!(
            "您好，您的 {model_color}{}，报价 ¥{}，合计 ¥{}。确认后为您安排。",
            row.repair_text,
            money(row.amount),
            money(row.amount)
        );
    }
    if row.amount == row.catalog_sum {
        let parts = row
            .items
            .iter()
            .map(item_part_text)
            .collect::<Vec<_>>()
            .join("、");
        format!(
            "您好，您的 {model_color}维修项目为{parts}，合计 ¥{}。确认后为您安排。",
            money(row.amount)
        )
    } else {
        let names = row
            .items
            .iter()
            .map(item_name_text)
            .collect::<Vec<_>>()
            .join("、");
        format!(
            "您好，您的 {model_color}维修项目：{names}，报价合计 ¥{}。确认后为您安排。",
            money(row.amount)
        )
    }
}

/// 同一序列号下多行清单的客户话术：逐行列出，合计取各行 `amount` 之和。
fn multi_row_sentence(rows: &[&ConfirmedLine]) -> String {
    let total: f64 = rows.iter().map(|row| row.amount).sum();
    let mut lines: Vec<String> = Vec::new();
    for row in rows {
        let head = customer_label(row);
        if row.items.len() == 1 && row.items[0].qty <= 1 {
            lines.push(format!(
                "- {head}：{} ¥{}",
                row.repair_text,
                money(row.amount)
            ));
        } else {
            let parts = row
                .items
                .iter()
                .map(item_part_text)
                .collect::<Vec<_>>()
                .join("、");
            lines.push(format!("- {head}：{parts}"));
        }
    }
    format!(
        "您好，本次维修报价如下：\n{}\n合计 ¥{}。确认后为您安排。",
        lines.join("\n"),
        money(total)
    )
}

// ===========================================================================
// 内部实现：改价（id / query 两条入口共用）
// ===========================================================================

struct PriceEdit {
    changed: bool,
    row: BookRow,
    old_price: f64,
    new_price: f64,
    message: String,
    activity: String,
}

enum PriceAttempt {
    Edit(PriceEdit),
    Reject { message: String, target: String },
}

/// `型号 条目id 项目（颜色）：¥旧 → ¥新`（不含前缀「已改价：」/「未修改：」与句号）。
fn price_change_message(row: &BookRow, old_price: f64, new_price: f64) -> String {
    let color = if row.color.is_empty() {
        String::new()
    } else {
        format!("（{}）", row.color)
    };
    format!(
        "{} {} {}{}：¥{} → ¥{}",
        row.model_name,
        row.item_id,
        row.repair_item,
        color,
        money(old_price),
        money(new_price)
    )
}

/// 与 JS `setPriceInData` 等价的改价流程（但返回结构化结果而不是单条消息）。
///
/// * `id` 非空时按 id 查，找不到 → `Reject`（不改库）。
/// * 否则 `query` 必填：先按 id 查，再走 [`recommended_rows`]；无匹配/歧义/颜色不适用 → `Reject`。
/// * 新价与现价（四舍五入到分后）相同 → `Edit { changed: false }`；否则写入并 `Edit { changed: true }`。
/// * 非法价格 → `Err`。
fn set_price_internal(
    book: &mut QuoteBook,
    id: Option<&str>,
    query: Option<&str>,
    price: f64,
) -> Result<PriceAttempt, String> {
    let new_price = validate_price(price)?;
    let id_trim = id.map(str::trim).unwrap_or("");
    let query_trim = query.map(str::trim).unwrap_or("");

    let (mi, ii) = match locate_item_row(book, id_trim, query_trim, "set_price")? {
        RowTarget::Found(mi, ii) => (mi, ii),
        RowTarget::Missing(reason) => {
            return Ok(PriceAttempt::Reject {
                message: format!("未修改：{reason}"),
                target: if !id_trim.is_empty() {
                    id_trim.to_string()
                } else {
                    query_trim.to_string()
                },
            });
        }
    };

    let item_snapshot = book.models[mi].items[ii].clone();
    let old_price = item_snapshot.price;
    let row_before = book_row(&book.models[mi], &item_snapshot);
    if round2(old_price) == new_price {
        let message = format!(
            "未修改：{}（本来就是 ¥{}）。",
            price_change_message(&row_before, old_price, new_price),
            money(new_price)
        );
        let activity = format!(
            "改价 · {} {} ¥{}（未修改）",
            row_before.model_name,
            row_before.repair_item,
            money(new_price)
        );
        return Ok(PriceAttempt::Edit(PriceEdit {
            changed: false,
            row: row_before,
            old_price,
            new_price,
            message,
            activity,
        }));
    }

    book.models[mi].items[ii].price = new_price;
    let row_after = book_row(&book.models[mi], &book.models[mi].items[ii]);
    let message = format!(
        "已改价：{}。",
        price_change_message(&row_after, old_price, new_price)
    );
    let activity = format!(
        "改价 · {} {} ¥{} → ¥{}",
        row_after.model_name,
        row_after.repair_item,
        money(old_price),
        money(new_price)
    );
    Ok(PriceAttempt::Edit(PriceEdit {
        changed: true,
        row: row_after,
        old_price,
        new_price,
        message,
        activity,
    }))
}

// ===========================================================================
// 内部实现：改价 query 解析与推荐行
// ===========================================================================

#[derive(Debug)]
struct ParsedTarget {
    model: Option<usize>,
    color_raw: Option<String>,
    repair_tokens: Vec<String>,
}

/// 与 JS `distinct` 等价：按 `canon_color` 去重，保留首次出现的**原始**颜色写法。
fn distinct_colors(colors: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut keys: Vec<String> = Vec::new();
    for color in colors {
        let key = canon_color(color);
        if !keys.contains(&key) {
            keys.push(key);
            out.push(color.clone());
        }
    }
    out
}

/// 截掉改价指令后缀（`改成/改为/换成/…/改80`），去掉开头的「请/帮我/把/将/吧」等口语前缀。
fn clean_target_query(raw_query: &str) -> String {
    let folded = fold_width(raw_query);
    let trimmed = folded.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let chars: Vec<char> = trimmed.chars().collect();
    const MARKERS: &[&str] = &[
        "改成", "改为", "改到", "改至", "调到", "调成", "调为", "调整为", "调整到", "设置为",
        "设为", "设成", "降到", "降为", "降成", "涨到", "涨为", "涨成", "变成", "变更为", "变为",
        "换成", "换为", "换到", "改价到", "改价为", "改价至",
    ];
    let mut cut: Option<usize> = None;
    'scan: for i in 0..chars.len() {
        for marker in MARKERS {
            let marker_chars: Vec<char> = marker.chars().collect();
            if chars[i..].starts_with(&marker_chars) {
                cut = Some(i);
                break 'scan;
            }
        }
        // JS 正则里的 `改\s*[¥￥]?\d`：`改80元钱`、`改 80`、`改¥80` 都从这里截断。
        if chars[i] == '改' {
            let mut j = i + 1;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            if j < chars.len() && (chars[j] == '¥' || chars[j] == '￥') {
                j += 1;
            }
            if j < chars.len() && chars[j].is_ascii_digit() {
                cut = Some(i);
                break 'scan;
            }
        }
    }
    let mut s: String = match cut {
        Some(index) => trimmed[..byte_index_of_char(&chars, index)].to_string(),
        None => trimmed.to_string(),
    };
    // 去掉开头的口语前缀（「帮我把…」「请…」「吧…」等），逐层剥离。
    const LEADING_FILLERS: &[&str] = &["请帮我", "帮我", "帮忙", "麻烦", "请", "把", "将", "给", "吧"];
    loop {
        let before = s.clone();
        let mut cur = s.trim_start().to_string();
        for filler in LEADING_FILLERS {
            if let Some(rest) = cur.strip_prefix(filler) {
                cur = rest.trim_start().to_string();
                break;
            }
        }
        let done = cur == before;
        s = cur;
        if done {
            break;
        }
    }
    s.trim().to_string()
}

/// 去掉粘在改价 token 末尾的虚词（`更换外屏价格` → `更换外屏`、`外屏的` → `外屏`）。
fn trim_query_filler_suffix(token: &str) -> String {
    let mut out = token.trim();
    loop {
        let before = out;
        for suffix in ["价格", "价钱", "报价", "的"] {
            if let Some(rest) = out.strip_suffix(suffix) {
                out = rest;
            }
        }
        if out.len() == before.len() {
            break;
        }
    }
    out.to_string()
}

/// 改价 query 里不作为项目词的 token：虚词（`STOP_WORDS`）或纯金额（含「钱」后缀）。
fn is_query_filler_token(token: &str) -> bool {
    let n = norm(token);
    n.is_empty()
        || STOP_WORDS.contains(&n.as_str())
        || amount_parts(&fold_width(token), true).is_some()
}

/// 把字符下标换算为字节下标（`chars` 来自同一字符串）。
fn byte_index_of_char(chars: &[char], char_index: usize) -> usize {
    chars[..char_index].iter().map(|c| c.len_utf8()).sum()
}

/// 把改价 query 解析为「型号 + 颜色 + 维修项目」。规则与 JS `parseTargetQuery` 一致。
fn parse_target_query(book: &QuoteBook, raw_query: &str) -> Result<ParsedTarget, String> {
    let s = clean_target_query(raw_query);
    if s.is_empty() {
        return Err("请提供要改的报价描述（query）或条目 id。".to_string());
    }
    // 先保留原始 token（含纯数字表径，如 `gt5pro 43`、`gt6 41`）：表径要在型号识别时用到，
    // 不能被当成金额提前丢掉；虚词与纯金额在型号识别之后再从剩余 token 里剔除。
    let tokens: Vec<String> = s
        .split_whitespace()
        .filter_map(|token| {
            // 「更换外屏价格」这种粘在项目后面的虚词先去掉。
            let cleaned = trim_query_filler_suffix(token);
            if norm(&cleaned).is_empty() {
                None
            } else {
                Some(cleaned)
            }
        })
        .collect();
    if tokens.is_empty() {
        return Err("请提供型号、颜色或维修项目。".to_string());
    }

    let detected = detect_model_from_tokens(book, &tokens);
    if !detected.ambiguous.is_empty() {
        return Err(format!(
            "型号不唯一：{}；请写完整型号。",
            model_names(book, &detected.ambiguous).join("、")
        ));
    }
    let forms = color_forms(book);
    if let Some(mi) = detected.model {
        let mut colors: Vec<String> = Vec::new();
        let mut repair_tokens: Vec<String> = Vec::new();
        for token in &detected.rest_tokens {
            if is_query_filler_token(token) {
                continue;
            }
            if is_pure_color(token, &forms) {
                colors.push(token.clone());
            } else {
                repair_tokens.push(token.clone());
            }
        }
        let distinct = distinct_colors(&colors);
        if distinct.len() > 1 {
            return Err(format!(
                "颜色写了多个（{}），无法确定要改哪条。",
                distinct.join("、")
            ));
        }
        if repair_tokens.is_empty() {
            return Err("缺少维修项目，例如「更换外屏」或「自带中框组件」。".to_string());
        }
        return Ok(ParsedTarget {
            model: Some(mi),
            color_raw: distinct.first().cloned(),
            repair_tokens,
        });
    }

    let compact = norm(&s);
    let fallback = detect_model_from_compact(book, &compact);
    if !fallback.ambiguous.is_empty() {
        return Err(format!(
            "型号不唯一：{}；请写完整型号。",
            model_names(book, &fallback.ambiguous).join("、")
        ));
    }
    if fallback.model.is_none() {
        // 不带型号的 query 只有在开头不像型号名时才允许；否则提示找不到型号。
        let looks_like_model = tokens
            .iter()
            .find(|token| !is_query_filler_token(token))
            .and_then(|token| token.chars().next())
            .map(|c| c.is_ascii_alphanumeric())
            .unwrap_or(false);
        if looks_like_model {
            let suggestions = model_name_suggestions(book, &s);
            let hint = if suggestions.is_empty() {
                String::new()
            } else {
                format!("；相近型号：{}", suggestions.join("、"))
            };
            return Err(format!("找不到这个型号{hint}。"));
        }
        let mut colors: Vec<String> = Vec::new();
        let mut repair_tokens: Vec<String> = Vec::new();
        for token in tokens.iter().filter(|token| !is_query_filler_token(token)) {
            if is_pure_color(token, &forms) {
                colors.push(token.clone());
            } else {
                repair_tokens.push(token.clone());
            }
        }
        let distinct = distinct_colors(&colors);
        if distinct.len() > 1 {
            return Err(format!(
                "颜色写了多个（{}），无法确定要改哪条。",
                distinct.join("、")
            ));
        }
        if repair_tokens.is_empty() {
            return Err("请提供型号、颜色或维修项目。".to_string());
        }
        return Ok(ParsedTarget {
            model: None,
            color_raw: distinct.first().cloned(),
            repair_tokens,
        });
    }

    let Some(mi) = fallback.model else {
        return Err("找不到这个型号。".to_string());
    };
    let matched_key = fallback.matched_key.unwrap_or_default();
    let mut rest = compact.replacen(&matched_key, "", 1);
    // 紧跟在型号后的表径数字（如 gt5pro46 里的 46）不是维修项目。
    let trimmed = rest.trim_start_matches(|c: char| c.is_ascii_digit());
    if trimmed.len() != rest.len() && !trimmed.is_empty() {
        rest = trimmed.to_string();
    }
    // 口语里跟在型号后的「男款/女款」和「的」只是连接词，不是维修项目。
    for marker in ["男款", "女款"] {
        rest = rest.replace(marker, "");
    }
    let rest_trimmed = rest.trim_start_matches('的');
    if rest_trimmed.len() != rest.len() && !rest_trimmed.is_empty() {
        rest = rest_trimmed.to_string();
    }
    let mut color_raw: Option<String> = None;
    for form in color_forms(book) {
        if form.chars().count() >= 2
            && rest.starts_with(&form)
            && rest.chars().count() > form.chars().count()
        {
            color_raw = Some(form.clone());
            rest = rest[form.len()..].to_string();
            break;
        }
    }
    if rest.is_empty() {
        return Err("缺少维修项目，例如「更换外屏」或「自带中框组件」。".to_string());
    }
    Ok(ParsedTarget {
        model: Some(mi),
        color_raw,
        repair_tokens: vec![rest],
    })
}

/// 按改价 query 找唯一目标行；不唯一/无匹配/颜色不适用时返回 `Err(原因)`（原因文案与 JS 一致）。
/// 成功返回 `(model_idx, item_idx)`。
fn recommended_rows(book: &QuoteBook, query: &str) -> Result<(usize, usize), String> {
    let parsed = parse_target_query(book, query)?;
    let base_rows: Vec<(usize, usize)> = match parsed.model {
        Some(mi) => (0..book.models[mi].items.len())
            .map(|ii| (mi, ii))
            .collect(),
        None => all_row_indices(book),
    };
    let phrase = parsed.repair_tokens.join("");

    let mut scored: Vec<((usize, usize), i32)> = Vec::new();
    for &(mi, ii) in &base_rows {
        let score = repair_score(&phrase, &norm(&book.models[mi].items[ii].repair_item));
        if score > 0 {
            scored.push(((mi, ii), score));
        }
    }
    if scored.is_empty() {
        let near = near_repairs(book, &base_rows, &phrase, 5);
        let hint = if near.is_empty() {
            "。".to_string()
        } else {
            format!(
                "；相近：{}",
                near.iter()
                    .map(|&(mi, ii, _)| candidate_text(book, mi, ii))
                    .collect::<Vec<_>>()
                    .join("；")
            )
        };
        return Err(format!("没有匹配「{}」的报价{hint}", query.trim()));
    }

    let top_score = scored.iter().map(|(_, score)| *score).max().unwrap_or(0);
    let top: Vec<(usize, usize)> = scored
        .iter()
        .filter(|(_, score)| *score == top_score)
        .map(|(row, _)| *row)
        .collect();
    let allowed: Vec<(usize, usize)> = top
        .iter()
        .copied()
        .filter(|&(mi, ii)| color_allowed(&book.models[mi].items[ii], parsed.color_raw.as_deref()))
        .collect();
    if allowed.is_empty() {
        let list = top
            .iter()
            .map(|&(mi, ii)| candidate_text(book, mi, ii))
            .collect::<Vec<_>>()
            .join("；");
        return Err(format!(
            "找到了同名项目，但颜色 {} 不适用：{list}。",
            parsed.color_raw.clone().unwrap_or_default()
        ));
    }
    if allowed.len() > 1 {
        let shown = allowed
            .iter()
            .take(12)
            .map(|&(mi, ii)| candidate_text(book, mi, ii))
            .collect::<Vec<_>>()
            .join("；");
        let more = if allowed.len() > 12 {
            format!("；等共 {} 条", allowed.len())
        } else {
            String::new()
        };
        return Err(format!(
            "匹配不唯一：{shown}{more}。请说得更具体或直接给 id。"
        ));
    }
    Ok(allowed[0])
}

// ===========================================================================
// 内部实现：新增报价（id 生成与项目名归一）
// ===========================================================================

enum AddInternalOutcome {
    Added { outcome: AddOutcome, message: String },
    Rejected { message: String },
}

/// 下一个型号 id：`m{已有 m 数字 id 的最大值 + 1}`，并跳过已占用 id。
fn next_model_id(book: &QuoteBook) -> String {
    let mut max: u128 = 0;
    for model in &book.models {
        if let Some(rest) = model.id.strip_prefix('m') {
            if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
                if let Ok(n) = rest.parse::<u128>() {
                    max = max.max(n);
                }
            }
        }
    }
    let mut n = max.saturating_add(1);
    loop {
        let id = format!("m{n}");
        if !book.models.iter().any(|m| m.id == id) {
            return id;
        }
        n = n.saturating_add(1);
    }
}

/// 下一个条目 id：`{model.id}-{已有同前缀数字尾号的最大值 + 1}`，并跳过已占用 id。
fn next_item_id(model: &Model) -> String {
    let prefix = format!("{}-", model.id);
    let mut max: u128 = 0;
    for item in &model.items {
        if let Some(tail) = item.id.strip_prefix(&prefix) {
            if !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()) {
                if let Ok(n) = tail.parse::<u128>() {
                    max = max.max(n);
                }
            }
        }
    }
    let mut n = max.saturating_add(1);
    loop {
        let id = format!("{prefix}{n}");
        if !model.items.iter().any(|item| item.id == id) {
            return id;
        }
        n = n.saturating_add(1);
    }
}

struct RankEntry {
    name: String,
    score: i32,
    count: usize,
}

/// 按 `repair_score` 给一组条目的项目名排行：同名合并（取最高分、计数 +1），保持首次出现顺序。
fn rank_repairs<'a>(items: impl Iterator<Item = &'a Item>, raw_name: &str) -> Vec<RankEntry> {
    let mut out: Vec<RankEntry> = Vec::new();
    for item in items {
        let score = repair_score(raw_name, &norm(&item.repair_item));
        if score <= 0 {
            continue;
        }
        if let Some(entry) = out.iter_mut().find(|entry| entry.name == item.repair_item) {
            entry.score = entry.score.max(score);
            entry.count += 1;
        } else {
            out.push(RankEntry {
                name: item.repair_item.clone(),
                score,
                count: 1,
            });
        }
    }
    out
}

/// 把新项目名归一到库内既有叫法：
/// 优先本型号自己的叫法（最高分优先，同分取出现次数多者）；本型号没有相近叫法时，
/// 跟随全库最常用的拼写（次数优先，其次分数）；全库都没有时保留原样。
fn canonical_repair_name(book: &QuoteBook, model_idx: Option<usize>, raw_name: &str) -> String {
    if let Some(mi) = model_idx {
        if !book.models[mi].items.is_empty() {
            let mut local = rank_repairs(book.models[mi].items.iter(), raw_name);
            if !local.is_empty() {
                let top_score = local.iter().map(|entry| entry.score).max().unwrap_or(0);
                local.retain(|entry| entry.score == top_score);
                local.sort_by(|a, b| b.count.cmp(&a.count));
                return local[0].name.clone();
            }
        }
    }
    let mut global = rank_repairs(
        book.models.iter().flat_map(|model| model.items.iter()),
        raw_name,
    );
    if global.is_empty() {
        return raw_name.to_string();
    }
    global.sort_by(|a, b| b.count.cmp(&a.count).then(b.score.cmp(&a.score)));
    global[0].name.clone()
}

/// 新增报价的内部实现：成功或业务拒绝都先完成全部校验，再一次性写入，保证失败不部分修改。
fn add_item_internal(
    book: &mut QuoteBook,
    input: AddItemInput,
) -> Result<AddInternalOutcome, String> {
    let price = validate_price(input.price)?;
    let raw_model = input.model.trim();
    let repair_item = input.item.trim();
    let color = input.color.trim();
    let remark = input.remark.trim();
    let category_input = input.category.trim();
    if raw_model.is_empty() {
        return Err("add_item 需要 model（型号名或型号 id）。".to_string());
    }
    if repair_item.is_empty() {
        return Err("add_item 需要 item（维修项目名）。".to_string());
    }

    // 1. 找已有型号：先按 id，再按 token 匹配，最后按紧凑串兜底。
    let mut existing_idx: Option<usize> = book.models.iter().position(|m| m.id == raw_model);
    if existing_idx.is_none() {
        let tokens: Vec<String> = raw_model.split_whitespace().map(str::to_string).collect();
        let detected = detect_model_from_tokens(book, &tokens);
        if !detected.ambiguous.is_empty() {
            return Ok(AddInternalOutcome::Rejected {
                message: format!(
                    "未新增：型号不唯一：{}。",
                    model_names(book, &detected.ambiguous).join("、")
                ),
            });
        }
        if let Some(mi) = detected.model {
            existing_idx = Some(mi);
        } else {
            let compact = detect_model_from_compact(book, &norm(raw_model));
            if !compact.ambiguous.is_empty() {
                return Ok(AddInternalOutcome::Rejected {
                    message: format!(
                        "未新增：型号不唯一：{}。",
                        model_names(book, &compact.ambiguous).join("、")
                    ),
                });
            }
            existing_idx = compact.model;
        }
    }

    // 2. 决定是否新建型号；尚未写入任何数据。
    let mut created_model = false;
    let new_model_name;
    let new_model_category;
    if existing_idx.is_none() {
        if category_input.is_empty() {
            return Ok(AddInternalOutcome::Rejected {
                message: format!(
                    "未新增：找不到型号「{raw_model}」。如果是新型号，请同时提供 category（例如 GT系列）。"
                ),
            });
        }
        created_model = true;
        new_model_name = raw_model.to_string();
        new_model_category = category_input.to_string();
    } else {
        new_model_name = String::new();
        new_model_category = String::new();
    }

    // 3. 归一项目名；原有型号的重复检查也在写入前完成。
    let canonical_item = canonical_repair_name(book, existing_idx, repair_item);
    if let Some(idx) = existing_idx {
        let model = &book.models[idx];
        if let Some(duplicate) = model.items.iter().find(|item| {
            norm(&item.repair_item) == norm(&canonical_item) && norm(&item.color) == norm(color)
        }) {
            let color_part = if duplicate.color.is_empty() {
                String::new()
            } else {
                format!("·{}", duplicate.color)
            };
            return Ok(AddInternalOutcome::Rejected {
                message: format!(
                    "未新增：{} 已有同项目同颜色条目 {}（{}{}）¥{}；改价请用 set_price。",
                    model.name,
                    duplicate.id,
                    duplicate.repair_item,
                    color_part,
                    money(duplicate.price)
                ),
            });
        }
    }

    // 4. 到这里不会再失败：必要时新建型号，然后追加条目。
    let mi = match existing_idx {
        Some(idx) if !created_model => idx,
        _ => {
            let new_id = next_model_id(book);
            let order = book.models.len() as i32;
            book.models.push(Model {
                id: new_id,
                name: new_model_name,
                category: new_model_category.clone(),
                order,
                items: Vec::new(),
            });
            if !book.categories.contains(&new_model_category) {
                book.categories.push(new_model_category);
            }
            book.models.len() - 1
        }
    };
    let new_item_id = next_item_id(&book.models[mi]);
    let item = Item {
        id: new_item_id,
        repair_item: canonical_item,
        color: color.to_string(),
        price,
        remark: remark.to_string(),
    };
    book.models[mi].items.push(item.clone());

    let model = &book.models[mi];
    let color_part = if item.color.is_empty() {
        String::new()
    } else {
        format!("（{}）", item.color)
    };
    let remark_part = if item.remark.is_empty() {
        String::new()
    } else {
        format!("（{}）", item.remark)
    };
    let created_part = if created_model {
        format!("；已新建型号（{}）", model.category)
    } else {
        String::new()
    };
    let message = format!(
        "已新增：{} {} {}{} ¥{}{}{}。",
        model.name,
        item.id,
        item.repair_item,
        color_part,
        money(price),
        remark_part,
        created_part
    );
    let outcome = AddOutcome {
        model_name: model.name.clone(),
        model_id: model.id.clone(),
        created_model,
        item,
    };
    Ok(AddInternalOutcome::Added { outcome, message })
}
