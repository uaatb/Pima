//! Behavioural checks for the Rust port of the watch-quote core.

use quote_agent::quote::{
    ActionOutcome, AddItemInput, QuoteBook, apply_action, find_markdown, quote_copy_text,
    quote_markdown, quote_result,
};
use serde_json::json;

fn book() -> QuoteBook {
    serde_json::from_str(include_str!("../data/quote-data.json")).expect("seed book must parse")
}

fn work_list() -> String {
    include_str!("../data/work-list.txt").to_string()
}

#[test]
fn seed_book_loads_with_expected_counts() {
    let book = book();
    assert_eq!(book.models.len(), 28);
    assert_eq!(book.total_items(), 215);
    assert_eq!(book.categories.len(), 6);
    assert_eq!(book.row("m9-8").expect("m9-8").repair_item, "更换中框组件");
    assert_eq!(book.row("m9-8").expect("m9-8").price, 100.0);
    assert!(book.row("missing").is_none());
}

#[test]
fn baseline_work_list_matches_the_original_plugin() {
    let book = book();
    let result = quote_result(&book, &work_list());
    assert_eq!(result.confirmed.len(), 12);
    assert!(result.pending.is_empty());
    assert_eq!(result.total, 1190.0);

    let find = |raw_part: &str| {
        result
            .confirmed
            .iter()
            .find(|line| line.raw.contains(raw_part))
            .unwrap_or_else(|| panic!("missing confirmed line: {raw_part}"))
    };

    let middle = find("gt6/46 银色 0179 换中框");
    assert_eq!(middle.serial.as_deref(), Some("0179"));
    assert_eq!(middle.model_name, "GT6/46");
    assert_eq!(middle.color.as_deref(), Some("银色"));
    assert_eq!(middle.items[0].name, "更换中框组件");
    assert_eq!(middle.items[0].price, 100.0);
    assert_eq!(middle.amount, 100.0);

    let ultimate = find("非凡大师一代 黑色 0966 换屏幕总成");
    assert_eq!(ultimate.model_name, "watchUlitmate一代");
    assert_eq!(ultimate.display_name, "非凡大师一代");
    assert_eq!(ultimate.amount, 155.0);

    let multi = find("watch4 黑色 1055 换屏幕 换心率玻璃");
    assert_eq!(multi.items.len(), 2);
    assert_eq!(multi.amount, 140.0);

    let no_serial = find("gt5Pro陶瓷 拆配件 50");
    assert_eq!(no_serial.serial, None);
    assert_eq!(no_serial.items[0].name, "整机拆件/调换配件");
    assert_eq!(no_serial.amount, 50.0);

    let markdown = &result.markdown;
    assert!(markdown.contains("已确认 12 条，合计 ¥1190。"));
    assert!(markdown.contains("## 客户版（可直接复制）"));
    assert!(markdown.contains("### 序列号 0179｜GT6/46 银色"));
    assert!(markdown.contains("您好，您的 GT6/46 银色手表换中框，报价 ¥100，合计 ¥100。确认后为您安排。"));
    assert!(markdown.contains("### 无序列号｜GT5Pro陶瓷款"));
    assert!(!markdown.contains("待确认（未计入合计）"));

    assert!(result.customer_markdown.contains("### 序列号 0859｜GT6/46 黑色"));
    assert!(result.customer_markdown.contains("报价 ¥70，合计 ¥70"));
    assert!(!result.customer_markdown.contains("已确认 12 条"));
}

#[test]
fn copy_text_mirrors_the_left_price_entries() {
    let book = book();

    // 空清单、只有待确认行时没有可复制的报价。
    assert_eq!(quote_copy_text(&quote_result(&book, "")), "");
    assert_eq!(quote_copy_text(&quote_result(&book, "不存在的型号 换外屏")), "");

    let result = quote_result(
        &book,
        "\
gt6/46 黑色 0859 换外屏
gt6/46 黑色 0859 换外屏 88
watch4 黑色 1055 换屏幕 换心率玻璃
watchD2 换外屏*7个
gt5Pro陶瓷 拆配件 50
不存在的型号 换外屏
",
    );
    assert_eq!(result.pending.len(), 1);
    assert_eq!(
        quote_copy_text(&result),
        "\
GT6/46 · 黑色  ¥70
序列号 0859 · 更换外屏

GT6/46 · 黑色  ¥88
序列号 0859 · 更换外屏 · 指定金额，目录合计 ¥70

watch4 · 黑色  ¥140
序列号 1055 · 更换屏幕总成 ¥85 + 心率玻璃 ¥55

watchD2  ¥595
无序列号 · 更换外屏 ×7

GT5Pro陶瓷款  ¥50
无序列号 · 整机拆件/调换配件

合计 ¥943
"
    );
    // 店主摘要、待确认行及原因都不进入复制内容。
    let text = quote_copy_text(&result);
    assert!(!text.contains("已确认"));
    assert!(!text.contains("待确认"));
    assert!(!text.contains("不存在的型号"));
}

#[test]
fn explicit_amount_serials_and_pending_lines_are_handled() {
    let book = book();
    let text = "\
# 今天的清单
gt6/46 黑色 0859 换外屏 88
gt6/46 黑色 0959 换外屏
不存在的型号 换外屏
gt6/46 黑色 0859 换不存在的项目
gt6/46 黑色 0859 换外屏 0
";
    let result = quote_result(&book, text);
    // A trailing 0 is not a valid explicit amount; the line ends up pending
    // instead of being silently priced.
    assert_eq!(result.confirmed.len(), 2, "pending: {:?}", result.pending);
    assert_eq!(result.pending.len(), 3);
    assert_eq!(result.total, 88.0 + 70.0);

    let first = &result.confirmed[0];
    assert_eq!(first.serial.as_deref(), Some("0859"));
    assert_eq!(first.amount, 88.0);
    assert_eq!(first.catalog_sum, 70.0);
    assert_eq!(first.raw, "gt6/46 黑色 0859 换外屏 88");

    let second = &result.confirmed[1];
    assert_eq!(second.serial.as_deref(), Some("0959"));
    assert_eq!(second.amount, 70.0);

    for pending in &result.pending {
        assert!(!pending.reason.trim().is_empty());
    }
    assert!(result.markdown.contains("已确认 2 条，合计 ¥158；待确认 3 条（未计入）。"));
    assert!(result.markdown.contains("## 待确认（未计入合计）"));
}

