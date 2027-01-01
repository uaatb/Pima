//! Integration tests for local persistence and shared backend state.
//!
//! Every test creates its own temporary data directory; the real
//! `D:\agent\data` seed files are only read (via `include_str!`) and never
//! modified.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use quote_agent::quote::{AddItemInput, QuoteBook, QuoteResult, quote_result};
use quote_agent::service::{
    AppConfig, AppPaths, Backend, ChatMessage, LayoutPrefs, Session, ToolActivity, default_session,
    derive_title, effort_label, is_deepseek_endpoint, migrate_model_alias, new_id,
    normalize_reasoning_effort, now_string,
};
use quote_agent::usage::TokenUsage;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new() -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let serial = COUNTER.fetch_add(1, Ordering::SeqCst);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "quote-agent-service-test-{}-{}-{}",
            std::process::id(),
            nanos,
            serial
        ));
        fs::create_dir_all(&path).expect("create temporary test directory");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn fresh_backend() -> (TempDir, Backend) {
    let temp = TempDir::new();
    let paths = AppPaths::from_data_dir(temp.path().join("data"));
    let backend = Backend::open(paths).expect("open seeded backend");
    (temp, backend)
}

fn read_book(path: &Path) -> QuoteBook {
    let raw = fs::read_to_string(path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    serde_json::from_str(&raw).unwrap_or_else(|error| panic!("parse {}: {error}", path.display()))
}

/// `QuoteResult` intentionally does not implement `Serialize`/`PartialEq`, so
/// compare its full observable content field by field.
fn assert_same_quote(actual: &QuoteResult, expected: &QuoteResult) {
    assert_eq!(actual.total, expected.total, "quote totals differ");
    assert_eq!(actual.markdown, expected.markdown, "owner markdown differs");
    assert_eq!(
        actual.customer_markdown, expected.customer_markdown,
        "customer markdown differs"
    );
    assert_eq!(actual.confirmed.len(), expected.confirmed.len(), "confirmed counts differ");
    assert_eq!(actual.pending.len(), expected.pending.len(), "pending counts differ");
    for (left, right) in actual.confirmed.iter().zip(expected.confirmed.iter()) {
        assert_eq!(left.line_no, right.line_no);
        assert_eq!(left.raw, right.raw);
        assert_eq!(left.serial, right.serial);
        assert_eq!(left.model_id, right.model_id);
        assert_eq!(left.model_name, right.model_name);
        assert_eq!(left.display_name, right.display_name);
        assert_eq!(left.color, right.color);
        assert_eq!(left.repair_text, right.repair_text);
        assert_eq!(left.items, right.items, "confirmed line items differ");
        assert_eq!(left.amount, right.amount);
        assert_eq!(left.catalog_sum, right.catalog_sum);
    }
    for (left, right) in actual.pending.iter().zip(expected.pending.iter()) {
        assert_eq!(left.line_no, right.line_no);
        assert_eq!(left.raw, right.raw);
        assert_eq!(left.serial, right.serial);
        assert_eq!(left.reason, right.reason);
    }
}

/// Names of leftover atomic-write temp files in `dir`.
fn temp_files(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| name.starts_with('.') && name.ends_with(".tmp"))
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

fn add_input(
    model: &str,
    item: &str,
    color: &str,
    remark: &str,
    category: &str,
    price: f64,
) -> AddItemInput {
    AddItemInput {
        model: model.to_string(),
        item: item.to_string(),
        color: color.to_string(),
        remark: remark.to_string(),
        category: category.to_string(),
        price,
    }
}

// Environment helper (only used by tests that depend on environment variables).
static ENV_LOCK: Mutex<()> = Mutex::new(());

struct EnvScope {
    saved: Vec<(&'static str, Option<OsString>)>,
    _lock: MutexGuard<'static, ()>,
}

impl EnvScope {
    fn new(keys: &[&'static str]) -> Self {
        let lock = ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut saved = Vec::new();
        for key in keys {
            saved.push((*key, std::env::var_os(key)));
            // SAFETY: ENV_LOCK is held for the whole mutation window in this
            // test binary; no other test mutates these variables.
            unsafe {
                std::env::remove_var(key);
            }
        }
        Self { saved, _lock: lock }
    }

    fn set(&self, key: &str, value: &str) {
        // SAFETY: see `EnvScope::new`; the lock is held by `self`.
        unsafe {
            std::env::set_var(key, value);
        }
    }
}

impl Drop for EnvScope {
    fn drop(&mut self) {
        for (key, value) in &self.saved {
            // SAFETY: `_lock` is dropped after this function returns, so the
            // environment guard is still held while restoring.
            unsafe {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Opening, seeding and quoting
// ---------------------------------------------------------------------------

#[test]
fn open_seeds_data_from_embedded_defaults() {
    let (temp, backend) = fresh_backend();
    let data_dir = temp.path().join("data");

    // Path layout.
    assert_eq!(backend.paths.root, temp.path());
    assert_eq!(backend.paths.data_dir, data_dir);
    assert_eq!(backend.paths.book_file, data_dir.join("quote-data.json"));
    assert_eq!(backend.paths.work_list_file, data_dir.join("work-list.txt"));
    assert_eq!(backend.paths.sessions_file, data_dir.join("sessions.json"));
    assert_eq!(backend.paths.config_file, data_dir.join("config.json"));
    assert_eq!(backend.paths.backup_dir, data_dir.join("backups"));
    assert!(backend.paths.backup_dir.is_dir(), "backup directory must exist");

    // Seed files are copied verbatim the first time.
    assert_eq!(
        fs::read_to_string(&backend.paths.book_file).expect("seeded book file"),
        include_str!("../data/quote-data.json")
    );
    assert_eq!(
        backend.work_list(),
        include_str!("../data/work-list.txt"),
        "seeded work list must match the embedded default"
    );

    // Seed book counts from real data: 28 models / 215 items.
    let book = backend.book_snapshot();
    assert_eq!(book.version, 1);
    assert_eq!(book.models.len(), 28);
    assert_eq!(book.total_items(), 215);
    assert_eq!(book.categories.len(), 6);
    assert!(book.categories.contains(&"GT系列".to_string()));
    assert_eq!(book.models.last().expect("last model").name, "GT7/42");
    let row = book.row("m9-8").expect("m9-8 exists in seed data");
    assert_eq!(row.model_id, "m9");
    assert_eq!(row.model_name, "GT6/46");
    assert_eq!(row.category, "GT系列");
    assert_eq!(row.repair_item, "更换中框组件");
    assert_eq!(row.color, "银色");
    assert_eq!(row.price, 100.0);
    assert_eq!(book.row("  m9-8  ").expect("row trims ids").price, 100.0);

    // Current quote is wired to the seed book + seed work list.
    let quoted = backend.quote_current();
    let expected = quote_result(&book, include_str!("../data/work-list.txt"));
    assert_same_quote(&quoted, &expected);
    assert!(quoted.total > 0.0, "seed list should quote to a positive total");
    assert!(!quoted.markdown.trim().is_empty());
    assert!(!quoted.customer_markdown.trim().is_empty());
    assert!(
        quoted.customer_markdown.contains("Kemagic") || quoted.customer_markdown.contains("报价"),
        "customer markdown should look like a quote: {}",
        quoted.customer_markdown
    );

    // Fresh data dir: no backups, default config, no sessions.
    assert!(backend.backup_files().is_empty());
    assert_eq!(backend.config(), AppConfig::default());
    assert!(backend.load_sessions().is_empty());
    assert!(temp_files(&data_dir).is_empty());
}

#[test]
fn from_data_dir_layout_and_discover() {
    let temp = TempDir::new();

    // A directory literally named `data` uses its parent as root.
    let data_dir = temp.path().join("data");
    let paths = AppPaths::from_data_dir(&data_dir);
    assert_eq!(paths.root, temp.path());
    assert_eq!(paths.data_dir, data_dir);
    assert_eq!(paths.backup_dir, data_dir.join("backups"));
    assert_eq!(paths.book_file, data_dir.join("quote-data.json"));
    assert_eq!(paths.work_list_file, data_dir.join("work-list.txt"));
    assert_eq!(paths.sessions_file, data_dir.join("sessions.json"));
    assert_eq!(paths.config_file, data_dir.join("config.json"));
    assert!(!data_dir.exists(), "from_data_dir must not create directories");

    // A custom directory name is its own root.
    let custom = temp.path().join("my-quote-data");
    let custom_paths = AppPaths::from_data_dir(&custom);
    assert_eq!(custom_paths.root, custom);
    assert_eq!(custom_paths.backup_dir, custom.join("backups"));

    // A bare relative `data` keeps itself as root (no empty parent).
    let bare = AppPaths::from_data_dir("data");
    assert_eq!(bare.root, PathBuf::from("data"));
    assert_eq!(bare.data_dir, PathBuf::from("data"));

    // QUOTE_AGENT_DATA_DIR overrides discovery and discover() never creates it.
    let original = std::env::var_os("QUOTE_AGENT_DATA_DIR");
    {
        let env = EnvScope::new(&["QUOTE_AGENT_DATA_DIR"]);
        let override_dir = temp.path().join("discover-target");
        env.set("QUOTE_AGENT_DATA_DIR", override_dir.to_str().expect("utf-8 temp path"));
        let found = AppPaths::discover();
        assert_eq!(found.data_dir, override_dir);
        assert_eq!(found.book_file, override_dir.join("quote-data.json"));
        assert_eq!(found.work_list_file, override_dir.join("work-list.txt"));
        assert_eq!(found.backup_dir, override_dir.join("backups"));
        assert!(!override_dir.exists(), "discover() must not create directories");
        assert_eq!(found.root, override_dir);
    }
    if original.is_none() {
        // Without the override the fallback is still a directory named `data`.
        let fallback = AppPaths::discover();
        assert_eq!(
            fallback.data_dir.file_name().and_then(|name| name.to_str()),
            Some("data")
        );
        assert_eq!(fallback.book_file, fallback.data_dir.join("quote-data.json"));
        let cwd_data = std::env::current_dir().map(|cwd| cwd.join("data"));
        if let Ok(cwd_data) = cwd_data {
            if cwd_data.is_dir() {
                // This crate is tested from the project root, where data/ exists.
                assert_eq!(fallback.data_dir, cwd_data);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// set_price
// ---------------------------------------------------------------------------

#[test]
fn set_price_persists_backup_and_reopen_sees_it() {
    let (_temp, backend) = fresh_backend();
    let book_path = backend.paths.book_file.clone();

    let change = backend.set_price("m9-8", 80.0).expect("set price m9-8");
    assert_eq!(change.row.item_id, "m9-8");
    assert_eq!(change.row.model_name, "GT6/46");
    assert_eq!(change.old_price, 100.0);
    assert_eq!(change.new_price, 80.0);
    assert_eq!(change.row.price, 80.0);
    assert!(change.message.starts_with("已改价："), "{}", change.message);
    assert!(change.message.contains("80"), "{}", change.message);

    // Memory, disk and prettiness.
    assert_eq!(backend.book_snapshot().row("m9-8").expect("m9-8").price, 80.0);
    let raw = fs::read_to_string(&book_path).expect("read book");
    assert!(raw.ends_with('\n'), "book file must end with a newline");
    assert!(
        raw.contains("\n  \"models\": ["),
        "book file must be pretty-printed JSON"
    );
    assert!(raw.contains("GT6/46"), "Chinese text should stay literal UTF-8");
    assert!(!raw.contains("\\u"), "no \\uXXXX escapes expected in book file");
    assert_eq!(read_book(&book_path).row("m9-8").expect("disk m9-8").price, 80.0);
    assert!(temp_files(&backend.paths.data_dir).is_empty());

    // Exactly one backup, holding the pre-change book.
    let backups = backend.backup_files();
    assert_eq!(backups.len(), 1);
    assert!(
        backups[0].starts_with("quote-data-") && backups[0].ends_with(".json"),
        "unexpected backup name: {}",
        backups[0]
    );
    let backup_book = read_book(&backend.paths.backup_dir.join(&backups[0]));
    assert_eq!(backup_book.row("m9-8").expect("backup m9-8").price, 100.0);
    assert_eq!(backup_book.models.len(), 28);
    assert_eq!(backup_book.total_items(), 215);

    // A fresh backend on the same paths sees the persisted change.
    let reopened = Backend::open(backend.paths.clone()).expect("reopen backend");
    assert_eq!(reopened.book_snapshot().row("m9-8").expect("m9-8").price, 80.0);

    // Setting the same price is a no-op: Ok, "未修改", no write, no backup.
    let disk_before = fs::read(&book_path).expect("book bytes");
    let same = backend.set_price("m9-8", 80.0).expect("same price is Ok");
    assert_eq!(same.old_price, 80.0);
    assert_eq!(same.new_price, 80.0);
    assert!(same.message.starts_with("未修改："), "{}", same.message);
    assert_eq!(fs::read(&book_path).expect("book bytes"), disk_before);
    assert_eq!(backend.backup_files().len(), 1);

    // Rapid consecutive changes keep distinct backup files (same-second names
    // get -1 / -2 suffixes) and newest-first ordering reflects the latest one.
    backend.set_price("m9-8", 81.0).expect("change to 81");
    backend.set_price("m9-8", 82.0).expect("change to 82");
    let backups = backend.backup_files();
    assert_eq!(backups.len(), 3, "one backup per effective change");
    let unique: HashSet<&String> = backups.iter().collect();
    assert_eq!(unique.len(), 3, "backup names must be unique: {backups:?}");
    for name in &backups {
        assert!(
            name.starts_with("quote-data-") && name.ends_with(".json"),
            "unexpected backup name: {name}"
        );
    }
    // Newest backup holds the state before the latest change (81.0).
    let newest = read_book(&backend.paths.backup_dir.join(&backups[0]));
    assert_eq!(newest.row("m9-8").expect("newest backup m9-8").price, 81.0);
    let oldest = read_book(&backend.paths.backup_dir.join(&backups[2]));
    assert_eq!(oldest.row("m9-8").expect("oldest backup m9-8").price, 100.0);
    assert_eq!(read_book(&book_path).row("m9-8").expect("disk m9-8").price, 82.0);
}

#[test]
fn set_price_rejects_invalid_prices_and_unknown_ids_without_side_effects() {
    let (_temp, backend) = fresh_backend();
    let book_path = backend.paths.book_file.clone();
    let before = fs::read(&book_path).expect("book baseline");

    for bad_price in [0.0, -1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 0.001] {
        let error = backend
            .set_price("m9-8", bad_price)
            .expect_err("invalid price must be rejected");
        assert_eq!(error, "price 必须是大于 0 的数字。", "for price {bad_price}");
        assert_eq!(
            backend.book_snapshot().row("m9-8").expect("m9-8").price,
            100.0,
            "invalid price must not change memory"
        );
        assert_eq!(fs::read(&book_path).expect("book bytes"), before);
        assert!(backend.backup_files().is_empty());
        assert!(temp_files(&backend.paths.data_dir).is_empty());
    }

    // Unknown id: error, still nothing modified or backed up.
    let error = backend
        .set_price("does-not-exist", 80.0)
        .expect_err("unknown id must be rejected");
    assert!(!error.is_empty());
    assert_eq!(backend.book_snapshot().row("m9-8").expect("m9-8").price, 100.0);
    assert_eq!(fs::read(&book_path).expect("book bytes"), before);
    assert!(backend.backup_files().is_empty());
    assert!(temp_files(&backend.paths.data_dir).is_empty());

    // A price with more than two decimals is rounded before storage.
    let change = backend.set_price("m9-8", 80.556).expect("rounds to 80.56");
    assert_eq!(change.new_price, 80.56);
    assert!((change.row.price - 80.56).abs() < 1e-9, "{}", change.row.price);
    assert!((read_book(&book_path).row("m9-8").expect("m9-8").price - 80.56).abs() < 1e-9);
}

// ---------------------------------------------------------------------------
// update_item
// ---------------------------------------------------------------------------

#[test]
fn update_item_persists_all_fields_and_rejects_bad_edits() {
    let (_temp, backend) = fresh_backend();
    let book_path = backend.paths.book_file.clone();

    let row = backend
        .update_item("m9-8", "更换中框组件", "银色", "含手工费", 95.556)
        .expect("update m9-8");
    assert_eq!(row.item_id, "m9-8");
    assert_eq!(row.model_id, "m9");
    assert_eq!(row.model_name, "GT6/46");
    assert_eq!(row.category, "GT系列");
    assert_eq!(row.repair_item, "更换中框组件");
    assert_eq!(row.color, "银色");
    assert_eq!(row.remark, "含手工费");
    assert!(
        (row.price - 95.56).abs() < 1e-9,
        "price should be rounded to 2 decimals, got {}",
        row.price
    );

    let memory = backend.book_snapshot().row("m9-8").expect("m9-8 in memory");
    assert_eq!(memory.remark, "含手工费");
    assert!((memory.price - 95.56).abs() < 1e-9);
    let disk = read_book(&book_path);
    let disk_row = disk.row("m9-8").expect("m9-8 on disk");
    assert_eq!(disk_row.remark, "含手工费");
    assert!((disk_row.price - 95.56).abs() < 1e-9);
    assert_eq!(disk.models.len(), 28);
    assert_eq!(disk.total_items(), 215);
    assert_eq!(backend.backup_files().len(), 1);
    let backup = read_book(&backend.paths.backup_dir.join(&backend.backup_files()[0]));
    assert_eq!(backup.row("m9-8").expect("m9-8 in backup").remark, "");
    assert_eq!(backup.row("m9-8").expect("m9-8 in backup").price, 100.0);

    // Failed edits leave memory, disk and backups untouched.
    let bytes_after_update = fs::read(&book_path).expect("book bytes");
    let backups_after_update = backend.backup_files().len();

    let error = backend
        .update_item("m9-8", "   ", "银色", "", 80.0)
        .expect_err("blank repair item must be rejected");
    assert!(!error.is_empty());
    let error = backend
        .update_item("m9-8", "更换中框组件", "银色", "", 0.0)
        .expect_err("invalid price must be rejected");
    assert_eq!(error, "price 必须是大于 0 的数字。");
    let error = backend
        .update_item("missing-id", "更换外屏", "", "", 50.0)
        .expect_err("unknown id must be rejected");
    assert!(!error.is_empty());

    // m9-1 -> (更换屏幕总成, no color) collides with m9-3 in the same model.
    let error = backend
        .update_item("m9-1", "更换屏幕总成", "", "", 70.0)
        .expect_err("duplicate repair_item + color must be rejected");
    assert!(!error.is_empty());

    assert_eq!(fs::read(&book_path).expect("book bytes"), bytes_after_update);
    assert_eq!(backend.backup_files().len(), backups_after_update);
    assert!(temp_files(&backend.paths.data_dir).is_empty());
    let memory = backend.book_snapshot();
    assert_eq!(memory.row("m9-8").expect("m9-8").remark, "含手工费");
    assert_eq!(memory.row("m9-1").expect("m9-1").repair_item, "更换外屏");
    assert_eq!(memory.row("m9-1").expect("m9-1").price, 70.0);
    assert_eq!(memory.total_items(), 215);

    // The update survives a reopen.
    let reopened = Backend::open(backend.paths.clone()).expect("reopen backend");
    assert_eq!(reopened.book_snapshot().row("m9-8").expect("m9-8").remark, "含手工费");
    assert!((reopened.book_snapshot().row("m9-8").expect("m9-8").price - 95.56).abs() < 1e-9);
}

// ---------------------------------------------------------------------------
// delete_item
// ---------------------------------------------------------------------------

#[test]
fn delete_item_persists_backup_and_reopen() {
    let (_temp, backend) = fresh_backend();
    let book_path = backend.paths.book_file.clone();

    let deleted = backend.delete_item(" m9-8 ").expect("delete m9-8");
    assert_eq!(deleted.row.item_id, "m9-8");
    assert_eq!(deleted.row.model_id, "m9");
    assert_eq!(deleted.row.model_name, "GT6/46");
    assert_eq!(deleted.row.repair_item, "更换中框组件");
    assert_eq!(deleted.row.price, 100.0);
    assert!(!deleted.removed_model);

    let memory = backend.book_snapshot();
    assert!(memory.row("m9-8").is_none());
    assert_eq!(memory.total_items(), 214);
    assert_eq!(memory.models.len(), 28);
    let disk = read_book(&book_path);
    assert!(disk.row("m9-8").is_none());
    assert_eq!(disk.total_items(), 214);
    assert_eq!(disk.models.len(), 28);

    assert_eq!(backend.backup_files().len(), 1);
    let backup = read_book(&backend.paths.backup_dir.join(&backend.backup_files()[0]));
    assert_eq!(backup.total_items(), 215);
    assert_eq!(backup.row("m9-8").expect("m9-8 in backup").price, 100.0);

    // Failed deletions leave memory, disk and backups untouched.
    let bytes_after_delete = fs::read(&book_path).expect("book bytes");
    let backups_after_delete = backend.backup_files().len();
    let error = backend.delete_item("m9-8").expect_err("already deleted");
    assert!(error.contains("找不到条目 id"), "{error}");
    let error = backend.delete_item("   ").expect_err("blank id must be rejected");
    assert!(error.contains("缺少条目 id"), "{error}");
    assert_eq!(fs::read(&book_path).expect("book bytes"), bytes_after_delete);
    assert_eq!(backend.backup_files().len(), backups_after_delete);
    assert!(temp_files(&backend.paths.data_dir).is_empty());
    assert_eq!(backend.book_snapshot().total_items(), 214);

    // GT7/42 has a single item; deleting it also removes the empty model.
    let last = backend.delete_item("m28-1").expect("delete last item");
    assert!(last.removed_model);
    assert_eq!(last.row.model_name, "GT7/42");
    assert_eq!(backend.book_snapshot().total_items(), 213);
    assert_eq!(backend.book_snapshot().models.len(), 27);
    assert!(backend.book_snapshot().models.iter().all(|model| model.id != "m28"));
    let disk = read_book(&book_path);
    assert_eq!(disk.total_items(), 213);
    assert_eq!(disk.models.len(), 27);
    assert!(disk.models.iter().all(|model| model.id != "m28"));
    assert_eq!(backend.backup_files().len(), 2);

    let reopened = Backend::open(backend.paths.clone()).expect("reopen backend");
    let reopened_book = reopened.book_snapshot();
    assert_eq!(reopened_book.total_items(), 213);
    assert_eq!(reopened_book.models.len(), 27);
    assert!(reopened_book.row("m9-8").is_none());
    assert!(reopened_book.row("m28-1").is_none());
}

#[test]
fn rename_and_delete_model_persist_backup_and_reopen() {
    let (_temp, backend) = fresh_backend();
    let book_path = backend.paths.book_file.clone();

    let renamed = backend
        .rename_model("gt6 男款", "GT6/46 2026款")
        .expect("rename m9");
    assert_eq!(renamed.model_id, "m9");
    assert_eq!(renamed.old_name, "GT6/46");
    assert_eq!(renamed.new_name, "GT6/46 2026款");
    assert_eq!(renamed.item_count, 8);

    let memory = backend.book_snapshot();
    let model = memory.models.iter().find(|m| m.id == "m9").expect("m9");
    assert_eq!(model.name, "GT6/46 2026款");
    assert_eq!(model.items.len(), 8);
    assert_eq!(model.category, "GT系列");
    assert_eq!(memory.total_items(), 215);
    let disk = read_book(&book_path);
    assert_eq!(
        disk.models.iter().find(|m| m.id == "m9").expect("disk m9").name,
        "GT6/46 2026款"
    );
    assert_eq!(disk.total_items(), 215);
    assert_eq!(backend.backup_files().len(), 1);
    let backup = read_book(&backend.paths.backup_dir.join(&backend.backup_files()[0]));
    assert_eq!(
        backup.models.iter().find(|m| m.id == "m9").expect("backup m9").name,
        "GT6/46"
    );

    // Same-name rename is a no-op: file bytes and backups stay identical.
    let bytes_after_rename = fs::read(&book_path).expect("book bytes");
    let same = backend.rename_model("m9", "GT6/46 2026款").expect("same name");
    assert_eq!(same.old_name, same.new_name);
    assert_eq!(fs::read(&book_path).expect("book bytes"), bytes_after_rename);

    // Failed renames leave memory, disk and backups untouched.
    let backup_count = backend.backup_files().len();
    let conflict = backend.rename_model("m9", "GT7/42").expect_err("duplicate name");
    assert!(conflict.contains("已存在"), "{conflict}");
    let blank = backend.rename_model("m9", "   ").expect_err("blank name");
    assert!(blank.contains("不能为空"), "{blank}");
    let missing = backend.rename_model("不存在的型号", "新名字").expect_err("missing model");
    assert!(missing.contains("找不到型号"), "{missing}");
    assert_eq!(fs::read(&book_path).expect("book bytes"), bytes_after_rename);
    assert_eq!(backend.backup_files().len(), backup_count);
    assert!(temp_files(&backend.paths.data_dir).is_empty());
    assert_eq!(backend.book_snapshot().total_items(), 215);

    // Deleting a model removes all of its items and persists through commit_book.
    let deleted = backend.delete_model("GT6/46 2026款").expect("delete m9");
    assert_eq!(deleted.model.id, "m9");
    assert_eq!(deleted.removed_items, 8);
    assert_eq!(deleted.remaining_models, 27);
    let memory = backend.book_snapshot();
    assert_eq!(memory.models.len(), 27);
    assert_eq!(memory.total_items(), 207);
    assert!(memory.row("m9-8").is_none());
    let disk = read_book(&book_path);
    assert_eq!(disk.models.len(), 27);
    assert_eq!(disk.total_items(), 207);
    assert_eq!(backend.backup_files().len(), backup_count + 1);
    let backup = read_book(&backend.paths.backup_dir.join(&backend.backup_files()[0]));
    assert_eq!(backup.total_items(), 215);
    assert!(backup.models.iter().any(|m| m.id == "m9"));
    assert!(temp_files(&backend.paths.data_dir).is_empty());

    // Failed delete: unknown model leaves everything untouched.
    let bytes_after_delete = fs::read(&book_path).expect("book bytes");
    let backups_after_delete = backend.backup_files().len();
    let error = backend.delete_model("m9").expect_err("already deleted");
    assert!(error.contains("找不到型号"), "{error}");
    assert_eq!(fs::read(&book_path).expect("book bytes"), bytes_after_delete);
    assert_eq!(backend.backup_files().len(), backups_after_delete);

    // Reopening sees the same book.
    let reopened = Backend::open(backend.paths.clone()).expect("reopen backend");
    let reopened_book = reopened.book_snapshot();
    assert_eq!(reopened_book.models.len(), 27);
    assert_eq!(reopened_book.total_items(), 207);
    assert!(reopened_book.row("m9-8").is_none());
}

// ---------------------------------------------------------------------------
// add_item
// ---------------------------------------------------------------------------

#[test]
fn add_item_creates_models_categories_and_items() {
    let (_temp, backend) = fresh_backend();
    let book_path = backend.paths.book_file.clone();

    // ---- New model in an existing category ------------------------------
    let outcome = backend
        .add_item(add_input("GT9/49", "更换外屏", "黑色", "测试备注", "GT系列", 88.8))
        .expect("add new model in existing category");
    assert!(outcome.created_model, "a brand new model must be reported");
    assert_eq!(outcome.model_name, "GT9/49");
    assert_eq!(outcome.model_id, "m29", "next model id after m28");
    assert_eq!(outcome.item.id, "m29-1");
    assert_eq!(outcome.item.repair_item, "更换外屏");
    assert_eq!(outcome.item.color, "黑色");
    assert_eq!(outcome.item.remark, "测试备注");
    assert!((outcome.item.price - 88.8).abs() < 1e-9);

    let book = backend.book_snapshot();
    assert_eq!(book.models.len(), 29);
    assert_eq!(book.total_items(), 216);
    assert_eq!(
        book.categories.len(),
        6,
        "an existing category must not be appended twice"
    );
    let model = book.models.iter().find(|model| model.id == "m29").expect("new model");
    assert_eq!(model.name, "GT9/49");
    assert_eq!(model.category, "GT系列");
    assert_eq!(model.order, 28);
    assert_eq!(model.items.len(), 1);
    assert_eq!(model.items[0].id, "m29-1");
    assert_eq!(model.items[0].remark, "测试备注");
    assert_eq!(book.models.last().expect("last model").id, "m29");

    let disk = read_book(&book_path);
    assert_eq!(disk.models.len(), 29);
    assert_eq!(disk.total_items(), 216);
    assert!(disk.models.iter().any(|model| model.id == "m29"));
    assert_eq!(backend.backup_files().len(), 1);
    let backup = read_book(&backend.paths.backup_dir.join(&backend.backup_files()[0]));
    assert_eq!(backup.models.len(), 28, "backup holds the pre-add book");
    assert_eq!(backup.total_items(), 215);
    let raw = fs::read_to_string(&book_path).expect("book raw");
    assert!(raw.ends_with('\n'));
    assert!(raw.contains("GT9/49"), "new model name stored as literal UTF-8");
    assert!(!raw.contains("\\u"));

    // Reopen: the new model is really persisted.
    let reopened = Backend::open(backend.paths.clone()).expect("reopen backend");
    assert_eq!(reopened.book_snapshot().models.len(), 29);
    assert_eq!(reopened.book_snapshot().total_items(), 216);
    assert!(reopened.book_snapshot().models.iter().any(|model| model.id == "m29"));

    // ---- New model in a brand-new category ------------------------------
    let outcome = backend
        .add_item(add_input("GTX/99", "更换外屏", "", "", "测试系列", 66.0))
        .expect("add new model in new category");
    assert!(outcome.created_model);
    assert_eq!(outcome.model_name, "GTX/99");
    assert_eq!(outcome.model_id, "m30");
    assert_eq!(outcome.item.id, "m30-1");
    let book = backend.book_snapshot();
    assert_eq!(book.models.len(), 30);
    assert_eq!(book.total_items(), 217);
    assert_eq!(book.categories.len(), 7);
    assert!(book.categories.contains(&"测试系列".to_string()));
    let disk = read_book(&book_path);
    assert_eq!(disk.categories.last().map(String::as_str), Some("测试系列"));
    assert_eq!(disk.models.len(), 30);
    assert_eq!(disk.total_items(), 217);
    assert_eq!(backend.backup_files().len(), 2);

    // ---- New item on an existing model (no category needed) -------------
    let outcome = backend
        .add_item(add_input("GT6/46", "更换外屏", "黑色", "", "", 70.0))
        .expect("add item to existing model");
    assert!(!outcome.created_model);
    assert_eq!(outcome.model_name, "GT6/46");
    assert_eq!(outcome.model_id, "m9");
    assert_eq!(outcome.item.id, "m9-9", "next item id after m9-8");
    assert_eq!(outcome.item.color, "黑色");
    let book = backend.book_snapshot();
    assert_eq!(book.models.len(), 30);
    assert_eq!(book.total_items(), 218);
    assert_eq!(book.categories.len(), 7);
    let m9 = book.models.iter().find(|model| model.id == "m9").expect("m9");
    assert_eq!(m9.items.len(), 9);
    assert_eq!(m9.items.last().expect("last m9 item").id, "m9-9");
    assert_eq!(read_book(&book_path).total_items(), 218);
    assert_eq!(backend.backup_files().len(), 3);

    // ---- Business rejections are Err for the UI path and change nothing --
    let bytes = fs::read(&book_path).expect("book bytes");
    let backups = backend.backup_files().len();

    let error = backend
        .add_item(add_input("GT6/46", "更换外屏", "黑色", "", "", 70.0))
        .expect_err("duplicate item + color must be rejected");
    assert!(error.starts_with("未新增："), "{error}");
    let error = backend
        .add_item(add_input("全新未知型号Z", "更换外屏", "", "", "", 50.0))
        .expect_err("a new model needs a category");
    assert!(error.starts_with("未新增："), "{error}");
    assert!(error.contains("category"), "error should mention category: {error}");
    let error = backend
        .add_item(add_input("GT6/46", "更换外屏", "黑色", "", "", 0.0))
        .expect_err("invalid price must be rejected");
    assert!(!error.is_empty());
    let error = backend
        .add_item(add_input("GT6/46", "", "", "", "", 50.0))
        .expect_err("blank item must be rejected");
    assert!(!error.is_empty());

    assert_eq!(fs::read(&book_path).expect("book bytes"), bytes);
    assert_eq!(backend.backup_files().len(), backups);
    assert_eq!(backend.book_snapshot().total_items(), 218);
    assert_eq!(backend.book_snapshot().models.len(), 30);
    assert!(temp_files(&backend.paths.data_dir).is_empty());
}

// ---------------------------------------------------------------------------
// Backup retention
// ---------------------------------------------------------------------------

#[test]
fn backup_retention_keeps_only_the_newest_30_matching_files() {
    let (_temp, backend) = fresh_backend();
    let backup_dir = backend.paths.backup_dir.clone();
    fs::create_dir_all(&backup_dir).expect("create backup dir");

    // 35 older backups that all share one timestamp: base + -1 ... -34.
    fs::write(backup_dir.join("quote-data-20260101-000000.json"), "{}").expect("write backup");
    for index in 1..=34 {
        fs::write(
            backup_dir.join(format!("quote-data-20260101-000000-{index}.json")),
            "{}",
        )
        .expect("write backup");
    }
    // Files that do not match the backup naming pattern are ignored and kept.
    fs::write(backup_dir.join("notes.txt"), "keep me").expect("write notes");
    fs::write(backup_dir.join("quote-data-bad.json"), "keep me too").expect("write bad");

    let listed = backend.backup_files();
    assert_eq!(listed.len(), 35);
    assert_eq!(listed[0], "quote-data-20260101-000000-34.json");
    assert_eq!(listed[34], "quote-data-20260101-000000.json");

    backend.set_price("m9-8", 80.0).expect("change creates one backup");
    let listed = backend.backup_files();
    assert_eq!(listed.len(), 30, "only the newest 30 backups are kept");

    // 36 total (35 old + 1 new) -> the six oldest (-0 base through -5) go.
    assert!(!backup_dir.join("quote-data-20260101-000000.json").exists());
    for index in 1..=5 {
        assert!(
            !backup_dir
                .join(format!("quote-data-20260101-000000-{index}.json"))
                .exists(),
            "old backup -{index} should have been pruned"
        );
    }
    for index in 6..=34 {
        assert!(
            backup_dir
                .join(format!("quote-data-20260101-000000-{index}.json"))
                .exists(),
            "newer backup -{index} should be kept"
        );
    }
    assert_eq!(fs::read_to_string(backup_dir.join("notes.txt")).expect("notes"), "keep me");
    assert_eq!(
        fs::read_to_string(backup_dir.join("quote-data-bad.json")).expect("bad"),
        "keep me too"
    );

    // Today's backup is the newest entry and contains the pre-change book.
    let newest = listed
        .iter()
        .find(|name| !name.starts_with("quote-data-20260101-000000"))
        .expect("today's backup present");
    assert_eq!(&listed[0], newest, "newest backup must be listed first");
    assert!(newest.starts_with("quote-data-") && newest.ends_with(".json"));
    let newest_book = read_book(&backup_dir.join(newest));
    assert_eq!(newest_book.row("m9-8").expect("m9-8").price, 100.0);
}

// ---------------------------------------------------------------------------
// execute_quote_tool
// ---------------------------------------------------------------------------

#[test]
fn execute_quote_tool_find_and_rejections_never_write() {
    let (_temp, backend) = fresh_backend();
    let book_path = backend.paths.book_file.clone();
    let list_path = backend.paths.work_list_file.clone();
    let book_before = fs::read(&book_path).expect("book baseline");
    let list_before = fs::read(&list_path).expect("list baseline");

    // find: read-only.
    let outcome = backend
        .execute_quote_tool(&serde_json::json!({
            "action": "find",
            "query": "gt6/46 银色 更换中框组件"
        }))
        .expect("find should succeed");
    assert!(!outcome.changed, "find must not report a book change");
    assert!(!outcome.work_list_changed, "find must not change the work list");
    assert!(outcome.activity.starts_with("查价"), "{}", outcome.activity);
    assert!(outcome.message.contains("100"), "find should show the price: {}", outcome.message);
    assert!(outcome.message.contains("m9-8"), "find should show the row id: {}", outcome.message);

    // Rejected calls return Err and never touch state.
    let error = backend
        .execute_quote_tool(&serde_json::json!({"action": "nope"}))
        .expect_err("unknown action");
    assert_eq!(
        error,
        "action 必须是 quote、find、set_price、add_item、update_item、delete_item、rename_model 或 delete_model。"
    );
    let error = backend
        .execute_quote_tool(&serde_json::json!({"action": "find", "query": "x", "unexpected": 1}))
        .expect_err("unknown field");
    assert!(error.contains("未知参数"), "{error}");
    let error = backend
        .execute_quote_tool(&serde_json::json!(["find"]))
        .expect_err("non-object args");
    assert!(!error.is_empty());
    let error = backend
        .execute_quote_tool(&serde_json::json!({"action": "set_price", "id": "m9-8", "price": 0}))
        .expect_err("invalid price");
    assert_eq!(error, "price 必须是大于 0 的数字。");
    let error = backend
        .execute_quote_tool(&serde_json::json!({"action": "set_price", "price": 50}))
        .expect_err("missing target");
    assert_eq!(error, "set_price 需要 query 或 id。");
    let error = backend
        .execute_quote_tool(&serde_json::json!({"action": "add_item", "model": "GT6/46", "price": 50}))
        .expect_err("missing item");
    assert!(!error.is_empty());

    assert_eq!(fs::read(&book_path).expect("book bytes"), book_before);
    assert_eq!(fs::read(&list_path).expect("list bytes"), list_before);
    assert_eq!(backend.work_list(), include_str!("../data/work-list.txt"));
    assert!(backend.backup_files().is_empty());
    assert_eq!(backend.book_snapshot().row("m9-8").expect("m9-8").price, 100.0);
    assert!(temp_files(&backend.paths.data_dir).is_empty());
}

#[test]
fn execute_quote_tool_set_price_and_non_unique_queries() {
    let (_temp, backend) = fresh_backend();
    let book_path = backend.paths.book_file.clone();
    let list_path = backend.paths.work_list_file.clone();
    let list_before = fs::read(&list_path).expect("list baseline");

    // Exact-enough query -> unique match, persisted with a backup.
    let outcome = backend
        .execute_quote_tool(&serde_json::json!({
            "action": "set_price",
            "query": "gt6/46 银色 更换中框组件",
            "price": 80
        }))
        .expect("set_price by query");
    assert!(outcome.changed, "price change must report changed");
    assert!(!outcome.work_list_changed, "set_price must not change the work list");
    assert!(outcome.message.starts_with("已改价："), "{}", outcome.message);
    assert!(outcome.message.contains("100") && outcome.message.contains("80"), "{}", outcome.message);
    assert!(outcome.activity.starts_with("改价"), "{}", outcome.activity);
    assert!(
        outcome.activity.contains("100") && outcome.activity.contains("80"),
        "activity should carry old and new price: {}",
        outcome.activity
    );

    assert_eq!(backend.book_snapshot().row("m9-8").expect("m9-8").price, 80.0);
    assert_eq!(read_book(&book_path).row("m9-8").expect("disk m9-8").price, 80.0);
    assert_eq!(backend.backup_files().len(), 1);
    let backup = read_book(&backend.paths.backup_dir.join(&backend.backup_files()[0]));
    assert_eq!(backup.row("m9-8").expect("backup m9-8").price, 100.0);
    assert_eq!(fs::read(&list_path).expect("list bytes"), list_before);

    // Same price again -> Ok(changed=false), message "未修改", no write/backup.
    let book_before_same = fs::read(&book_path).expect("book bytes");
    let same = backend
        .execute_quote_tool(&serde_json::json!({
            "action": "set_price",
            "query": "gt6/46 银色 更换中框组件",
            "price": 80
        }))
        .expect("same price is Ok");
    assert!(!same.changed, "same price must not report changed");
    assert!(same.message.starts_with("未修改："), "{}", same.message);
    assert!(same.activity.starts_with("改价"), "{}", same.activity);
    assert_eq!(fs::read(&book_path).expect("book bytes"), book_before_same);
    assert_eq!(backend.backup_files().len(), 1);

    // Ambiguous query -> candidates only, nothing written.
    let ambiguous = backend
        .execute_quote_tool(&serde_json::json!({
            "action": "set_price",
            "query": "gt6/46 更换",
            "price": 60
        }))
        .expect("ambiguous set_price is Ok(changed=false)");
    assert!(
        !ambiguous.changed,
        "ambiguous query must not change the book: {}",
        ambiguous.message
    );
    assert!(ambiguous.message.starts_with("未修改："), "{}", ambiguous.message);
    assert!(ambiguous.activity.starts_with("改价"), "{}", ambiguous.activity);
    assert_eq!(fs::read(&book_path).expect("book bytes"), book_before_same);
    assert_eq!(backend.backup_files().len(), 1);
    assert_eq!(backend.book_snapshot().row("m9-8").expect("m9-8").price, 80.0);
    assert_eq!(fs::read(&list_path).expect("list bytes"), list_before);

    // Unknown id -> Ok(changed=false), message "未修改", nothing written.
    let missing = backend
        .execute_quote_tool(&serde_json::json!({
            "action": "set_price",
            "id": "nope",
            "price": 50
        }))
        .expect("unknown id is Ok(changed=false)");
    assert!(!missing.changed);
    assert!(missing.message.starts_with("未修改："), "{}", missing.message);
    assert_eq!(fs::read(&book_path).expect("book bytes"), book_before_same);
    assert_eq!(backend.backup_files().len(), 1);
    assert!(temp_files(&backend.paths.data_dir).is_empty());
}

#[test]
fn execute_quote_tool_quote_and_add_item_persist_via_backend() {
    let (_temp, backend) = fresh_backend();
    let book_path = backend.paths.book_file.clone();
    let list_path = backend.paths.work_list_file.clone();
    let book_before = fs::read(&book_path).expect("book baseline");

    // ---- quote with text: list is saved, book is untouched ---------------
    let text = "gt6/46 银色 0179 换中框\ngt7/42 银色 2649 换外屏\n";
    let outcome = backend
        .execute_quote_tool(&serde_json::json!({"action": "quote", "text": text}))
        .expect("quote with text");
    assert!(!outcome.changed, "quote must not report a book change");
    assert!(outcome.work_list_changed, "quote with text must save the list");
    assert!(!outcome.message.trim().is_empty());
    assert!(outcome.activity.starts_with("报价"), "{}", outcome.activity);
    assert_eq!(backend.work_list(), text, "quote stores the raw text as the work list");
    assert_eq!(fs::read_to_string(&list_path).expect("work list file"), text);
    let quoted = backend.quote_current();
    let expected = quote_result(&backend.book_snapshot(), text);
    assert_same_quote(&quoted, &expected);
    assert!(quoted.total > 0.0);
    assert_eq!(fs::read(&book_path).expect("book bytes"), book_before);
    assert!(backend.backup_files().is_empty(), "quote must not create backups");

    // ---- quote without text: uses the saved list, changes nothing --------
    let outcome = backend
        .execute_quote_tool(&serde_json::json!({"action": "quote"}))
        .expect("quote current list");
    assert!(!outcome.changed);
    assert!(!outcome.work_list_changed);
    assert!(outcome.activity.starts_with("报价"), "{}", outcome.activity);
    assert!(outcome.message.contains("报价") || outcome.message.contains('¥'));
    assert_eq!(backend.work_list(), text);
    assert_eq!(fs::read(&list_path).expect("work list file"), text.as_bytes());

    // ---- quote with an empty current list: still Ok, reports empty -------
    backend.save_work_list("").expect("clear work list");
    let outcome = backend
        .execute_quote_tool(&serde_json::json!({"action": "quote"}))
        .expect("quote empty list");
    assert!(!outcome.changed);
    assert!(!outcome.work_list_changed);
    assert!(outcome.activity.contains("清单为空"), "{}", outcome.activity);
    assert!(!outcome.message.trim().is_empty());
    assert_eq!(backend.work_list(), "");

    // ---- add_item through the tool creates a model and persists ----------
    let outcome = backend
        .execute_quote_tool(&serde_json::json!({
            "action": "add_item",
            "model": "GT9/49",
            "item": "更换外屏",
            "color": "黑色",
            "price": 88,
            "category": "GT系列"
        }))
        .expect("add_item via tool");
    assert!(outcome.changed, "add_item must report a book change");
    assert!(!outcome.work_list_changed);
    assert!(outcome.message.starts_with("已新增："), "{}", outcome.message);
    assert!(outcome.activity.starts_with("新增报价"), "{}", outcome.activity);
    let book = backend.book_snapshot();
    assert_eq!(book.models.len(), 29);
    assert_eq!(book.total_items(), 216);
    let new_model = book.models.last().expect("new model appended");
    assert_eq!(new_model.id, "m29");
    assert_eq!(new_model.name, "GT9/49");
    assert_eq!(new_model.category, "GT系列");
    assert_eq!(new_model.items.len(), 1);
    assert_eq!(new_model.items[0].id, "m29-1");
    assert_eq!(new_model.items[0].price, 88.0);
    let disk = read_book(&book_path);
    assert_eq!(disk.models.len(), 29);
    assert_eq!(disk.total_items(), 216);
    assert_eq!(backend.backup_files().len(), 1);
    let backup = read_book(&backend.paths.backup_dir.join(&backend.backup_files()[0]));
    assert_eq!(backup.models.len(), 28);
    assert_eq!(backup.total_items(), 215);

    // ---- rejected add_item via the tool: Ok(changed=false), no write -----
    let book_after_add = fs::read(&book_path).expect("book bytes");
    let outcome = backend
        .execute_quote_tool(&serde_json::json!({
            "action": "add_item",
            "model": "全新型号Z",
            "item": "更换外屏",
            "price": 50
        }))
        .expect("business rejection is Ok(changed=false)");
    assert!(!outcome.changed);
    assert!(outcome.message.starts_with("未新增："), "{}", outcome.message);
    assert!(outcome.message.contains("category"), "{}", outcome.message);
    assert!(outcome.activity.starts_with("新增报价"), "{}", outcome.activity);
    assert_eq!(fs::read(&book_path).expect("book bytes"), book_after_add);
    assert_eq!(backend.backup_files().len(), 1);
    assert_eq!(backend.book_snapshot().models.len(), 29);
    assert!(temp_files(&backend.paths.data_dir).is_empty());
}

// ---------------------------------------------------------------------------
// Work list save + quote
// ---------------------------------------------------------------------------

#[test]
fn save_work_list_and_quote_roundtrips_through_disk() {
    let (_temp, backend) = fresh_backend();
    let text = "watch4 黑色 2232 换屏幕总成\nwatchd2 换外屏\n";

    let result = backend
        .save_work_list_and_quote(text)
        .expect("save work list and quote");
    assert_eq!(backend.work_list(), text);
    assert_eq!(
        fs::read_to_string(&backend.paths.work_list_file).expect("work-list.txt"),
        text
    );
    let current = backend.quote_current();
    assert_same_quote(&result, &current);
    let expected = quote_result(&backend.book_snapshot(), text);
    assert_same_quote(&result, &expected);
    assert!(result.total > 0.0, "total should be positive for two repairable lines");
    assert!(!result.customer_markdown.trim().is_empty());
    assert!(temp_files(&backend.paths.data_dir).is_empty());

    // Overwrite with a text without a trailing newline; it must be stored as-is.
    let text_two = "gt6/41 换外屏";
    let result_two = backend
        .save_work_list_and_quote(text_two)
        .expect("overwrite work list");
    assert_eq!(backend.work_list(), text_two);
    assert_eq!(
        fs::read_to_string(&backend.paths.work_list_file).expect("work-list.txt"),
        text_two
    );
    assert!(result_two.total > 0.0);

    // Reopen sees the saved list and quotes it identically.
    let reopened = Backend::open(backend.paths.clone()).expect("reopen backend");
    assert_eq!(reopened.work_list(), text_two);
    let reopened_quote = reopened.quote_current();
    assert_same_quote(&reopened_quote, &result_two);

    // save_work_list alone writes exactly the given UTF-8 text.
    backend.save_work_list("  前后空白 保留  \n").expect("save raw text");
    assert_eq!(backend.work_list(), "  前后空白 保留  \n");
    assert!(temp_files(&backend.paths.data_dir).is_empty());
}

// ---------------------------------------------------------------------------
// Config + sessions
// ---------------------------------------------------------------------------

#[test]
fn config_and_sessions_roundtrip_with_corruption_tolerance() {
    let (_temp, backend) = fresh_backend();
    let config_path = backend.paths.config_file.clone();
    let sessions_path = backend.paths.sessions_file.clone();

    // ---- Config: defaults when missing, verbatim save, reopen ------------
    assert_eq!(backend.config(), AppConfig::default());
    assert_eq!(backend.config().base_url, "https://api.deepseek.com");
    assert_eq!(backend.config().model, "deepseek-flash");
    assert_eq!(backend.config().reasoning_effort, "high");
    assert!(backend.load_sessions().is_empty());

    let config = AppConfig {
        api_key: "mock-abc 123-原样".to_string(),
        base_url: "https://example.com/v1".to_string(),
        model: "deepseek-chat".to_string(),
        reasoning_effort: "max".to_string(),
    };
    backend.save_config(&config).expect("save config");
    assert_eq!(backend.config(), config, "config roundtrip (key stored verbatim)");
    let raw = fs::read_to_string(&config_path).expect("config.json");
    assert!(raw.ends_with('\n'), "config.json ends with a newline");
    assert!(raw.contains("\n  \"api_key\""), "config.json is pretty JSON: {raw}");
    assert!(raw.contains("mock-abc 123-原样"), "api_key must be stored as given: {raw}");
    assert!(temp_files(&backend.paths.data_dir).is_empty());
    let reopened = Backend::open(backend.paths.clone()).expect("reopen backend");
    assert_eq!(reopened.config(), config);

    // Corrupt config: falls back to defaults, file is left alone.
    fs::write(&config_path, "{ not valid json").expect("corrupt config");
    assert_eq!(backend.config(), AppConfig::default());
    assert_eq!(
        fs::read_to_string(&config_path).expect("corrupt config still present"),
        "{ not valid json",
        "a corrupt config must not be deleted or overwritten"
    );

    // Partial config: missing fields fall back through serde defaults.
    fs::write(&config_path, r#"{"api_key":"only-key"}"#).expect("partial config");
    let partial = backend.config();
    assert_eq!(partial.api_key, "only-key");
    assert_eq!(partial.base_url, "https://api.deepseek.com");
    assert_eq!(partial.model, "deepseek-flash");
    assert_eq!(partial.reasoning_effort, "high");

    // ---- Sessions: Chinese literal, pretty, roundtrip --------------------
    let now = now_string();
    let session_one = Session {
        id: new_id(),
        title: derive_title("gt6/46 银色 0179 换中框"),
        created_at: now.clone(),
        updated_at: now.clone(),
        messages: vec![
            ChatMessage {
                id: new_id(),
                role: "user".to_string(),
                content: "客户说：换外屏，报个价\n第二行".to_string(),
                created_at: now.clone(),
                activities: Vec::new(),
                reasoning_content: String::new(),
                usage: None,
                model: String::new(),
            },
            ChatMessage {
                id: new_id(),
                role: "assistant".to_string(),
                content: "已按清单报价，合计 ¥100。".to_string(),
                created_at: now.clone(),
                activities: vec![ToolActivity {
                    action: "quote".to_string(),
                    label: "报价 · 已确认 1 条".to_string(),
                    changed: true,
                }],
                reasoning_content: "先核对清单，再计算合计。".to_string(),
                usage: Some(TokenUsage {
                    prompt_tokens: 1200,
                    completion_tokens: 300,
                    total_tokens: 1500,
                    cache_hit_tokens: 900,
                    cache_miss_tokens: 300,
                    cache_write_tokens: 0,
                    reasoning_tokens: 120,
                    calls: 1,
                }),
                model: "deepseek-flash".to_string(),
            },
        ],
    };
    let mut session_two = default_session();
    session_two.title = "第二个会话".to_string();
    session_two.messages.push(ChatMessage {
        id: new_id(),
        role: "user".to_string(),
        content: "你好".to_string(),
        created_at: now.clone(),
        activities: Vec::new(),
        reasoning_content: String::new(),
        usage: None,
        model: String::new(),
    });
    let sessions = vec![session_one.clone(), session_two.clone()];

    backend.save_sessions(&sessions).expect("save sessions");
    assert_eq!(backend.load_sessions(), sessions, "sessions roundtrip");
    let raw = fs::read_to_string(&sessions_path).expect("sessions.json");
    assert!(raw.ends_with('\n'), "sessions.json ends with a newline");
    assert!(raw.contains("\n  {\n"), "sessions.json is pretty JSON");
    assert!(
        raw.contains("\"title\": \"gt6/46 银色 0179 换中框\""),
        "Chinese title must be literal UTF-8: {raw}"
    );
    assert!(
        raw.contains("客户说：换外屏，报个价"),
        "Chinese message content must be literal UTF-8: {raw}"
    );
    assert!(
        raw.contains("\"label\": \"报价 · 已确认 1 条\""),
        "activity labels must be stored literally: {raw}"
    );
    assert!(
        raw.contains("\"reasoning_content\": \"先核对清单，再计算合计。\""),
        "assistant reasoning_content must be persisted for tool-enabled follow-ups: {raw}"
    );
    assert!(
        raw.contains("\"total_tokens\": 1500") && raw.contains("\"model\": \"deepseek-flash\""),
        "assistant usage and served model must be persisted: {raw}"
    );
    assert!(
        !raw.contains("\\u"),
        "sessions.json must not escape Chinese as \\uXXXX: {raw}"
    );
    assert!(temp_files(&backend.paths.data_dir).is_empty());

    let reopened = Backend::open(backend.paths.clone()).expect("reopen backend");
    assert_eq!(reopened.load_sessions(), sessions, "sessions survive reopen");

    // Missing or corrupt sessions: empty vec, original file untouched.
    fs::write(&sessions_path, "not json at all").expect("corrupt sessions");
    assert!(backend.load_sessions().is_empty());
    assert_eq!(
        fs::read_to_string(&sessions_path).expect("corrupt sessions still present"),
        "not json at all",
        "a corrupt sessions file must not be deleted or overwritten"
    );
    fs::remove_file(&sessions_path).expect("remove sessions file");
    assert!(backend.load_sessions().is_empty());
    backend.save_sessions(&[]).expect("save empty sessions");
    assert!(backend.load_sessions().is_empty());
    assert_eq!(
        fs::read_to_string(&sessions_path).expect("empty sessions file"),
        "[]\n",
        "an empty session list is still pretty JSON with a trailing newline"
    );
}

#[test]
fn config_effective_uses_environment_without_persisting() {
    let (_temp, backend) = fresh_backend();
    let env = EnvScope::new(&[
        "DEEPSEEK_API_KEY",
        "DEEPSEEK_BASE_URL",
        "DEEPSEEK_MODEL",
        "DEEPSEEK_REASONING_EFFORT",
    ]);
    env.set("DEEPSEEK_API_KEY", "env-key");
    env.set("DEEPSEEK_BASE_URL", "https://env.example/v1");
    env.set("DEEPSEEK_MODEL", "env-model");
    env.set("DEEPSEEK_REASONING_EFFORT", "low");

    // Blank fields fall back to the environment.
    let blank = AppConfig {
        api_key: String::new(),
        base_url: String::new(),
        model: String::new(),
        reasoning_effort: String::new(),
    };
    let effective = blank.clone().effective();
    assert_eq!(effective.api_key, "env-key");
    assert_eq!(effective.base_url, "https://env.example/v1");
    assert_eq!(effective.model, "env-model");
    assert_eq!(effective.reasoning_effort, "low");

    // effective() never writes to config.json or changes what is stored.
    assert!(
        !backend.paths.config_file.exists(),
        "effective() must not persist anything"
    );
    let stored = backend.config();
    assert!(stored.api_key.is_empty());
    assert_eq!(stored.base_url, "https://api.deepseek.com");
    assert_eq!(stored.model, "deepseek-flash");
    assert_eq!(stored.reasoning_effort, "high");

    // Explicit (non-blank) fields win over the environment; surrounding
    // whitespace is trimmed for use only.
    let explicit = AppConfig {
        api_key: "  explicit-key  ".to_string(),
        base_url: " https://explicit.example/v1 ".to_string(),
        model: " explicit-model ".to_string(),
        reasoning_effort: "  MAX ".to_string(),
    };
    let effective = explicit.effective();
    assert_eq!(effective.api_key, "explicit-key");
    assert_eq!(effective.base_url, "https://explicit.example/v1");
    assert_eq!(effective.model, "explicit-model");
    assert_eq!(effective.reasoning_effort, "max");

    // The default config has non-empty base_url/model/effort, so only the
    // blank api_key picks up the environment.
    let effective = AppConfig::default().effective();
    assert_eq!(effective.api_key, "env-key");
    assert_eq!(effective.base_url, "https://api.deepseek.com");
    assert_eq!(effective.model, "deepseek-flash");
    assert_eq!(effective.reasoning_effort, "high");

    // Blank / whitespace-only environment values count as absent.
    env.set("DEEPSEEK_API_KEY", "   ");
    env.set("DEEPSEEK_BASE_URL", "");
    env.set("DEEPSEEK_MODEL", "  ");
    env.set("DEEPSEEK_REASONING_EFFORT", "  ");
    let effective = blank.effective();
    assert_eq!(effective.api_key, "");
    assert_eq!(effective.base_url, "");
    assert_eq!(effective.model, "");
    assert_eq!(effective.reasoning_effort, "high");
}

#[test]
fn legacy_model_aliases_and_thinking_efforts_are_normalised() {
    // Retired official aliases migrate to the current unified Flash model.
    assert_eq!(
        migrate_model_alias("https://api.deepseek.com", "deepseek-chat"),
        "deepseek-flash"
    );
    assert_eq!(
        migrate_model_alias("https://api.deepseek.com/v1", "deepseek-reasoner"),
        "deepseek-flash"
    );
    // Explicit current models and custom gateways stay untouched.
    assert_eq!(
        migrate_model_alias("https://api.deepseek.com", "deepseek-v4-pro"),
        "deepseek-v4-pro"
    );
    assert_eq!(
        migrate_model_alias("http://127.0.0.1:8765/v1", "deepseek-chat"),
        "deepseek-chat"
    );
    assert_eq!(
        migrate_model_alias("https://gateway.example/v1", "gpt-4o-mini"),
        "gpt-4o-mini"
    );

    assert!(is_deepseek_endpoint(""));
    assert!(is_deepseek_endpoint("https://api.deepseek.com/v1"));
    assert!(is_deepseek_endpoint("https://deepseek.com/chat/completions"));
    assert!(!is_deepseek_endpoint("https://notdeepseek.com/v1"));
    assert!(!is_deepseek_endpoint("http://127.0.0.1:8765"));

    // Compatibility aliases fold onto canonical levels; unknown values fall
    // back to the documented default `high`.
    assert_eq!(normalize_reasoning_effort("none"), "none");
    assert_eq!(normalize_reasoning_effort("minimal"), "low");
    assert_eq!(normalize_reasoning_effort("medium"), "high");
    assert_eq!(normalize_reasoning_effort("xhigh"), "high");
    assert_eq!(normalize_reasoning_effort("ultra"), "max");
    assert_eq!(normalize_reasoning_effort(""), "high");
    assert_eq!(normalize_reasoning_effort("surprise"), "high");
    assert_eq!(effort_label("none"), "关闭");
    assert_eq!(effort_label("low"), "低");
    assert_eq!(effort_label("high"), "高");
    assert_eq!(effort_label("max"), "最高");
}

// ---------------------------------------------------------------------------
// Failure injection / rollback
// ---------------------------------------------------------------------------

#[test]
fn failed_backup_or_write_rolls_back_memory_and_leaves_disk_untouched() {
    let (_temp, backend) = fresh_backend();
    let book_path = backend.paths.book_file.clone();
    let backup_dir = backend.paths.backup_dir.clone();
    let before = fs::read(&book_path).expect("book baseline");

    // Block the backup directory by replacing it with a regular file: every
    // modification must fail before touching quote-data.json.
    fs::remove_dir_all(&backup_dir).expect("remove backup dir");
    fs::write(&backup_dir, "not a directory").expect("block backup dir");

    let error = backend
        .set_price("m9-8", 80.0)
        .expect_err("set_price must fail when backups cannot be written");
    assert!(!error.is_empty());
    assert_eq!(
        backend.book_snapshot().row("m9-8").expect("m9-8").price,
        100.0,
        "in-memory book must roll back after a failed write"
    );
    assert_eq!(fs::read(&book_path).expect("book bytes"), before);
    assert!(temp_files(&backend.paths.data_dir).is_empty());

    let error = backend
        .execute_quote_tool(&serde_json::json!({"action": "set_price", "id": "m9-8", "price": 80}))
        .expect_err("execute_quote_tool must propagate the write failure");
    assert!(!error.is_empty());
    assert_eq!(
        backend.book_snapshot().row("m9-8").expect("m9-8").price,
        100.0,
        "tool path must also roll back memory"
    );
    assert_eq!(fs::read(&book_path).expect("book bytes"), before);
    assert!(temp_files(&backend.paths.data_dir).is_empty());

    let error = backend
        .add_item(add_input("GT6/46", "更换外屏", "黑色", "", "", 70.0))
        .expect_err("add_item must fail when it cannot be persisted");
    assert!(!error.is_empty());
    assert_eq!(backend.book_snapshot().total_items(), 215);
    assert_eq!(backend.book_snapshot().models.len(), 28);

    let error = backend
        .update_item("m9-8", "更换中框组件", "银色", "备注", 90.0)
        .expect_err("update_item must fail when it cannot be persisted");
    assert!(!error.is_empty());
    assert_eq!(backend.book_snapshot().row("m9-8").expect("m9-8").remark, "");
    assert_eq!(fs::read(&book_path).expect("book bytes"), before);
    assert!(temp_files(&backend.paths.data_dir).is_empty());

    let error = backend
        .delete_item("m9-8")
        .expect_err("delete_item must fail when it cannot be persisted");
    assert!(!error.is_empty());
    assert!(
        backend.book_snapshot().row("m9-8").is_some(),
        "failed delete must leave the item in memory"
    );
    assert_eq!(backend.book_snapshot().total_items(), 215);
    assert_eq!(backend.book_snapshot().models.len(), 28);
    assert_eq!(fs::read(&book_path).expect("book bytes"), before);
    assert!(temp_files(&backend.paths.data_dir).is_empty());

    // With the backup directory restored, edits work again.
    fs::remove_file(&backup_dir).expect("remove blocking file");
    fs::create_dir_all(&backup_dir).expect("restore backup dir");
    let change = backend.set_price("m9-8", 80.0).expect("set_price after restore");
    assert_eq!(change.new_price, 80.0);
    assert_eq!(backend.book_snapshot().row("m9-8").expect("m9-8").price, 80.0);
    assert_eq!(read_book(&book_path).row("m9-8").expect("disk m9-8").price, 80.0);
}

#[cfg(windows)]
#[test]
fn readonly_book_file_fails_atomically_without_leaking_temp_files() {
    let (_temp, backend) = fresh_backend();
    let book_path = backend.paths.book_file.clone();
    let before = fs::read(&book_path).expect("book baseline");

    let mut permissions = fs::metadata(&book_path).expect("book metadata").permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&book_path, permissions).expect("make book read-only");
    assert!(fs::metadata(&book_path).expect("metadata").permissions().readonly());

    // The backup succeeds (read-only files can be read), then the atomic
    // replace fails because the destination is read-only.
    let error = backend
        .set_price("m9-8", 80.0)
        .expect_err("replacing a read-only book file must fail");
    assert!(!error.is_empty());
    assert_eq!(
        backend.book_snapshot().row("m9-8").expect("m9-8").price,
        100.0,
        "memory must roll back when the atomic write fails"
    );
    assert_eq!(fs::read(&book_path).expect("book bytes"), before);
    assert!(
        temp_files(&backend.paths.data_dir).is_empty(),
        "a failed rename must remove its temp file"
    );
    // A backup of the old book was taken before the attempted write.
    let backups = backend.backup_files();
    assert_eq!(backups.len(), 1);
    let backup = read_book(&backend.paths.backup_dir.join(&backups[0]));
    assert_eq!(backup.row("m9-8").expect("m9-8").price, 100.0);

    let mut permissions = fs::metadata(&book_path).expect("book metadata").permissions();
    permissions.set_readonly(false);
    fs::set_permissions(&book_path, permissions).expect("restore writable book");
    let change = backend.set_price("m9-8", 80.0).expect("edit works after restoring permissions");
    assert_eq!(change.new_price, 80.0);
}

#[cfg(windows)]
#[test]
fn readonly_work_list_fails_atomically_and_keeps_the_old_list() {
    let (_temp, backend) = fresh_backend();
    let list_path = backend.paths.work_list_file.clone();
    let book_path = backend.paths.book_file.clone();
    let list_before = fs::read(&list_path).expect("list baseline");
    let book_before = fs::read(&book_path).expect("book baseline");

    let mut permissions = fs::metadata(&list_path).expect("list metadata").permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&list_path, permissions).expect("make work list read-only");

    // quote with new text: book unchanged, work list rename fails -> Err and
    // the previous list stays intact.
    let error = backend
        .execute_quote_tool(&serde_json::json!({
            "action": "quote",
            "text": "gt7/42 银色 2649 换外屏\n"
        }))
        .expect_err("replacing a read-only work list must fail");
    assert!(!error.is_empty());
    assert_eq!(fs::read(&list_path).expect("list bytes"), list_before);
    assert_eq!(
        backend.work_list(),
        String::from_utf8(list_before.clone()).expect("seed list is UTF-8")
    );
    assert_eq!(fs::read(&book_path).expect("book bytes"), book_before);
    assert!(backend.backup_files().is_empty(), "quote must not back up the book");
    assert!(
        temp_files(&backend.paths.data_dir).is_empty(),
        "a failed rename must remove its temp file"
    );

    let error = backend
        .save_work_list_and_quote("新清单")
        .expect_err("save_work_list_and_quote must fail on a read-only work list");
    assert!(!error.is_empty());
    assert_eq!(fs::read(&list_path).expect("list bytes"), list_before);
    assert_eq!(
        backend.work_list(),
        String::from_utf8(list_before.clone()).expect("seed list is UTF-8")
    );
    assert!(temp_files(&backend.paths.data_dir).is_empty());

    let mut permissions = fs::metadata(&list_path).expect("list metadata").permissions();
    permissions.set_readonly(false);
    fs::set_permissions(&list_path, permissions).expect("restore writable work list");
    let result = backend
        .save_work_list_and_quote("gt7/42 银色 2649 换外屏\n")
        .expect("saving works after restoring permissions");
    assert!(result.total > 0.0);
    assert!(temp_files(&backend.paths.data_dir).is_empty());
}

// ---------------------------------------------------------------------------
// Small helpers: ids, timestamps, titles, default session
// ---------------------------------------------------------------------------

#[test]
fn derive_title_handles_chinese_whitespace_and_truncation() {
    assert_eq!(derive_title("  你好   世界  \n第二行"), "你好 世界");
    assert_eq!(derive_title("第一行\n第二行"), "第一行");
    assert_eq!(derive_title("gt6/46\t银色　　更换中框组件\n更多"), "gt6/46 银色 更换中框组件");
    assert_eq!(derive_title(""), "新会话");
    assert_eq!(derive_title("   \n\t  "), "新会话");
    assert_eq!(derive_title("\n\n  报个价  \n第二行"), "报个价");

    // 18 characters exactly: kept whole.
    let exact = "gt6/46 银色 0179 换中框";
    assert_eq!(exact.chars().count(), 18);
    assert_eq!(derive_title(exact), exact);

    // Chinese text longer than 18 characters is cut by character count, not bytes.
    let long_chinese = "一二三四五六七八九十甲乙丙丁戊己庚辛壬癸子丑寅卯辰巳午未申酉戌亥";
    let title = derive_title(long_chinese);
    assert_eq!(title.chars().count(), 18);
    assert_eq!(title, "一二三四五六七八九十甲乙丙丁戊己庚辛");
    assert!(title.is_char_boundary(title.len()), "title must stay valid UTF-8");

    // ASCII text is cut at 18 characters too.
    let long_ascii = "abcdefghijklmnopqrstuvwxyz0123456789";
    assert_eq!(derive_title(long_ascii), "abcdefghijklmnopqr");

    // Trailing spaces introduced by the cut are trimmed.
    let spaced = derive_title("abcdefghijklmnopq r");
    assert_eq!(spaced, "abcdefghijklmnopq");
    assert_eq!(spaced.chars().count(), 17);
}

#[test]
fn ids_timestamps_and_default_session_helpers() {
    // now_string: YYYY-MM-DD HH:MM:SS, local time.
    let stamp = now_string();
    assert_eq!(stamp.len(), 19, "{stamp}");
    assert_eq!(&stamp[..10], &chrono::Local::now().format("%Y-%m-%d").to_string());
    for (index, character) in stamp.chars().enumerate() {
        match index {
            4 | 7 => assert_eq!(character, '-'),
            10 => assert_eq!(character, ' '),
            13 | 16 => assert_eq!(character, ':'),
            _ => assert!(character.is_ascii_digit(), "unexpected char {character:?} in {stamp}"),
        }
    }

    // new_id: 100 unique UUID v4 strings.
    let mut ids = HashSet::new();
    for _ in 0..100 {
        let id = new_id();
        assert_eq!(id.len(), 36, "{id}");
        let bytes = id.as_bytes();
        for (index, byte) in bytes.iter().enumerate() {
            if matches!(index, 8 | 13 | 18 | 23) {
                assert_eq!(*byte, b'-', "{id}");
            } else {
                assert!(byte.is_ascii_hexdigit(), "{id}");
            }
        }
        assert_eq!(bytes[14], b'4', "UUID v4 version nibble: {id}");
        assert!(matches!(bytes[19], b'8' | b'9' | b'a' | b'b'), "UUID variant nibble: {id}");
        assert!(ids.insert(id), "new_id must be unique");
    }

    // default_session: fresh id, 新会话 title, timestamped, empty messages.
    let session = default_session();
    assert_eq!(session.title, "新会话");
    assert!(session.messages.is_empty());
    assert_eq!(session.id.len(), 36);
    assert_eq!(session.created_at.len(), 19);
    assert_eq!(session.created_at, session.updated_at);
    assert_ne!(default_session().id, session.id);

    // Value-type defaults are stable for serde and UI construction.
    let message = ChatMessage::default();
    assert!(message.id.is_empty() && message.role.is_empty() && message.content.is_empty());
    assert!(message.activities.is_empty());
    let activity = ToolActivity::default();
    assert!(!activity.changed && activity.action.is_empty() && activity.label.is_empty());
}

#[test]
fn backend_is_send_sync_and_serialises_concurrent_edits() {
    fn assert_send_sync<T: Send + Sync + 'static>() {}
    assert_send_sync::<Backend>();

    let (_temp, backend) = fresh_backend();
    let targets = [("m9-8", 81.0), ("m9-1", 71.0), ("m27-1", 151.0), ("m28-1", 76.0)];
    let handles: Vec<_> = targets
        .into_iter()
        .map(|(item_id, new_price)| {
            let backend = backend.clone();
            std::thread::spawn(move || {
                backend
                    .set_price(item_id, new_price)
                    .map(|change| (item_id.to_string(), change.new_price))
            })
        })
        .collect();
    for handle in handles {
        let (item_id, new_price) = handle
            .join()
            .expect("worker thread must not panic")
            .unwrap_or_else(|error| panic!("concurrent set_price failed: {error}"));
        assert_eq!(backend.book_snapshot().row(&item_id).expect(&item_id).price, new_price);
    }

    let book = backend.book_snapshot();
    assert_eq!(book.row("m9-8").expect("m9-8").price, 81.0);
    assert_eq!(book.row("m9-1").expect("m9-1").price, 71.0);
    assert_eq!(book.row("m27-1").expect("m27-1").price, 151.0);
    assert_eq!(book.row("m28-1").expect("m28-1").price, 76.0);
    assert_eq!(book.total_items(), 215);

    // Every concurrent change got its own backup and a consistent disk file.
    let backups = backend.backup_files();
    assert_eq!(backups.len(), 4, "one backup per concurrent change: {backups:?}");
    let unique: HashSet<&String> = backups.iter().collect();
    assert_eq!(unique.len(), 4);
    let disk = read_book(&backend.paths.book_file);
    assert_eq!(disk.row("m9-8").expect("disk m9-8").price, 81.0);
    assert_eq!(disk.row("m9-1").expect("disk m9-1").price, 71.0);
    assert_eq!(disk.row("m27-1").expect("disk m27-1").price, 151.0);
    assert_eq!(disk.row("m28-1").expect("disk m28-1").price, 76.0);
    assert_eq!(disk.total_items(), 215);
    assert!(temp_files(&backend.paths.data_dir).is_empty());
}

#[test]
fn layout_prefs_roundtrip_and_corruption_tolerance() {
    let (_temp, backend) = fresh_backend();

    // Missing file → automatic widths, and reading never creates it.
    assert_eq!(backend.layout_prefs(), LayoutPrefs::default());
    assert!(!backend.paths.layout_file.exists());

    let prefs = LayoutPrefs {
        sidebar_width: Some(260.0),
        chat_width: Some(520.5),
    };
    backend.save_layout_prefs(&prefs).expect("save layout prefs");
    assert_eq!(backend.layout_prefs(), prefs);
    let raw = fs::read_to_string(&backend.paths.layout_file).expect("layout.json exists");
    assert!(raw.ends_with('\n'));
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&raw).expect("layout.json is valid JSON"),
        serde_json::json!({"sidebar_width": 260.0, "chat_width": 520.5})
    );
    assert!(temp_files(&backend.paths.data_dir).is_empty());

    // Only one pane customized: the other stays automatic.
    let partial = LayoutPrefs {
        sidebar_width: None,
        chat_width: Some(480.0),
    };
    backend.save_layout_prefs(&partial).expect("save partial prefs");
    assert_eq!(backend.layout_prefs(), partial);

    // Corrupt file → defaults returned and the file is left untouched.
    fs::write(&backend.paths.layout_file, "{not json").expect("write corrupt layout");
    assert_eq!(backend.layout_prefs(), LayoutPrefs::default());
    assert_eq!(
        fs::read_to_string(&backend.paths.layout_file).expect("corrupt layout still readable"),
        "{not json"
    );
}
