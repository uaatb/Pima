//! Local persistence and shared state for the standalone quote agent.
//!
//! [`AppPaths`] locates the data directory and every file inside it,
//! [`Backend`] owns the shared in-memory [`QuoteBook`] and performs all
//! disk writes with atomic replace + backup, and the small value types below
//! mirror what the GPUI shell stores in `sessions.json` / `config.json` /
//! `layout.json`.

use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::Local;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::quote::{
    AddItemInput, AddOutcome, BookRow, DeleteModelOutcome, DeleteOutcome, ModelRename, PriceChange,
    QuoteBook, QuoteResult, apply_action, quote_result, validate_price,
};
use crate::usage::TokenUsage;

/// Default DeepSeek API base URL stored in `config.json`.
pub const DEFAULT_BASE_URL: &str = "https://api.deepseek.com";
/// Default DeepSeek model stored in `config.json`.
pub const DEFAULT_MODEL: &str = "deepseek-flash";
/// Default thinking effort stored in `config.json`.
pub const DEFAULT_REASONING_EFFORT: &str = "high";
/// Thinking effort levels accepted by the chat-completions API.
pub const REASONING_EFFORT_LEVELS: [&str; 4] = ["none", "low", "high", "max"];

const BOOK_FILE_NAME: &str = "quote-data.json";
const WORK_LIST_FILE_NAME: &str = "work-list.txt";
const SESSIONS_FILE_NAME: &str = "sessions.json";
const CONFIG_FILE_NAME: &str = "config.json";
const LAYOUT_FILE_NAME: &str = "layout.json";

/// Seed price book, embedded so a fresh data directory is ready to use offline.
const DEFAULT_BOOK_JSON: &str = include_str!("../data/quote-data.json");
/// Seed work list, embedded for the same reason.
const DEFAULT_WORK_LIST: &str = include_str!("../data/work-list.txt");

/// Only the newest N `quote-data-*.json` backups are kept.
const MAX_BACKUPS: usize = 30;
const BACKUP_PREFIX: &str = "quote-data-";
const BACKUP_SUFFIX: &str = ".json";

/// Environment variable that overrides data-directory discovery.
pub const DATA_DIR_ENV: &str = "QUOTE_AGENT_DATA_DIR";
/// Environment variable used by [`AppConfig::effective`] when `api_key` is blank.
pub const API_KEY_ENV: &str = "DEEPSEEK_API_KEY";
/// Environment variable used by [`AppConfig::effective`] when `base_url` is blank.
pub const BASE_URL_ENV: &str = "DEEPSEEK_BASE_URL";
/// Environment variable used by [`AppConfig::effective`] when `model` is blank.
pub const MODEL_ENV: &str = "DEEPSEEK_MODEL";
/// Environment variable used by [`AppConfig::effective`] when `reasoning_effort` is blank.
pub const EFFORT_ENV: &str = "DEEPSEEK_REASONING_EFFORT";

// ---------------------------------------------------------------------------
// Paths
// ---------------------------------------------------------------------------

/// Every filesystem location the backend touches. All state lives under
/// `data_dir` (and `backup_dir` inside it); tests build one from a temporary
/// directory with [`AppPaths::from_data_dir`].
#[derive(Clone, Debug)]
pub struct AppPaths {
    /// Project/application root that contains the data directory (best effort;
    /// equal to `data_dir` when the directory is not literally named `data`).
    pub root: PathBuf,
    /// Directory holding `quote-data.json`, `work-list.txt`, `sessions.json`,
    /// `config.json`, `layout.json` and `backups/`.
    pub data_dir: PathBuf,
    /// Price book JSON file.
    pub book_file: PathBuf,
    /// Current work list text file.
    pub work_list_file: PathBuf,
    /// Saved chat sessions JSON file.
    pub sessions_file: PathBuf,
    /// DeepSeek configuration JSON file (API key stored in plain text).
    pub config_file: PathBuf,
    /// Manual three-pane width preferences (`layout.json`).
    pub layout_file: PathBuf,
    /// Directory that receives timestamped price-book backups.
    pub backup_dir: PathBuf,
}

impl AppPaths {
    /// Discover the data directory without touching the filesystem:
    ///
    /// 1. `QUOTE_AGENT_DATA_DIR`, when set and non-empty;
    /// 2. `data/` next to the running executable, when it exists;
    /// 3. `data/` under the current working directory, when it exists;
    /// 4. `data/` next to the running executable (fallback, even if absent).
    ///
    /// Never panics and never creates directories; [`AppPaths::ensure_ready`]
    /// does that later.
    pub fn discover() -> Self {
        if let Some(dir) = env::var_os(DATA_DIR_ENV)
            .map(PathBuf::from)
            .filter(|dir| !dir.as_os_str().is_empty())
        {
            return Self::from_data_dir(dir);
        }

        let exe_dir = env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(Path::to_path_buf));