#[test]
fn empty_and_blank_work_list_is_safe() {
    let book = book();
    for text in ["", "   \n\t\n  ", "# only a comment"] {
        let result = quote_result(&book, text);
        assert!(result.confirmed.is_empty());
        assert!(result.pending.is_empty());
        assert_eq!(result.total, 0.0);
        assert_eq!(result.customer_markdown, "");
        assert!(result.markdown.contains("清单是空的。"));
    }
}

#[test]
fn set_price_by_id_and_price_validation() {
    let mut book = book();
    let change = book.set_price("m9-4", 80.0).expect("valid edit");
    assert_eq!(change.old_price, 60.0);
    assert_eq!(change.new_price, 80.0);
    assert!(change.message.contains("¥60 → ¥80"));
    assert_eq!(book.row("m9-4").expect("row").price, 80.0);

    let same = book.set_price("m9-4", 80.0).expect("same price is not an error");
    assert_eq!(same.old_price, 80.0);
    assert_eq!(same.new_price, 80.0);
    assert!(same.message.contains("本来就是"));

    for bad in [0.0, -1.0, f64::NAN, f64::INFINITY] {
        assert!(book.set_price("m9-4", bad).is_err(), "price {bad} must be rejected");
    }
    assert!(book.set_price("does-not-exist", 50.0).is_err());
    assert_eq!(book.row("m9-4").expect("row").price, 80.0);
}

#[test]
fn set_price_query_changes_only_when_unique() {
    let mut book = book();
    let mut list = work_list();

    let changed = apply_action(
        &mut book,
        &mut list,
        &json!({"action": "set_price", "query": "gt6/46 自带中框组件", "price": 80}),
    )
    .expect("set_price should run");
    assert!(changed.changed);
    assert_eq!(book.row("m9-4").expect("m9-4").price, 80.0);
    assert!(changed.message.starts_with("已改价："));
    assert!(changed.activity.contains("改价"));

    let ambiguous = apply_action(
        &mut book,
        &mut list,
        &json!({"action": "set_price", "query": "gt6 男款 中框", "price": 77}),
    )
    .expect("ambiguous match is reported, not a hard error");
    assert!(!ambiguous.changed);
    assert!(ambiguous.message.starts_with("未修改："), "{}", ambiguous.message);
    assert_eq!(book.row("m9-8").expect("m9-8").price, 100.0);
    assert_eq!(book.row("m9-4").expect("m9-4").price, 80.0);

    let bad_price = apply_action(
        &mut book,
        &mut list,
        &json!({"action": "set_price", "id": "m9-4", "price": 0}),
    );
    assert!(bad_price.is_err());
    assert_eq!(book.row("m9-4").expect("m9-4").price, 80.0);
}

#[test]
fn add_item_normalises_names_rejects_duplicates_and_creates_models() {
    let mut book = book();
    let before_items = book.total_items();

    let added = book
        .add_item(AddItemInput {
            model: "GT6/46".into(),
            item: "换电池".into(),
            color: "黑色".into(),
            remark: "含工时".into(),
            category: String::new(),
            price: 55.0,
        })
        .expect("existing model accepts a new row");
    assert!(!added.created_model);
    assert_eq!(added.model_name, "GT6/46");
    assert_eq!(added.item.id, "m9-9");
    assert_eq!(added.item.repair_item, "更换电池");
    assert_eq!(added.item.price, 55.0);
    assert_eq!(book.total_items(), before_items + 1);

    let duplicate = book.add_item(AddItemInput {
        model: "GT6/46".into(),
        item: "更换电池".into(),
        color: "黑色".into(),
        remark: String::new(),
        category: String::new(),
        price: 60.0,
    });
    assert!(duplicate.is_err());
    assert_eq!(book.total_items(), before_items + 1);

    let missing_category = book.add_item(AddItemInput {
        model: "GT9/46".into(),
        item: "更换外屏".into(),
        color: "黑色".into(),
        remark: String::new(),
        category: String::new(),
        price: 90.0,
    });
    assert!(missing_category.is_err());

    let created = book
        .add_item(AddItemInput {
            model: "GT9/46".into(),
            item: "换外屏".into(),
            color: "黑色".into(),
            remark: String::new(),
            category: "GT系列".into(),
            price: 90.0,
        })
        .expect("new model with category should be created");
    assert!(created.created_model);
    assert_eq!(created.model_name, "GT9/46");
    assert_eq!(created.item.repair_item, "更换外屏");
    assert!(book.categories.iter().any(|category| category == "GT系列"));
    assert!(book.row(&created.item.id).is_some());
    assert_eq!(book.models.last().expect("new model").name, "GT9/46");
}

#[test]
fn update_item_edits_all_fields_and_rejects_duplicates() {
    let mut book = book();
    let row = book
        .update_item("m9-4", "自带中框组件", "", "手工精修", 75.5)
        .expect("valid full edit");
    assert_eq!(row.price, 75.5);
    assert_eq!(row.remark, "手工精修");
    let stored = book.row("m9-4").expect("m9-4");
    assert_eq!(stored.price, 75.5);
    assert_eq!(stored.remark, "手工精修");

    // Gt6/46 already has a colourless "更换外屏" (m9-1), so renaming m9-4 to it
    // must be rejected without changing anything.
    let duplicate = book.update_item("m9-4", "更换外屏", "", "冲突", 75.5);
    assert!(duplicate.is_err());
    let after = book.row("m9-4").expect("m9-4");
    assert_eq!(after.repair_item, "自带中框组件");
    assert_eq!(after.price, 75.5);

    assert!(book.update_item("m9-4", "   ", "", "", 75.5).is_err());
    assert!(book.update_item("m9-4", "自带中框组件", "", "", 0.0).is_err());
}

#[test]
fn delete_item_removes_entry_and_cleans_up_empty_model() {
    let mut book = book();
    let before_items = book.total_items();

    let deleted = book.delete_item(" m9-8 ").expect("delete m9-8");
    assert_eq!(deleted.row.item_id, "m9-8");
    assert_eq!(deleted.row.model_name, "GT6/46");
    assert_eq!(deleted.row.repair_item, "更换中框组件");
    assert_eq!(deleted.row.price, 100.0);
    assert!(!deleted.removed_model);
    assert!(book.row("m9-8").is_none());
    assert_eq!(book.total_items(), before_items - 1);
    assert_eq!(book.models.len(), 28);
    let quoted = quote_result(&book, "gt6/46 银色 0179 更换中框组件");
    assert!(quoted.confirmed.is_empty());
    assert_eq!(quoted.pending.len(), 1);
    assert_eq!(quoted.total, 0.0);

    // Repeating the deletion or passing a blank id rejects without changes.
    let missing = book.delete_item("m9-8").expect_err("already deleted");
    assert!(missing.contains("找不到条目 id"), "{missing}");
    assert!(book.delete_item("   ").is_err());
    assert_eq!(book.total_items(), before_items - 1);
    assert_eq!(book.models.len(), 28);

    // Deleting the only item under GT7/42 also removes the now-empty model.
    let last = book.delete_item("m28-1").expect("delete last item");
    assert!(last.removed_model);
    assert_eq!(last.row.model_name, "GT7/42");
    assert!(book.models.iter().all(|model| model.id != "m28"));
    assert_eq!(book.total_items(), before_items - 2);
    assert_eq!(book.models.len(), 27);
}

#[test]
fn apply_action_quote_find_add_and_unknown() {
    let mut book = book();
    let mut list = "stale line".to_string();
    let new_list = "gt6/46 黑色 0859 换外屏\nGT6/46 自带中框组件 80";

    let quote = apply_action(&mut book, &mut list, &json!({"action": "quote", "text": new_list}))
        .expect("quote action");
    assert!(quote.work_list_changed);
    assert!(!quote.changed);
    assert_eq!(list, new_list);
    assert!(quote.message.contains("已确认 2 条，合计 ¥150。"));
    assert!(quote.activity.contains("报价"));

    // Omitting text uses the updated current list.
    let repeat = apply_action(&mut book, &mut list, &json!({"action": "quote"}))
        .expect("quote without text");
    assert!(!repeat.work_list_changed);
    assert!(repeat.message.contains("已确认 2 条，合计 ¥150。"));

    let found = apply_action(&mut book, &mut list, &json!({"action": "find", "query": "GT6/46"}))
        .expect("find action");
    assert!(!found.changed);
    assert!(found.message.contains("GT6/46（8 条）"));
    assert!(found.message.contains("更换中框组件"));
    assert!(found.message.contains("自带中框组件"));
    assert!(found.message.contains("¥60"));

    let added = apply_action(
        &mut book,
        &mut list,
        &json!({
            "action": "add_item",
            "model": "GT6/46",
            "item": "更换电池",
            "color": "黑色",
            "price": 55
        }),
    )
    .expect("add action");
    assert!(added.changed);
    assert!(added.message.contains("已新增：GT6/46 m9-9 更换电池（黑色） ¥55"));
    assert_eq!(book.row("m9-9").expect("new row").price, 55.0);

    let unknown = apply_action(&mut book, &mut list, &json!({"action": "delete_everything"}));
    assert!(unknown.is_err());
    let extra = apply_action(
        &mut book,
        &mut list,
        &json!({"action": "find", "query": "GT6", "surprise": true}),
    );
    assert!(extra.is_err());
}

#[test]
fn find_markdown_lists_models_and_reports_unknowns() {
    let book = book();
    let all = find_markdown(&book, "");
    assert!(all.contains("GT3/46（GT系列，4 条）"));
    assert!(all.contains("GT6/46（GT系列，8 条）"));
    assert_eq!(all.lines().count(), 28);

    let gt6 = find_markdown(&book, "gt6 男款");
    assert!(gt6.starts_with("GT6/46（8 条）"));
    assert!(gt6.contains("m9-8｜更换中框组件（银色）｜¥100"));
    assert!(!gt6.contains("GT6/41"));

    let unknown = find_markdown(&book, "这个型号不存在");
    assert!(unknown.contains("没有匹配"));

    let suggestions = find_markdown(&book, "GT6/4");
    assert!(suggestions.starts_with("没有找到"));
    assert!(suggestions.contains("GT6/46") || suggestions.contains("GT6/41"));
}

#[test]
fn long_work_lists_and_unicode_never_panic() {
    let book = book();
    let text = "gt6/46 黑色 0859 换外屏\n".repeat(50)
        + "🙂🙂🙂 未知\n"
        + "gt6/46 黑色 １２３４ 换外屏\n";
    let result = quote_result(&book, &text);
    assert_eq!(result.confirmed.len(), 51);
    assert_eq!(result.pending.len(), 1);
    assert_eq!(result.total, 51.0 * 70.0);

    let md = quote_markdown(&book, "gt6/46 黑色 0859 换外屏");
    assert!(md.contains("¥70"));
}