        if let Some(exe_dir) = exe_dir.as_ref() {
            let candidate = exe_dir.join("data");
            if candidate.is_dir() {
                return Self::from_data_dir(candidate);
            }
        }

        if let Ok(cwd) = env::current_dir() {
            let candidate = cwd.join("data");
            if candidate.is_dir() {
                return Self::from_data_dir(candidate);
            }
        }

        let fallback = exe_dir
            .map(|dir| dir.join("data"))
            .unwrap_or_else(|| PathBuf::from("data"));
        Self::from_data_dir(fallback)
    }

    /// Build paths rooted at `dir` (used by tests and by [`AppPaths::discover`]).
    ///
    /// `backup_dir` is `dir/backups`. `root` is the parent directory when `dir`
    /// is literally named `data` and has a non-empty parent; otherwise it is
    /// `dir` itself.
    pub fn from_data_dir(dir: impl Into<PathBuf>) -> Self {
        let data_dir = dir.into();
        let root = if data_dir.file_name().and_then(|name| name.to_str()) == Some("data") {
            data_dir
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .map(Path::to_path_buf)
                .unwrap_or_else(|| data_dir.clone())
        } else {
            data_dir.clone()
        };
        Self {
            root,
            book_file: data_dir.join(BOOK_FILE_NAME),
            work_list_file: data_dir.join(WORK_LIST_FILE_NAME),
            sessions_file: data_dir.join(SESSIONS_FILE_NAME),
            config_file: data_dir.join(CONFIG_FILE_NAME),
            layout_file: data_dir.join(LAYOUT_FILE_NAME),
            backup_dir: data_dir.join("backups"),
            data_dir,
        }
    }

    /// Create the data/backup directories and seed `quote-data.json` and
    /// `work-list.txt` from the embedded defaults when they do not exist.
    ///
    /// Existing files are never overwritten, even when empty or corrupt.
    pub fn ensure_ready(&self) -> Result<(), String> {
        fs::create_dir_all(&self.data_dir)
            .map_err(|error| format!("无法创建数据目录 {}：{error}", self.data_dir.display()))?;
        fs::create_dir_all(&self.backup_dir)
            .map_err(|error| format!("无法创建备份目录 {}：{error}", self.backup_dir.display()))?;
        write_seed_if_missing(&self.book_file, DEFAULT_BOOK_JSON, "价目库")?;
        write_seed_if_missing(&self.work_list_file, DEFAULT_WORK_LIST, "工作清单")?;
        Ok(())
    }
}

fn write_seed_if_missing(path: &Path, content: &str, label: &str) -> Result<(), String> {
    match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(mut file) => {
            let result = file
                .write_all(content.as_bytes())
                .and_then(|()| file.flush());
            drop(file);
            if let Err(error) = result {
                let _ = fs::remove_file(path);
                return Err(format!(
                    "写入默认{label}失败（{}）：{error}",
                    path.display()
                ));
            }
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(format!(
            "无法创建默认{label}文件（{}）：{error}",
            path.display()
        )),
    }
}

// ---------------------------------------------------------------------------
// Config
// ---------------------------------------------------------------------------

fn default_base_url() -> String {
    DEFAULT_BASE_URL.to_string()
}

fn default_model() -> String {
    DEFAULT_MODEL.to_string()
}

fn default_reasoning_effort() -> String {
    DEFAULT_REASONING_EFFORT.to_string()
}

/// Whether a base URL points at an official DeepSeek host. An empty base URL
/// means the built-in DeepSeek default.
pub fn is_deepseek_endpoint(base_url: &str) -> bool {
    let trimmed = base_url.trim();
    if trimmed.is_empty() {
        return true;
    }
    let rest = trimmed
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(trimmed);
    let authority = rest.split('/').next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    let host = host_port
        .split(':')
        .next()
        .unwrap_or("")
        .trim_end_matches('.')
        .to_ascii_lowercase();
    host == "deepseek.com" || host.ends_with(".deepseek.com")
}