/// 真实会话里出现过的 25 行口语清单：换外屏偏光、GT5Pro/46、watchD2 *7个、
/// watch非凡大师二代 + 陶瓷圈、watch5/46 钛合金、+ 与（自带配件）等写法
/// 都应直接核价，不再留下待确认项。
#[test]
fn shorthand_work_list_resolves_every_line() {
    let book = book();
    let text = "\
gt6/46 黑色 5459 换扬声器
gt6/46 黑色 7069 换外屏
gt6/46 黑色 6448 换外屏偏光

gt5Pro/46 黑色 0447 修后盖

watch4 黑色 0462 换屏幕总成
watch4 银色 0068 换屏幕总成
watch4 黑色 2759 换屏幕总成

watchD2 换外屏*7个

watch非凡大师二代 黑色 0409 换外屏+换陶瓷圈
watch非凡大师二代 蓝色 1930 换外屏

watch5/46 钛合金 0236 换后盖陶瓷
watch5/46 钛合金 3220 换屏幕总成
watch5/46 钛合金 6825 换屏幕总成+换中框（自带配件）
gt5Pro陶瓷 拆配件 50

gt6/46 银色 0179 换中框
gt6/46 黑色 0859 换外屏

gt7/42 银 2649 换外屏

非凡大师一代 黑色 0966 换屏幕总成
非凡大师一代 黑色 0466 换中框

watch4 黑色 2232 换屏幕总成
watch4 黑色 1055 换屏幕 换心率玻璃

gt5Pro 黑色 3980 修后盖

gt6/41 换外屏
watchd2 换外屏
watch3 换外屏";
    let result = quote_result(&book, text);
    assert_eq!(result.pending.len(), 0, "pending: {:?}", result.pending);
    assert_eq!(result.confirmed.len(), 25);
    assert_eq!(result.total, 3515.0);

    let find = |raw_part: &str| {
        result
            .confirmed
            .iter()
            .find(|line| line.raw.contains(raw_part))
            .unwrap_or_else(|| panic!("missing confirmed line: {raw_part}"))
    };

    // 换外屏偏光 → 更换偏光外屏（词序颠倒）
    let polarizer = find("6448 换外屏偏光");
    assert_eq!(polarizer.items[0].name, "更换偏光外屏");
    assert_eq!(polarizer.amount, 80.0);
    assert_eq!(polarizer.items[0].remark, "更换偏光不包风险");

    // GT5Pro/46 → GT5Pro（型号带表径后缀）
    let gt5pro = find("0447 修后盖");
    assert_eq!(gt5pro.model_name, "GT5Pro");
    assert_eq!(gt5pro.items[0].name, "维修后盖");
    assert_eq!(gt5pro.amount, 100.0);

    // watchD2 换外屏*7个 → 7 × ¥85
    let qty = find("换外屏*7个");
    assert_eq!(qty.items[0].name, "更换外屏");
    assert_eq!(qty.items[0].qty, 7);
    assert_eq!(qty.catalog_sum, 595.0);
    assert_eq!(qty.amount, 595.0);

    // watch非凡大师二代 → watchUlitmate二代；+ 拆成两个项目；陶瓷圈 → 陶瓷表圈（黑色）
    let ultimate = find("0409");
    assert_eq!(ultimate.model_name, "watchUlitmate二代");
    assert_eq!(ultimate.items.len(), 2);
    assert_eq!(ultimate.items[0].name, "更换外屏");
    assert_eq!(ultimate.items[0].price, 300.0);
    assert_eq!(ultimate.items[1].name, "陶瓷表圈");
    assert_eq!(ultimate.items[1].color, "黑色");
    assert_eq!(ultimate.items[1].price, 150.0);
    assert_eq!(ultimate.amount, 450.0);
    let ultimate_blue = find("1930");
    assert_eq!(ultimate_blue.model_name, "watchUlitmate二代");
    assert_eq!(ultimate_blue.amount, 300.0);

    // watch5/46 钛合金 → 钛合金作为规格词，不挡项目匹配
    let ceramic_back = find("0236 换后盖陶瓷");
    assert_eq!(ceramic_back.color.as_deref(), Some("钛合金"));
    assert_eq!(ceramic_back.items[0].name, "更换陶瓷后圈");
    assert_eq!(ceramic_back.amount, 120.0);
    assert_eq!(find("3220 换屏幕总成").amount, 135.0);
    let screen_frame = find("6825");
    assert_eq!(screen_frame.items.len(), 2);
    assert_eq!(screen_frame.items[0].name, "更换屏幕总成");
    assert_eq!(screen_frame.items[1].name, "自带中框组件");
    assert_eq!(screen_frame.amount, 195.0);

    let markdown = &result.markdown;
    assert!(markdown.contains("已确认 25 条，合计 ¥3515。"));
    assert!(!markdown.contains("待确认"));
    assert!(markdown.contains("更换外屏 ¥85 × 7"));
    assert!(markdown.contains("陶瓷表圈（黑色） ¥150"));
}

#[test]
fn quantity_markers_and_plus_joined_items_are_understood() {
    let book = book();
    let result = quote_result(
        &book,
        "\
watchD2 换外屏x2
watchD2 换外屏×3
watchD2 换外屏 4个
watchD2 换外屏*7个 700
watch4 黑色 1055 换屏幕+换心率玻璃
",
    );
    assert!(result.pending.is_empty(), "pending: {:?}", result.pending);
    assert_eq!(result.confirmed.len(), 5);
    assert_eq!(result.confirmed[0].items[0].qty, 2);
    assert_eq!(result.confirmed[0].amount, 170.0);
    assert_eq!(result.confirmed[1].items[0].qty, 3);
    assert_eq!(result.confirmed[1].amount, 255.0);
    assert_eq!(result.confirmed[2].items[0].qty, 4);
    assert_eq!(result.confirmed[2].amount, 340.0);
    // 行尾显式金额仍然覆盖数量后的目录合计。
    assert_eq!(result.confirmed[3].catalog_sum, 595.0);
    assert_eq!(result.confirmed[3].amount, 700.0);
    assert_eq!(result.confirmed[4].items.len(), 2);
    assert_eq!(result.confirmed[4].amount, 140.0);
}

#[test]
fn ambiguous_or_unknown_repairs_stay_pending() {
    let book = book();
    // 「换总成」在 watch5/46 同时对上「更换屏幕总成」「更换血氧总成」→ 不自动套价。
    let result = quote_result(&book, "watch5/46 换总成\nwatch5/46 换不存在的部件\n");
    assert!(result.confirmed.is_empty());
    assert_eq!(result.pending.len(), 2);
    assert!(result.pending[0].reason.contains("多个候选"), "{:?}", result.pending[0]);
    assert!(result.pending[1].reason.contains("没有匹配"), "{:?}", result.pending[1]);
    assert_eq!(result.total, 0.0);
}

#[test]
fn quote_tool_message_hints_pending_lines_only_when_needed() {
    let mut book = book();
    let mut list = String::new();
    let clean = apply_action(
        &mut book,
        &mut list,
        &json!({"action": "quote", "text": "gt6/46 黑色 0859 换外屏"}),
    )
    .expect("quote");
    assert!(!clean.message.contains("提示："));

    let pending = apply_action(
        &mut book,
        &mut list,
        &json!({"action": "quote", "text": "gt6/42 换外屏"}),
    )
    .expect("quote pending");
    assert!(pending.message.contains("待确认"));
    assert!(pending.message.contains("提示："));
    assert!(pending.message.contains("find"));
    assert!(pending.message.contains("重新 quote"));

    // 右侧报价单使用的 quote_result/quote_markdown 不包含这段给模型的提示。
    let result = quote_result(&book, "gt6/42 换外屏");
    assert!(!result.markdown.contains("提示："));
}

#[test]
fn rename_model_updates_name_only_and_rejects_conflicts() {
    let mut book = book();
    let before_models = book.models.len();
    let before_items = book.total_items();
    let gt6_items = book
        .models
        .iter()
        .find(|model| model.id == "m9")
        .expect("m9")
        .items
        .clone();

    // 通过别名/紧凑写法定位型号，只改名称，条目与系列不变。
    let renamed = book
        .rename_model("gt6 男款", "GT6/46 2026款")
        .expect("rename via alias");
    assert_eq!(renamed.model_id, "m9");
    assert_eq!(renamed.old_name, "GT6/46");
    assert_eq!(renamed.new_name, "GT6/46 2026款");
    assert_eq!(renamed.item_count, 8);
    let model = book
        .models
        .iter()
        .find(|model| model.id == "m9")
        .expect("m9 still exists");
    assert_eq!(model.name, "GT6/46 2026款");
    assert_eq!(model.category, "GT系列");
    assert_eq!(model.items.len(), gt6_items.len());
    for (left, right) in model.items.iter().zip(gt6_items.iter()) {
        assert_eq!(left.id, right.id);
        assert_eq!(left.repair_item, right.repair_item);
        assert_eq!(left.color, right.color);
        assert_eq!(left.price, right.price);
        assert_eq!(left.remark, right.remark);
    }
    assert_eq!(book.models.len(), before_models);
    assert_eq!(book.total_items(), before_items);

    // 旧名不再能作为型号引用，新名可以；报价明细使用新型号名。
    let old_name = book
        .rename_model("GT6/46", "别的名字")
        .expect_err("old name no longer resolves");
    assert!(old_name.contains("找不到型号"), "{old_name}");
    let again = book
        .rename_model("GT6/46 2026款", "GT6/46 新款")
        .expect("rename via new name");
    assert_eq!(again.old_name, "GT6/46 2026款");
    let stale_quote = quote_result(&book, "gt6/46 黑色 0859 换外屏");
    assert_eq!(stale_quote.confirmed.len(), 0);
    assert_eq!(stale_quote.pending.len(), 1);
    let renamed_quote = quote_result(&book, "GT6/46 新款 黑色 0859 换外屏");
    assert_eq!(
        renamed_quote.confirmed.len(),
        1,
        "pending: {:?}",
        renamed_quote.pending
    );
    assert_eq!(renamed_quote.confirmed[0].model_name, "GT6/46 新款");
    assert_eq!(renamed_quote.total, 70.0);

    // 同 id 改名原样返回；重名、空名、只含符号、含换行、找不到都被拒绝且不修改。
    let same = book
        .rename_model("m9", "GT6/46 新款")
        .expect("same name is a no-op");
    assert_eq!(same.old_name, same.new_name);
    let snapshot = book.clone();
    for (target, name) in [
        ("m9", "GT7/42"),
        ("m9", " gt7/42 "),
        ("m9", "   "),
        ("m9", "!!!"),
        ("m9", "GT6\n46"),
        ("不存在的型号", "新名字"),
    ] {
        let error = book
            .rename_model(target, name)
            .expect_err(&format!("rename {target:?} -> {name:?} must fail"));
        assert!(!error.is_empty());
    }
    assert_eq!(book.models.len(), snapshot.models.len());
    assert_eq!(book.total_items(), snapshot.total_items());
    let m9 = book.models.iter().find(|model| model.id == "m9").expect("m9");
    assert_eq!(m9.name, "GT6/46 新款");

    // 通过 id 改名也可以，条目行跟着显示新名称。
    let by_id = book.rename_model("m28", "GT7/42 新款").expect("rename by id");
    assert_eq!(by_id.old_name, "GT7/42");
    assert_eq!(by_id.item_count, 1);
    assert_eq!(book.row("m28-1").expect("m28-1").model_name, "GT7/42 新款");
}

#[test]
fn delete_model_removes_all_items_and_reports_counts() {
    let mut book = book();
    let before_total = book.total_items();
    let before_categories = book.categories.clone();

    let deleted = book.delete_model("gt6 男款").expect("delete via alias");
    assert_eq!(deleted.model.id, "m9");
    assert_eq!(deleted.model.name, "GT6/46");
    assert_eq!(deleted.model.items.len(), 8);
    assert_eq!(deleted.removed_items, 8);
    assert_eq!(deleted.remaining_models, 27);
    assert_eq!(book.models.len(), 27);
    assert_eq!(book.total_items(), before_total - 8);
    assert!(book.row("m9-1").is_none());
    assert!(book.models.iter().all(|model| model.id != "m9"));
    assert_eq!(book.categories, before_categories);
    // 其它型号不受影响。
    assert_eq!(book.row("m28-1").expect("m28-1").model_name, "GT7/42");

    let missing = book.delete_model("GT6/46").expect_err("already deleted");
    assert!(missing.contains("找不到型号"), "{missing}");
    let blank = book.delete_model("   ").expect_err("blank target");
    assert!(!blank.is_empty());
    assert_eq!(book.total_items(), before_total - 8);
    assert_eq!(book.models.len(), 27);

    // 通过 id 删除单条型号。
    let last = book.delete_model("m28").expect("delete by id");
    assert_eq!(last.model.name, "GT7/42");
    assert_eq!(last.removed_items, 1);
    assert_eq!(last.remaining_models, 26);
    assert_eq!(book.models.len(), 26);
}