/// Retired DeepSeek aliases (`deepseek-chat` / `deepseek-reasoner`) are mapped
/// to the current unified `deepseek-flash` model on official DeepSeek
/// endpoints. Custom OpenAI-compatible gateways keep the model name untouched.
pub fn migrate_model_alias(base_url: &str, model: &str) -> String {
    let trimmed = model.trim();
    if is_deepseek_endpoint(base_url)
        && matches!(trimmed, "deepseek-chat" | "deepseek-reasoner")
    {
        DEFAULT_MODEL.to_string()
    } else {
        trimmed.to_string()
    }
}

/// Normalise the thinking-effort value accepted by `reasoning_effort`.
///
/// Official levels are `none / low / high / max`. Compatibility aliases from
/// the API docs (`minimal`, `medium`, `xhigh`, `ultra`) are folded onto the
/// canonical levels; anything unknown falls back to the default `high`.
pub fn normalize_reasoning_effort(value: &str) -> String {
    match value.trim().to_ascii_lowercase().as_str() {
        "none" | "off" | "disabled" => "none".to_string(),
        "low" | "minimal" => "low".to_string(),
        "high" | "medium" | "xhigh" => "high".to_string(),
        "max" | "ultra" => "max".to_string(),
        _ => DEFAULT_REASONING_EFFORT.to_string(),
    }
}

/// Short Chinese label for a normalised reasoning-effort level.
pub fn effort_label(level: &str) -> &'static str {
    match level {
        "none" => "关闭",
        "low" => "低",
        "high" => "高",
        "max" => "最高",
        _ => "高",
    }
}

/// Contents of `config.json`. The API key is stored as plain text (the README
/// warns about this); use [`AppConfig::effective`] to apply environment
/// fallbacks without writing them back to disk.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default)]
    pub api_key: String,
    #[serde(default = "default_base_url")]
    pub base_url: String,
    #[serde(default = "default_model")]
    pub model: String,
    #[serde(default = "default_reasoning_effort")]
    pub reasoning_effort: String,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            api_key: String::new(),
            base_url: default_base_url(),
            model: default_model(),
            reasoning_effort: default_reasoning_effort(),
        }
    }
}

impl AppConfig {
    /// Resolve blank fields for one API call or status display.
    ///
    /// `api_key`, `base_url`, `model` and `reasoning_effort` fall back to
    /// `DEEPSEEK_API_KEY`, `DEEPSEEK_BASE_URL`, `DEEPSEEK_MODEL` and
    /// `DEEPSEEK_REASONING_EFFORT` respectively. Retired DeepSeek model
    /// aliases are migrated for official endpoints. Values are trimmed and
    /// nothing is persisted by this method.
    pub fn effective(self) -> Self {
        let base_url = non_empty_or_env(&self.base_url, BASE_URL_ENV);
        let model = migrate_model_alias(&base_url, &non_empty_or_env(&self.model, MODEL_ENV));
        let reasoning_effort =
            normalize_reasoning_effort(&non_empty_or_env(&self.reasoning_effort, EFFORT_ENV));
        Self {
            api_key: non_empty_or_env(&self.api_key, API_KEY_ENV),
            base_url,
            model,
            reasoning_effort,
        }
    }
}

/// 三段式工作区（侧栏 / 对话 / 报价）的手动栏宽偏好，存于 `layout.json`。
///
/// 宽度单位是逻辑像素，`None` 表示没手动调过、按窗口宽度自动分配。加载后会在
/// 显示时按窗口大小和最小栏宽重新夹紧，所以窗口变窄或文件里写了越界值都不会把
/// 某一栏挤没。
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LayoutPrefs {
    #[serde(default)]
    pub sidebar_width: Option<f32>,
    #[serde(default)]
    pub chat_width: Option<f32>,
}

fn non_empty_or_env(value: &str, env_key: &str) -> String {
    let trimmed = value.trim();
    if !trimmed.is_empty() {
        return trimmed.to_string();
    }
    env::var(env_key)
        .map(|value| value.trim().to_string())
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Chat session value types
// ---------------------------------------------------------------------------

/// One successful `watch_quote` execution shown under an assistant message.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolActivity {
    /// Tool action: `quote`, `find`, `set_price` or `add_item`.
    pub action: String,
    /// Short human-readable label from the quote core (`ActionOutcome.activity`).
    pub label: String,
    /// Whether this call changed the price book or the work list.
    pub changed: bool,
}

/// One chat message stored in `sessions.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub activities: Vec<ToolActivity>,
    /// Assistant thinking trace returned by reasoning models. It is stored so
    /// follow-up tool-enabled requests can pass it back as required by the
    /// DeepSeek API. Empty for user messages and non-thinking replies.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reasoning_content: String,
    /// Aggregated token usage for this assistant turn (all model calls).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<TokenUsage>,
    /// Model identifier reported by the API for this turn, used for cost
    /// estimates. Empty for user messages and older sessions.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model: String,
}