#[test]
fn apply_action_update_item_renames_changes_fields_and_reports_noops() {
    let mut book = book();
    let mut list = "gt6/46 黑色 0859 换外屏\n".to_string();

    // 用 query 定位，只改项目名（重命名），其它字段不变。
    let renamed = apply_action(
        &mut book,
        &mut list,
        &json!({"action": "update_item", "query": "gt6/46 银色 更换中框组件", "new_name": "更换外框"}),
    )
    .expect("rename item");
    assert!(renamed.changed);
    assert!(!renamed.work_list_changed);
    assert!(renamed.message.starts_with("已修改："), "{}", renamed.message);
    assert!(
        renamed.message.contains("更换中框组件（银色） ¥100"),
        "{}",
        renamed.message
    );
    assert!(renamed.message.contains("更换外框（银色） ¥100"), "{}", renamed.message);
    assert_eq!(
        renamed.activity,
        "修改报价 · GT6/46 更换中框组件 → 更换外框"
    );
    let row = book.row("m9-8").expect("m9-8");
    assert_eq!(row.repair_item, "更换外框");
    assert_eq!(row.color, "银色");
    assert_eq!(row.price, 100.0);
    assert_eq!(row.remark, "");

    // 用 id 同时改价格、颜色、备注。
    let updated = apply_action(
        &mut book,
        &mut list,
        &json!({
            "action": "update_item",
            "id": "m9-8",
            "price": 120,
            "color": "黑色",
            "remark": "全新原装"
        }),
    )
    .expect("update fields");
    assert!(updated.changed);
    assert!(updated.message.starts_with("已修改："), "{}", updated.message);
    assert!(
        updated.message.contains("更换外框（银色） ¥100"),
        "{}",
        updated.message
    );
    assert!(
        updated.message.contains("更换外框（黑色） ¥120｜全新原装"),
        "{}",
        updated.message
    );
    assert_eq!(updated.activity, "修改报价 · GT6/46 更换外框");
    let row = book.row("m9-8").expect("m9-8");
    assert_eq!(row.repair_item, "更换外框");
    assert_eq!(row.color, "黑色");
    assert_eq!(row.remark, "全新原装");
    assert_eq!(row.price, 120.0);

    // 空串清空颜色/备注；未传的字段保持不变。
    let cleared = apply_action(
        &mut book,
        &mut list,
        &json!({"action": "update_item", "id": "m9-8", "color": "", "remark": ""}),
    )
    .expect("clear color and remark");
    assert!(cleared.changed);
    let row = book.row("m9-8").expect("m9-8");
    assert_eq!(row.color, "");
    assert_eq!(row.remark, "");
    assert_eq!(row.price, 120.0);
    assert_eq!(row.repair_item, "更换外框");

    // 没有实际变化 → 未修改；状态不变。
    let before = book.clone();
    let noop = apply_action(
        &mut book,
        &mut list,
        &json!({"action": "update_item", "id": "m9-8", "price": 120, "new_name": "更换外框"}),
    )
    .expect("no-op update");
    assert!(!noop.changed);
    assert!(noop.message.starts_with("未修改："), "{}", noop.message);
    assert!(noop.message.contains("内容没有变化"), "{}", noop.message);

    // 与同型号既有条目撞名（m9-1 更换外屏，无颜色）→ 未修改，不写入。
    let duplicate = apply_action(
        &mut book,
        &mut list,
        &json!({"action": "update_item", "id": "m9-8", "new_name": "更换外屏"}),
    )
    .expect("duplicate is a business rejection");
    assert!(!duplicate.changed);
    assert!(duplicate.message.starts_with("未修改："), "{}", duplicate.message);
    assert!(
        duplicate.message.contains("同型号同项目同颜色已存在"),
        "{}",
        duplicate.message
    );

    // 找不到目标 → 未修改。
    let missing = apply_action(
        &mut book,
        &mut list,
        &json!({"action": "update_item", "id": "m9-999", "price": 10}),
    )
    .expect("missing target");
    assert!(!missing.changed);
    assert!(missing.message.starts_with("未修改："), "{}", missing.message);
    assert!(missing.message.contains("找不到条目 id"), "{}", missing.message);

    // 参数错误。
    assert!(
        apply_action(&mut book, &mut list, &json!({"action": "update_item", "id": "m9-8"}))
            .is_err()
    );
    assert!(
        apply_action(
            &mut book,
            &mut list,
            &json!({"action": "update_item", "id": "m9-8", "new_name": "   "})
        )
        .is_err()
    );
    assert!(
        apply_action(
            &mut book,
            &mut list,
            &json!({"action": "update_item", "id": "m9-8", "price": 0})
        )
        .is_err()
    );
    assert!(
        apply_action(&mut book, &mut list, &json!({"action": "update_item", "price": 10}))
            .is_err()
    );

    assert_eq!(book.row("m9-8").expect("m9-8").price, 120.0);
    assert_eq!(book.row("m9-8").expect("m9-8").repair_item, "更换外框");
    assert_eq!(book.row("m9-8").expect("m9-8").color, "");
    assert_eq!(book.row("m9-8").expect("m9-8").remark, "");
    assert_eq!(book.total_items(), before.total_items());
    assert_eq!(list, "gt6/46 黑色 0859 换外屏\n");
}

#[test]
fn apply_action_delete_item_and_model_actions() {
    let mut book = book();
    let mut list = "gt6/46 黑色 0859 换外屏\ngt7/42 银色 0179 换外屏\n".to_string();
    let list_before = list.clone();

    let deleted = apply_action(
        &mut book,
        &mut list,
        &json!({"action": "delete_item", "query": "gt6/46 银色 更换中框组件"}),
    )
    .expect("delete by query");
    assert!(deleted.changed);
    assert!(!deleted.work_list_changed);
    assert!(deleted.message.starts_with("已删除："), "{}", deleted.message);
    assert!(
        deleted.message.contains("GT6/46 m9-8 更换中框组件（银色） ¥100"),
        "{}",
        deleted.message
    );
    assert!(deleted.message.contains("还剩 7 条报价"), "{}", deleted.message);
    assert!(deleted.message.contains("工作清单未改动"), "{}", deleted.message);
    assert_eq!(deleted.activity, "删除报价 · GT6/46 更换中框组件");
    assert!(book.row("m9-8").is_none());
    assert_eq!(book.models.len(), 28);

    // 删除单条型号的最后一条 → 型号一并移除。
    let last = apply_action(
        &mut book,
        &mut list,
        &json!({"action": "delete_item", "id": "m28-1"}),
    )
    .expect("delete last item");
    assert!(last.changed);
    assert!(
        last.message.contains("已没有其他报价，型号一并移除"),
        "{}",
        last.message
    );
    assert!(last.message.contains("工作清单未改动"), "{}", last.message);
    assert_eq!(book.models.len(), 27);
    assert!(book.models.iter().all(|model| model.id != "m28"));
    assert_eq!(book.total_items(), 215 - 2);

    // 找不到目标 / 匹配不唯一 → 未删除，不改数据。
    let missing = apply_action(
        &mut book,
        &mut list,
        &json!({"action": "delete_item", "id": "m9-8"}),
    )
    .expect("missing item");
    assert!(!missing.changed);
    assert!(missing.message.starts_with("未删除："), "{}", missing.message);
    assert!(missing.message.contains("找不到条目 id"), "{}", missing.message);
    let ambiguous = apply_action(
        &mut book,
        &mut list,
        &json!({"action": "delete_item", "query": "GT5Pro 更换偏光外屏"}),
    )
    .expect("ambiguous query");
    assert!(!ambiguous.changed);
    assert!(ambiguous.message.starts_with("未删除："), "{}", ambiguous.message);
    assert!(ambiguous.message.contains("匹配不唯一"), "{}", ambiguous.message);
    assert!(book.row("m7-10").is_some() && book.row("m7-13").is_some());
    assert!(apply_action(&mut book, &mut list, &json!({"action": "delete_item"})).is_err());
    assert_eq!(book.total_items(), 215 - 2);

    // 改型号名：按名称定位；同名/找不到不写入。
    let renamed = apply_action(
        &mut book,
        &mut list,
        &json!({"action": "rename_model", "model": "GT6/46", "new_name": "GT6/46 Pro"}),
    )
    .expect("rename model");
    assert!(renamed.changed);
    assert!(!renamed.work_list_changed);
    assert_eq!(
        renamed.message,
        "已改型号名：「GT6/46」→「GT6/46 Pro」（7 条报价保持不变）。"
    );
    assert_eq!(renamed.activity, "改型号 · GT6/46 → GT6/46 Pro");
    assert_eq!(
        book.models.iter().find(|model| model.id == "m9").expect("m9").name,
        "GT6/46 Pro"
    );

    let same = apply_action(
        &mut book,
        &mut list,
        &json!({"action": "rename_model", "model": "GT6/46 Pro", "new_name": "GT6/46 Pro"}),
    )
    .expect("same name");
    assert!(!same.changed);
    assert!(same.message.starts_with("未修改："), "{}", same.message);
    assert!(same.message.contains("本来就是"), "{}", same.message);
    let unknown = apply_action(
        &mut book,
        &mut list,
        &json!({"action": "rename_model", "model": "不存在的型号", "new_name": "新名字"}),
    )
    .expect("unknown model");
    assert!(!unknown.changed);
    assert!(unknown.message.starts_with("未修改："), "{}", unknown.message);
    assert!(
        apply_action(&mut book, &mut list, &json!({"action": "rename_model", "model": "GT6/46 Pro"}))
            .is_err()
    );
    assert!(
        apply_action(
            &mut book,
            &mut list,
            &json!({"action": "rename_model", "new_name": "X"})
        )
        .is_err()
    );
    let conflict = apply_action(
        &mut book,
        &mut list,
        &json!({"action": "rename_model", "model": "GT6/46 Pro", "new_name": "GT6/41"}),
    );
    assert!(conflict.is_err(), "duplicate model name must be rejected");
    assert_eq!(
        book.models.iter().find(|model| model.id == "m9").expect("m9").name,
        "GT6/46 Pro"
    );

    // 删除整个型号：移除全部条目并报告剩余型号数。
    let removed = apply_action(
        &mut book,
        &mut list,
        &json!({"action": "delete_model", "model": "gt6/46 pro"}),
    )
    .expect("delete model");
    assert!(removed.changed);
    assert!(!removed.work_list_changed);
    assert!(removed.message.starts_with("已删除型号："), "{}", removed.message);
    assert!(
        removed.message.contains("GT6/46 Pro（7 条报价全部移除）"),
        "{}",
        removed.message
    );
    assert!(removed.message.contains("价目表剩余 26 个型号"), "{}", removed.message);
    assert!(removed.message.contains("工作清单未改动"), "{}", removed.message);
    assert_eq!(removed.activity, "删除型号 · GT6/46 Pro（7 条）");
    assert!(book.models.iter().all(|model| model.id != "m9"));
    assert_eq!(book.total_items(), 215 - 2 - 7);

    let gone = apply_action(
        &mut book,
        &mut list,
        &json!({"action": "delete_model", "model": "GT6/46 Pro"}),
    )
    .expect("already deleted");
    assert!(!gone.changed);
    assert!(gone.message.starts_with("未删除："), "{}", gone.message);
    assert!(
        apply_action(&mut book, &mut list, &json!({"action": "delete_model"})).is_err()
    );
    assert_eq!(book.total_items(), 215 - 2 - 7);
    assert_eq!(book.models.len(), 26);
    assert_eq!(list, list_before);

    // 新参数 new_name 也做类型检查。
    let wrong_type = apply_action(
        &mut book,
        &mut list,
        &json!({"action": "rename_model", "model": "GT7/42", "new_name": 42}),
    );
    assert!(wrong_type.is_err());
}

/// 模糊口语任务：46 = 男款、41 = 女款、43 只出现在陶瓷款里（也是女款），
/// 以及「把 gt6男款 更换外屏价格换成75块钱」这种整句说法，都能落到正确的单条报价。
#[test]
fn colloquial_gender_size_and_ceramic_queries_resolve_to_the_right_row() {
    fn set_price(book: &mut QuoteBook, list: &mut String, query: &str, price: f64) -> ActionOutcome {
        apply_action(
            book,
            list,
            &json!({"action": "set_price", "query": query, "price": price}),
        )
        .expect("set_price should run")
    }
    fn fresh() -> QuoteBook {
        serde_json::from_str(include_str!("../data/quote-data.json")).expect("seed book must parse")
    }

    // 46 = 男款、41 = 女款：口语别名、空格/无空格、带完整型号再加款式词、整句改价指令。
    let mut book = fresh();
    let mut list = work_list();
    for (query, id, price) in [
        ("gt6男款 更换外屏", "m9-1", 71.0),
        ("gt6 男款 换外屏", "m9-1", 72.0),
        ("gt6男款换外屏", "m9-1", 73.0),
        ("GT6/46 男款 更换外屏", "m9-1", 74.0),
        ("把 gt6男款 更换外屏价格换成75块钱", "m9-1", 75.0),
        ("帮我吧gt6男款 更换外屏价格换成75块钱", "m9-1", 76.0),
        ("把GT6男款的更换外屏改成77元", "m9-1", 77.0),
        ("GT6/46的更换外屏", "m9-1", 78.0),
        ("gt6 46 换外屏", "m9-1", 79.0),
        ("gt6女款 更换外屏", "m10-1", 75.0),
        ("gt6 女款 换外屏", "m10-1", 76.0),
        ("gt6女款换外屏", "m10-1", 77.0),
        ("GT6/41 女款 更换外屏", "m10-1", 78.0),
        ("gt6 41 换外屏", "m10-1", 79.0),
        ("gt6女款 更换偏光外屏", "m10-2", 75.0),
        ("gt5男款 更换外屏", "m5-1", 75.0),
        ("gt5女款 更换外屏", "m6-1", 75.0),
        ("gt4男款 更换外屏", "m3-1", 75.0),
        ("gt4女款 更换外屏", "m4-1", 75.0),
        ("watch5男款 更换屏幕总成", "m16-1", 75.0),
    ] {
        let outcome = set_price(&mut book, &mut list, query, price);
        assert!(outcome.changed, "{query}: {}", outcome.message);
        assert!(outcome.message.starts_with("已改价："), "{query}: {}", outcome.message);
        assert!(!outcome.work_list_changed);
        assert_eq!(book.row(id).expect(id).price, price, "{query}");
    }
    assert_eq!(list, work_list(), "改价不应触碰工作清单");

    // 43 只出现在陶瓷款里（也是女款）：GT5Pro 的 43 / 陶瓷女款都指向 GT5Pro陶瓷款，
    // 而 /46、42 仍指向 GT5Pro 本体。
    let mut book = fresh();
    let mut list = work_list();
    for (query, id, price) in [
        ("gt5pro 43陶瓷 更换外屏", "m8-1", 121.0),
        ("gt5pro 43陶瓷款 更换外屏", "m8-1", 122.0),
        ("gt5pro/43 更换外屏", "m8-1", 123.0),
        ("gt5pro43陶瓷 更换外屏", "m8-1", 124.0),
        ("gt5pro 43 更换外屏", "m8-1", 125.0),
        ("gt5pro 陶瓷女款 更换外屏", "m8-1", 126.0),
        ("gt5pro陶瓷款 更换外屏", "m8-1", 127.0),
        ("gt5pro 43陶瓷款 更换屏幕总成", "m8-2", 186.0),
        ("gt5pro/43 更换屏幕总成", "m8-2", 187.0),
    ] {
        let outcome = set_price(&mut book, &mut list, query, price);
        assert!(outcome.changed, "{query}: {}", outcome.message);
        assert_eq!(book.row(id).expect(id).price, price, "{query}");
    }
    let plain = set_price(&mut book, &mut list, "gt5pro/46 更换中框组件", 66.0);
    assert!(plain.changed, "{}", plain.message);
    assert_eq!(book.row("m7-1").expect("m7-1").price, 66.0);
    let plain42 = set_price(&mut book, &mut list, "gt5pro 42 更换刻度圈", 36.0);
    assert!(plain42.changed, "{}", plain42.message);
    assert_eq!(book.row("m7-2").expect("m7-2").price, 36.0);

    // 该系列没有陶瓷款、或写法过于简略时：不硬套到别的型号、不写入，只给候选。
    let mut book = fresh();
    let mut list = work_list();
    for query in ["gt6 43陶瓷款 更换外屏", "gt6/43 更换外屏", "gt5 43 换外屏"] {
        let outcome = set_price(&mut book, &mut list, query, 75.0);
        assert!(!outcome.changed, "{query}: {}", outcome.message);
        assert!(outcome.message.starts_with("未修改："), "{query}: {}", outcome.message);
        assert!(outcome.message.contains("找不到这个型号"), "{query}: {}", outcome.message);
    }
    let generic = set_price(&mut book, &mut list, "43陶瓷款 更换外屏", 75.0);
    assert!(!generic.changed, "{}", generic.message);
    assert!(generic.message.contains("找不到这个型号"), "{}", generic.message);
    assert!(generic.message.contains("相近型号：GT5Pro陶瓷款"), "{}", generic.message);
    let no_ceramic = set_price(&mut book, &mut list, "gt5 43 换外屏", 75.0);
    assert!(no_ceramic.message.contains("GT5Pro陶瓷款"), "{}", no_ceramic.message);

    // 「外屏」「中框」这种两字简称会同时命中多条，返回相近候选但不写入。
    let vague = set_price(&mut book, &mut list, "gt6男款 外屏", 75.0);
    assert!(!vague.changed, "{}", vague.message);
    assert!(vague.message.contains("相近"), "{}", vague.message);
    assert!(vague.message.contains("更换外屏 ¥70"), "{}", vague.message);
    assert!(vague.message.contains("更换偏光外屏 ¥80"), "{}", vague.message);
    let vague_frame = set_price(&mut book, &mut list, "gt6男款 中框", 75.0);
    assert!(!vague_frame.changed, "{}", vague_frame.message);
    assert!(
        vague_frame.message.contains("自带中框组件")
            && vague_frame.message.contains("更换中框组件"),
        "{}",
        vague_frame.message
    );
    for (id, price) in [
        ("m9-1", 70.0),
        ("m9-2", 80.0),
        ("m9-4", 60.0),
        ("m9-8", 100.0),
        ("m10-1", 70.0),
        ("m8-1", 120.0),
        ("m7-1", 65.0),
    ] {
        assert_eq!(book.row(id).expect(id).price, price, "{id} 不应被改写");
    }

    // find 与核价走同一套别名：gt6女款 / 43陶瓷 / watch5男款 / 43陶瓷款 的提示。
    let book = fresh();
    assert!(find_markdown(&book, "gt6女款").starts_with("GT6/41（7 条）"));
    assert!(find_markdown(&book, "gt5pro 43陶瓷").starts_with("GT5Pro陶瓷款（9 条）"));
    assert!(find_markdown(&book, "gt5pro/43").starts_with("GT5Pro陶瓷款（9 条）"));
    assert!(find_markdown(&book, "watch5男款").starts_with("watch5/46（8 条）"));
    assert!(find_markdown(&book, "gt5pro/46").starts_with("GT5Pro（14 条）"));
    assert!(find_markdown(&book, "43陶瓷款 更换外屏").contains("相近型号：GT5Pro陶瓷款"));
    for (line, model, item, amount) in [
        ("gt6男款 0859 更换外屏", "GT6/46", "更换外屏", 70.0),
        ("gt6女款 0859 更换外屏", "GT6/41", "更换外屏", 70.0),
        ("gt5pro 43陶瓷款 0859 更换外屏", "GT5Pro陶瓷款", "更换外屏", 120.0),
        ("gt5pro/43 0859 更换屏幕总成", "GT5Pro陶瓷款", "更换屏幕总成", 185.0),
        ("watch5男款 0859 更换屏幕总成", "watch5/46", "更换屏幕总成", 135.0),
    ] {
        let result = quote_result(&book, line);
        assert!(result.pending.is_empty(), "{line}: {:?}", result.pending);
        assert_eq!(result.confirmed.len(), 1, "{line}");
        let confirmed = &result.confirmed[0];
        assert_eq!(confirmed.model_name, model, "{line}");
        assert_eq!(confirmed.items[0].name, item, "{line}");
        assert_eq!(result.total, amount, "{line}");
    }

    // update_item / delete_item / rename_model / delete_model 走同一套模糊解析。
    let mut book = fresh();
    let mut list = work_list();
    let updated = apply_action(
        &mut book,
        &mut list,
        &json!({"action": "update_item", "query": "gt6男款 更换外屏", "price": 72}),
    )
    .expect("update via alias");
    assert!(updated.changed, "{}", updated.message);
    assert_eq!(book.row("m9-1").expect("m9-1").price, 72.0);

    let deleted = apply_action(
        &mut book,
        &mut list,
        &json!({"action": "delete_item", "query": "gt6女款 更换偏光外屏"}),
    )
    .expect("delete via alias");
    assert!(deleted.changed, "{}", deleted.message);
    assert!(book.row("m10-2").is_none());
    assert_eq!(list, work_list());

    let renamed = apply_action(
        &mut book,
        &mut list,
        &json!({"action": "rename_model", "model": "gt5pro 43陶瓷", "new_name": "GT5Pro陶瓷女款"}),
    )
    .expect("rename via derived alias");
    assert!(renamed.changed, "{}", renamed.message);
    assert_eq!(
        book.models
            .iter()
            .find(|model| model.id == "m8")
            .expect("m8")
            .name,
        "GT5Pro陶瓷女款"
    );
    let removed = apply_action(
        &mut book,
        &mut list,
        &json!({"action": "delete_model", "model": "watch5男款"}),
    )
    .expect("delete model via derived alias");
    assert!(removed.changed, "{}", removed.message);
    assert!(book.models.iter().all(|model| model.id != "m16"));
}