/// One saved conversation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default)]
    pub messages: Vec<ChatMessage>,
}

/// Current local time as `YYYY-MM-DD HH:MM:SS`, used for session/message
/// timestamps and backup names.
pub fn now_string() -> String {
    Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

/// A fresh random identifier (UUID v4) for sessions and messages.
pub fn new_id() -> String {
    Uuid::new_v4().to_string()
}

/// A blank session with a random id, title `新会话` and the current timestamp.
pub fn default_session() -> Session {
    let now = now_string();
    Session {
        id: new_id(),
        title: "新会话".to_string(),
        created_at: now.clone(),
        updated_at: now,
        messages: Vec::new(),
    }
}

/// Derive a session title from the first user message.
///
/// Takes the first non-blank line, trims it, collapses every run of whitespace
/// to a single ASCII space, and keeps at most 18 Unicode scalar values
/// (Chinese-safe). Returns `新会话` when nothing is left.
pub fn derive_title(text: &str) -> String {
    let Some(first_line) = text.lines().map(str::trim).find(|line| !line.is_empty()) else {
        return "新会话".to_string();
    };
    let normalized = first_line.split_whitespace().collect::<Vec<_>>().join(" ");
    let title: String = normalized.chars().take(18).collect();
    let title = title.trim_end();
    if title.is_empty() {
        "新会话".to_string()
    } else {
        title.to_string()
    }
}

// ---------------------------------------------------------------------------
// Atomic file helpers
// ---------------------------------------------------------------------------

fn unique_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0)
}

/// Encode a value as pretty JSON with a trailing newline. `serde_json` writes
/// non-ASCII characters (Chinese included) as literal UTF-8, never as `\uXXXX`.
fn pretty_json_bytes<T: Serialize + ?Sized>(value: &T, label: &str) -> Result<Vec<u8>, String> {
    let mut text =
        serde_json::to_string_pretty(value).map_err(|error| format!("序列化{label}失败：{error}"))?;
    text.push('\n');
    Ok(text.into_bytes())
}

/// Write `bytes` to `path` atomically:
///
/// 1. create a uniquely named sibling temp file `.quote-data.<pid>.<nanos>.tmp`
///    (the stem follows the target file name, e.g. `.work-list.<pid>.<nanos>.tmp`);
/// 2. write + flush + sync it;
/// 3. rename it over the destination;
/// 4. on any failure remove the temp file and report a Chinese error.
fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)
        .map_err(|error| format!("无法创建目录 {}：{error}", parent.display()))?;

    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("data");
    let stem = Path::new(file_name)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("data");
    let pid = std::process::id();

    let mut attempts = 0u32;
    let (temp_path, mut file) = loop {
        let candidate = parent.join(format!(".{stem}.{pid}.{}.tmp", unique_nanos()));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => break (candidate, file),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists && attempts < 100 => {
                attempts += 1;
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(error) => {
                return Err(format!(
                    "无法创建临时文件 {}：{error}",
                    candidate.display()
                ));
            }
        }
    };

    let write_result = file
        .write_all(bytes)
        .and_then(|()| file.flush())
        .and_then(|()| file.sync_all());
    drop(file);
    if let Err(error) = write_result {
        let _ = fs::remove_file(&temp_path);
        return Err(format!(
            "写入临时文件 {} 失败：{error}",
            temp_path.display()
        ));
    }

    if let Err(error) = fs::rename(&temp_path, path) {
        let _ = fs::remove_file(&temp_path);
        return Err(format!("保存文件 {} 失败：{error}", path.display()));
    }
    Ok(())
}

/// Parse a backup file name produced by [`Backend`]: `quote-data-<stamp>.json`
/// or `quote-data-<stamp>-<n>.json`, where `<stamp>` is `YYYYMMDD-HHMMSS`.
/// Returns a chronological sort key `(stamp, collision_index)`.
fn backup_sort_key(name: &str) -> Option<(String, u32)> {
    let rest = name.strip_prefix(BACKUP_PREFIX)?.strip_suffix(BACKUP_SUFFIX)?;
    let (stamp, suffix) = if rest.len() == 15 {
        (rest, 0u32)
    } else if rest.len() > 16 && rest.as_bytes().get(15) == Some(&b'-') {
        let (stamp, tail) = rest.split_at(15);
        let digits = tail.strip_prefix('-')?;
        if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        (stamp, digits.parse::<u32>().ok()?)
    } else {
        return None;
    };
    let bytes = stamp.as_bytes();
    if bytes.len() != 15 || bytes[8] != b'-' {
        return None;
    }
    if !bytes
        .iter()
        .enumerate()
        .all(|(index, byte)| index == 8 || byte.is_ascii_digit())
    {
        return None;
    }
    Some((stamp.to_string(), suffix))
}

// ---------------------------------------------------------------------------
// Backend
// ---------------------------------------------------------------------------

/// Shared application state: paths plus the price book behind an `Arc<Mutex<_>>`.
///
/// `Backend` is `Clone + Send + Sync`, so the UI and the background agent
/// worker can hold clones of the same instance. Configuration is deliberately
/// not cached: [`Backend::config`] re-reads `config.json` on every call so an
/// edited file takes effect immediately.
#[derive(Clone)]
pub struct Backend {
    pub paths: AppPaths,
    pub book: Arc<Mutex<QuoteBook>>,
}

impl Backend {
    /// Prepare the data directory, then load the price book.
    ///
    /// A missing book is replaced by the embedded seed (via `ensure_ready`).
    /// An existing but unreadable or corrupt book is reported with a clear
    /// Chinese error and is **never** silently reset or overwritten.
    pub fn open(paths: AppPaths) -> Result<Self, String> {
        paths.ensure_ready()?;
        let raw = fs::read_to_string(&paths.book_file).map_err(|error| {
            format!(
                "读取价目库失败（{}）：{error}。请检查文件是否存在且可读；为避免覆盖您的数据，程序不会自动重置。",
                paths.book_file.display()
            )
        })?;
        let book: QuoteBook = serde_json::from_str(&raw).map_err(|error| {
            format!(
                "价目库文件损坏，无法解析（{}）：{error}。为避免覆盖您的数据，程序不会自动重置，请修复该文件或从备份目录恢复后重试。",
                paths.book_file.display()
            )
        })?;
        Ok(Self {
            paths,
            book: Arc::new(Mutex::new(book)),
        })
    }

    fn lock_book(&self) -> MutexGuard<'_, QuoteBook> {
        // Our critical sections never panic intentionally; recover the data
        // instead of cascading a poison error into the UI.
        self.book
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// A cloned snapshot of the current price book (safe to use without holding
    /// the lock).
    pub fn book_snapshot(&self) -> QuoteBook {
        self.lock_book().clone()
    }

    /// Read `config.json`. A missing or corrupt file yields `AppConfig::default()`;
    /// a corrupt file is left on disk untouched.
    pub fn config(&self) -> AppConfig {
        fs::read_to_string(&self.paths.config_file)
            .ok()
            .and_then(|text| serde_json::from_str::<AppConfig>(&text).ok())
            .unwrap_or_default()
    }

    /// Save `config.json` atomically (pretty JSON, trailing newline). The API
    /// key is stored exactly as supplied.
    pub fn save_config(&self, config: &AppConfig) -> Result<(), String> {
        let bytes = pretty_json_bytes(config, "配置")?;
        atomic_write(&self.paths.config_file, &bytes)
    }

    /// Read `layout.json`. A missing or corrupt file yields the default
    /// (automatic widths) and is left untouched on disk.
    pub fn layout_prefs(&self) -> LayoutPrefs {
        fs::read_to_string(&self.paths.layout_file)
            .ok()
            .and_then(|text| serde_json::from_str::<LayoutPrefs>(&text).ok())
            .unwrap_or_default()
    }

    /// Save the manual pane widths atomically as pretty JSON.
    pub fn save_layout_prefs(&self, prefs: &LayoutPrefs) -> Result<(), String> {
        let bytes = pretty_json_bytes(prefs, "布局")?;
        atomic_write(&self.paths.layout_file, &bytes)
    }

    /// Load saved sessions. A missing or corrupt file yields an empty vector
    /// and is left untouched on disk.
    pub fn load_sessions(&self) -> Vec<Session> {
        fs::read_to_string(&self.paths.sessions_file)
            .ok()
            .and_then(|text| serde_json::from_str::<Vec<Session>>(&text).ok())
            .unwrap_or_default()
    }

    /// Save all sessions atomically as pretty JSON (UTF-8, Chinese unescaped,
    /// trailing newline).
    pub fn save_sessions(&self, sessions: &[Session]) -> Result<(), String> {
        let bytes = pretty_json_bytes(sessions, "会话")?;
        atomic_write(&self.paths.sessions_file, &bytes)
    }

    /// Current work-list text. Missing or unreadable files read as an empty
    /// string rather than panicking.
    pub fn work_list(&self) -> String {
        match fs::read(&self.paths.work_list_file) {
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Err(_) => String::new(),
        }
    }

    /// Save the work list atomically (UTF-8).
    pub fn save_work_list(&self, text: &str) -> Result<(), String> {
        atomic_write(&self.paths.work_list_file, text.as_bytes())
    }

    /// Quote the current work list against the current price book.
    pub fn quote_current(&self) -> QuoteResult {
        let book = self.lock_book();
        let work_list = self.work_list();
        quote_result(&book, &work_list)
    }

    /// Persist `text` as the work list, then quote it against the current book.
    /// If saving fails, the previous list stays on disk and `Err` is returned.
    pub fn save_work_list_and_quote(&self, text: &str) -> Result<QuoteResult, String> {
        self.save_work_list(text)?;
        Ok(self.quote_current())
    }

    /// Change one item's price by its exact item id.
    ///
    /// Invalid prices are rejected before anything is touched. On success the
    /// in-memory book and disk both reflect the change and a backup of the
    /// previous file exists. If the backup or disk write fails, memory stays at
    /// the old book and `Err` is returned.
    pub fn set_price(&self, item_id: &str, price: f64) -> Result<PriceChange, String> {
        let price = validate_price(price)?;
        let mut guard = self.lock_book();
        let mut candidate = guard.clone();
        let change = candidate.set_price(item_id, price)?;
        // `QuoteBook::set_price` documents `已改价：` as the authoritative
        // marker of a real write ("未修改：" / old == new means nothing changed).
        // Checking the message also covers legacy prices stored with more than
        // two decimals, which are not silently rewritten.
        if change.message.starts_with("已改价") {
            self.commit_book(&mut guard, candidate)?;
        }
        Ok(change)
    }

    /// Replace every editable field of one item (price included) by item id.
    pub fn update_item(
        &self,
        item_id: &str,
        repair_item: &str,
        color: &str,
        remark: &str,
        price: f64,
    ) -> Result<BookRow, String> {
        let price = validate_price(price)?;
        let mut guard = self.lock_book();
        let mut candidate = guard.clone();
        let row = candidate.update_item(item_id, repair_item, color, remark, price)?;
        self.commit_book(&mut guard, candidate)?;
        Ok(row)
    }

    /// Manually delete one quote item by exact item id.
    ///
    /// When the deleted item was the last one under its model, the now-empty
    /// model is removed as well. The price book is backed up and atomically
    /// rewritten through [`Self::commit_book`], so failures leave memory and
    /// disk untouched.
    pub fn delete_item(&self, item_id: &str) -> Result<DeleteOutcome, String> {
        let mut guard = self.lock_book();
        let mut candidate = guard.clone();
        let outcome = candidate.delete_item(item_id)?;
        self.commit_book(&mut guard, candidate)?;
        Ok(outcome)
    }

    /// Add a quote row (and, with `category`, possibly a whole new model).
    pub fn add_item(&self, input: AddItemInput) -> Result<AddOutcome, String> {
        let input = AddItemInput {
            price: validate_price(input.price)?,
            ..input
        };
        let mut guard = self.lock_book();
        let mut candidate = guard.clone();
        let outcome = candidate.add_item(input)?;
        self.commit_book(&mut guard, candidate)?;
        Ok(outcome)
    }

    /// Rename a model (id, name or alias) without touching its items.
    ///
    /// Changes go through [`Self::commit_book`]: the previous book is backed
    /// up, written atomically and verified; on any failure memory and disk keep
    /// the old book. A same-name rename is a no-op that still returns `Ok`.
    pub fn rename_model(&self, model_ref: &str, new_name: &str) -> Result<ModelRename, String> {
        let mut guard = self.lock_book();
        let mut candidate = guard.clone();
        let outcome = candidate.rename_model(model_ref, new_name)?;
        if outcome.old_name != outcome.new_name {
            self.commit_book(&mut guard, candidate)?;
        }
        Ok(outcome)
    }

    /// Delete a whole model with all of its quote items.
    ///
    /// The work list is untouched (lines quoting the deleted model become
    /// pending on the next quote). Failures leave memory and disk untouched.
    pub fn delete_model(&self, model_ref: &str) -> Result<DeleteModelOutcome, String> {
        let mut guard = self.lock_book();
        let mut candidate = guard.clone();
        let outcome = candidate.delete_model(model_ref)?;
        self.commit_book(&mut guard, candidate)?;
        Ok(outcome)
    }

    /// Execute one `watch_quote` tool action on behalf of the agent worker.
    ///
    /// Thread-safe: the price-book mutex is held from reading the work list
    /// through persisting the results, so concurrent UI edits and tool calls
    /// cannot interleave. `changed` triggers backup + atomic book write;
    /// `work_list_changed` triggers an atomic work-list write. If any write
    /// fails, the in-memory book is restored and the turn fails with `Err`;
    /// when the work-list write fails after the book was already written, the
    /// previous book is also written back to disk.
    pub fn execute_quote_tool(
        &self,
        args: &serde_json::Value,
    ) -> Result<crate::quote::ActionOutcome, String> {
        let mut guard = self.lock_book();
        let before_book = guard.clone();
        let before_list = self.work_list();
        let mut work_list = before_list.clone();

        let outcome = match apply_action(&mut guard, &mut work_list, args) {
            Ok(outcome) => outcome,
            Err(error) => {
                *guard = before_book;
                return Err(error);
            }
        };

        // A no-op action must leave the in-memory book exactly as it was.
        if !outcome.changed {
            *guard = before_book.clone();
        }

        let book_bytes = if outcome.changed {
            match pretty_json_bytes(&*guard, "价目库") {
                Ok(bytes) => Some(bytes),
                Err(error) => {
                    *guard = before_book;
                    return Err(error);
                }
            }
        } else {
            None
        };

        // 1) Persist the price book: backup → atomic write → read-back verify.
        if let Some(bytes) = &book_bytes {
            if let Err(error) = self.backup_current_book() {
                *guard = before_book;
                return Err(error);
            }
            if let Err(error) = atomic_write(&self.paths.book_file, bytes) {
                *guard = before_book;
                return Err(error);
            }
            match read_back_book(&self.paths.book_file) {
                Ok(parsed) => *guard = parsed,
                Err(error) => {
                    *guard = before_book.clone();
                    let restore = pretty_json_bytes(&before_book, "价目库")
                        .and_then(|old| atomic_write(&self.paths.book_file, &old));
                    return Err(match restore {
                        Ok(()) => format!("{error}。已恢复修改前的价目库，本次修改未生效。"),
                        Err(restore_error) => format!(
                            "{error}。恢复修改前的价目库失败：{restore_error}。请从备份目录 {} 手动恢复。",
                            self.paths.backup_dir.display()
                        ),
                    });
                }
            }
        }

        // 2) Persist the work list when it changed. If this fails after the
        //    book was written, compensate by restoring the old book file.
        if outcome.work_list_changed {
            if let Err(error) = atomic_write(&self.paths.work_list_file, work_list.as_bytes()) {
                *guard = before_book.clone();
                let mut message = format!("保存工作清单失败：{error}，本次修改未生效");
                if book_bytes.is_some() {
                    let restore = pretty_json_bytes(&before_book, "价目库")
                        .and_then(|old| atomic_write(&self.paths.book_file, &old));
                    match restore {
                        Ok(()) => message.push_str("，价目库已恢复为修改前的内容。"),
                        Err(restore_error) => message.push_str(&format!(
                            "，且恢复修改前的价目库失败：{restore_error}。请从备份目录 {} 手动恢复。",
                            self.paths.backup_dir.display()
                        )),
                    }
                } else {
                    message.push_str("，工作清单保持原样。");
                }
                return Err(message);
            }
        }

        Ok(outcome)
    }

    /// Backup names (`quote-data-*.json`), newest first. Empty when the backup
    /// directory is missing or unreadable.
    pub fn backup_files(&self) -> Vec<String> {
        let mut entries: Vec<(String, (String, u32))> = Vec::new();
        let Ok(read_dir) = fs::read_dir(&self.paths.backup_dir) else {
            return Vec::new();
        };
        for entry in read_dir.flatten() {
            let is_file = entry
                .file_type()
                .map(|file_type| file_type.is_file())
                .unwrap_or(false);
            if !is_file {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(key) = backup_sort_key(&name) {
                entries.push((name, key));
            }
        }
        entries.sort_by(|left, right| {
            right
                .1
                .cmp(&left.1)
                .then_with(|| right.0.cmp(&left.0))
        });
        entries.into_iter().map(|(name, _)| name).collect()
    }

    /// Backup + write `candidate` over `book_file`, verify by reading it back,
    /// and only then replace `*guard` with the parsed contents of the file.
    /// Callers pass an unmodified `guard` and a mutated `candidate`, so a
    /// failure here leaves both memory and disk at the previous state.
    fn commit_book(&self, guard: &mut QuoteBook, candidate: QuoteBook) -> Result<(), String> {
        self.backup_current_book()?;
        let bytes = pretty_json_bytes(&candidate, "价目库")?;
        atomic_write(&self.paths.book_file, &bytes)?;
        match read_back_book(&self.paths.book_file) {
            Ok(parsed) => {
                *guard = parsed;
                Ok(())
            }
            Err(error) => {
                let restore = pretty_json_bytes(&*guard, "价目库")
                    .and_then(|old| atomic_write(&self.paths.book_file, &old));
                match restore {
                    Ok(()) => Err(format!("{error}。已恢复修改前的价目库，本次修改未生效。")),
                    Err(restore_error) => Err(format!(
                        "{error}。恢复修改前的价目库失败：{restore_error}。请从备份目录 {} 手动恢复。",
                        self.paths.backup_dir.display()
                    )),
                }
            }
        }
    }

    /// Copy the current `quote-data.json` into `backup_dir` under
    /// `quote-data-YYYYMMDD-HHMMSS.json` (adding `-1`, `-2`, … on same-second
    /// collisions) and prune the directory to the newest 30 backups.
    fn backup_current_book(&self) -> Result<(), String> {
        let source = &self.paths.book_file;
        let bytes = match fs::read(source) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                return Err(format!(
                    "读取当前价目库以备份失败（{}）：{error}。本次修改未执行。",
                    source.display()
                ));
            }
        };
        fs::create_dir_all(&self.paths.backup_dir).map_err(|error| {
            format!(
                "无法创建备份目录 {}：{error}。本次修改未执行。",
                self.paths.backup_dir.display()
            )
        })?;
        let stamp = Local::now().format("%Y%m%d-%H%M%S");
        let mut suffix: u32 = 0;
        loop {
            let name = if suffix == 0 {
                format!("{BACKUP_PREFIX}{stamp}{BACKUP_SUFFIX}")
            } else {
                format!("{BACKUP_PREFIX}{stamp}-{suffix}{BACKUP_SUFFIX}")
            };
            let target = self.paths.backup_dir.join(&name);
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&target)
            {
                Ok(mut file) => {
                    let result = file.write_all(&bytes).and_then(|()| file.sync_all());
                    drop(file);
                    if let Err(error) = result {
                        let _ = fs::remove_file(&target);
                        return Err(format!(
                            "写入备份文件失败（{}）：{error}。本次修改未执行。",
                            target.display()
                        ));
                    }
                    break;
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    suffix = match suffix.checked_add(1) {
                        Some(next) if next <= 9999 => next,
                        _ => {
                            return Err(format!(
                                "同一秒内的备份文件过多，无法在 {} 生成新的备份。本次修改未执行。",
                                self.paths.backup_dir.display()
                            ));
                        }
                    };
                }
                Err(error) => {
                    return Err(format!(
                        "创建备份文件失败（{}）：{error}。本次修改未执行。",
                        target.display()
                    ));
                }
            }
        }
        self.prune_backups();
        Ok(())
    }

    /// Keep only the newest [`MAX_BACKUPS`] `quote-data-*.json` backups.
    /// Deletion failures are ignored so a locked old backup cannot block edits.
    fn prune_backups(&self) {
        let Ok(read_dir) = fs::read_dir(&self.paths.backup_dir) else {
            return;
        };
        let mut entries: Vec<((String, u32), PathBuf)> = Vec::new();
        for entry in read_dir.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(key) = backup_sort_key(&name) {
                entries.push((key, entry.path()));
            }
        }
        if entries.len() <= MAX_BACKUPS {
            return;
        }
        entries.sort_by(|left, right| left.0.cmp(&right.0));
        let excess = entries.len() - MAX_BACKUPS;
        for (_, path) in entries.into_iter().take(excess) {
            let _ = fs::remove_file(path);
        }
    }
}

/// Read `book_file` back from disk after writing and deserialize it.
fn read_back_book(path: &Path) -> Result<QuoteBook, String> {
    let raw = fs::read_to_string(path)
        .map_err(|error| format!("写入后回读价目库失败（{}）：{error}", path.display()))?;
    serde_json::from_str::<QuoteBook>(&raw).map_err(|error| {
        format!(
            "写入后回读校验失败，价目库无法反序列化（{}）：{error}",
            path.display()
        )
    })
}
