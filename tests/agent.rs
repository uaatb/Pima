//! End-to-end tests for the DeepSeek chat loop against a local mock HTTP server.
//!
//! Every test uses its own temporary data directory and a throw-away
//! `TcpListener` bound to `127.0.0.1:0`; nothing here talks to the real
//! DeepSeek API or touches `D:\agent\data`.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use quote_agent::agent::{
    AgentTurn, built_in_models, chat_completions_url, fetch_models, models_url,
    parse_model_routes, run_turn, system_prompt, tool_definition,
};
use quote_agent::quote::{QuoteBook, QuoteResult, quote_result};
use quote_agent::service::{
    AppConfig, AppPaths, Backend, ChatMessage, ToolActivity, now_string,
};

// ---------------------------------------------------------------------------
// Temp directory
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
            "quote-agent-agent-test-{}-{}-{}",
            std::process::id(),
            nanos,
            serial
        ));
        fs::create_dir_all(&path).expect("create temporary test directory");
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Open a fresh backend seeded from the embedded defaults in a temp directory.
fn fresh_backend() -> (TempDir, Backend) {
    let temp = TempDir::new();
    let paths = AppPaths::from_data_dir(temp.path.join("data"));
    let backend = Backend::open(paths).expect("open seeded test backend");
    (temp, backend)
}

// ---------------------------------------------------------------------------
// Environment lock (only for tests that depend on DEEPSEEK_* variables)
// ---------------------------------------------------------------------------

static ENV_LOCK: Mutex<()> = Mutex::new(());

const DEEPSEEK_ENV_VARS: [&str; 4] = [
    "DEEPSEEK_API_KEY",
    "DEEPSEEK_BASE_URL",
    "DEEPSEEK_MODEL",
    "DEEPSEEK_REASONING_EFFORT",
];

struct EnvRestore {
    saved: Vec<(&'static str, Option<OsString>)>,
    _lock: MutexGuard<'static, ()>,
}

/// Serialise env-dependent tests, clear the DEEPSEEK_* variables, and restore
/// them (still under the lock) when the guard is dropped.
fn clean_deepseek_env() -> EnvRestore {
    let lock = ENV_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut saved = Vec::new();
    for key in DEEPSEEK_ENV_VARS {
        let previous = std::env::var_os(key);
        saved.push((key, previous));
        // SAFETY: this is the only test module in this binary that mutates the
        // environment and it holds ENV_LOCK for the whole mutation window.
        unsafe {
            std::env::remove_var(key);
        }
    }
    EnvRestore { saved, _lock: lock }
}

impl Drop for EnvRestore {
    fn drop(&mut self) {
        for (key, value) in &self.saved {
            // SAFETY: ENV_LOCK is still held (the guard field is dropped after
            // this function returns), so no other test is reading env vars.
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
// Mock HTTP server
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct RecordedRequest {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: String,
    json: Value,
}

struct MockReply {
    status: u16,
    reason: &'static str,
    content_type: &'static str,
    body: String,
}

impl MockReply {
    fn json(value: Value) -> Self {
        Self {
            status: 200,
            reason: "OK",
            content_type: "application/json",
            body: value.to_string(),
        }
    }

    fn raw(status: u16, reason: &'static str, content_type: &'static str, body: &str) -> Self {
        Self {
            status,
            reason,
            content_type,
            body: body.to_string(),
        }
    }
}

struct MockServer {
    addr: SocketAddr,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn read_http_request(stream: &mut TcpStream) -> std::io::Result<RecordedRequest> {
    let mut buffer: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 8192];
    let header_end = loop {
        if let Some(position) = find_subslice(&buffer, b"\r\n\r\n") {
            break position;
        }
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "connection closed before request headers",
            ));
        }
        buffer.extend_from_slice(&chunk[..read]);
    };

    let header_text = String::from_utf8_lossy(&buffer[..header_end]).into_owned();
    let mut lines = header_text.split("\r\n");
    let request_line = lines.next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("").to_string();
    let path = target.split('?').next().unwrap_or("").to_string();

    let mut headers = HashMap::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }

    let content_length: usize = headers
        .get("content-length")
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let mut body_bytes = buffer[header_end + 4..].to_vec();
    while body_bytes.len() < content_length {
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        body_bytes.extend_from_slice(&chunk[..read]);
    }
    let body_len = content_length.min(body_bytes.len());
    body_bytes.truncate(body_len);
    let body = String::from_utf8_lossy(&body_bytes).into_owned();
    let json = serde_json::from_str(&body).unwrap_or(Value::Null);

    Ok(RecordedRequest {
        method,
        path,
        headers,
        body,
        json,
    })
}

fn write_http_response(stream: &mut TcpStream, reply: &MockReply) -> std::io::Result<()> {
    let body = reply.body.as_bytes();
    let head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n",
        reply.status,
        reply.reason,
        reply.content_type,
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}

impl MockServer {
    /// Start a server that replies to successive requests with `replies`, in
    /// order. Extra requests (bugs) get a 500 JSON error so tests fail loudly.
    fn start(replies: Vec<MockReply>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock HTTP listener");
        listener
            .set_nonblocking(true)
            .expect("set mock listener non-blocking");
        let addr = listener.local_addr().expect("mock listener address");
        let requests: Arc<Mutex<Vec<RecordedRequest>>> = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));

        let requests_for_thread = Arc::clone(&requests);
        let stop_for_thread = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            let mut replies = replies.into_iter();
            let deadline = Instant::now() + Duration::from_secs(30);
            while !stop_for_thread.load(Ordering::SeqCst) && Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut stream, _peer)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
                        let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
                        let reply = replies.next().unwrap_or_else(|| {
                            MockReply::raw(
                                500,
                                "Internal Server Error",
                                "application/json",
                                r#"{"error":{"message":"mock server: unexpected extra request"}}"#,
                            )
                        });
                        if let Ok(request) = read_http_request(&mut stream) {
                            requests_for_thread
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner())
                                .push(request);
                        }
                        let _ = write_http_response(&mut stream, &reply);
                        let _ = stream.shutdown(std::net::Shutdown::Both);
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            addr,
            requests,
            stop,
            handle: Some(handle),
        }
    }

    fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn v1_url(&self) -> String {
        format!("http://{}/v1", self.addr)
    }

    fn requests(&self) -> Vec<RecordedRequest> {
        self.requests
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

// ---------------------------------------------------------------------------
// Payload builders and small assertion helpers
// ---------------------------------------------------------------------------

fn message(role: &str, content: &str) -> ChatMessage {
    ChatMessage {
        id: format!("id-{role}-{}", content.len()),
        role: role.to_string(),
        content: content.to_string(),
        created_at: now_string(),
        activities: Vec::new(),
        reasoning_content: String::new(),
        usage: None,
        model: String::new(),
    }
}

fn user_message(content: &str) -> ChatMessage {
    message("user", content)
}

fn completion(content: &str) -> Value {
    json!({
        "id": "chatcmpl-test",
        "object": "chat.completion",
        "choices": [{
            "index": 0,
            "message": { "role": "assistant", "content": content },
            "finish_reason": "stop"
        }]
    })
}

fn tool_call_completion(calls: &[(&str, &str, &str)]) -> Value {
    let tool_calls: Vec<Value> = calls
        .iter()
        .map(|(id, name, arguments)| {
            json!({
                "id": id,
                "type": "function",
                "function": { "name": name, "arguments": arguments }
            })
        })
        .collect();
    json!({
        "id": "chatcmpl-test",
        "object": "chat.completion",
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": "",
                "tool_calls": tool_calls
            },
            "finish_reason": "tool_calls"
        }]
    })
}

fn with_reasoning(mut payload: Value, reasoning: &str) -> Value {
    payload["choices"][0]["message"]["reasoning_content"] = json!(reasoning);
    payload
}

fn with_usage(
    mut payload: Value,
    prompt: u64,
    completion: u64,
    cache_hit: u64,
    cache_miss: u64,
    reasoning: u64,
) -> Value {
    payload["model"] = json!("deepseek-flash");
    payload["usage"] = json!({
        "prompt_tokens": prompt,
        "completion_tokens": completion,
        "total_tokens": prompt + completion,
        "prompt_cache_hit_tokens": cache_hit,
        "prompt_cache_miss_tokens": cache_miss,
        "completion_tokens_details": { "reasoning_tokens": reasoning }
    });
    payload
}

fn test_config(server: &MockServer, api_key: &str) -> AppConfig {
    AppConfig {
        api_key: api_key.to_string(),
        base_url: server.v1_url(),
        model: "deepseek-chat".to_string(),
        reasoning_effort: "high".to_string(),
    }
}

/// `QuoteResult` does not implement `Serialize`/`PartialEq`; compare its full
/// observable content field by field.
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
        assert_eq!(left.items, right.items, "confirmed line items differ");
        assert_eq!(left.amount, right.amount);
    }
    for (left, right) in actual.pending.iter().zip(expected.pending.iter()) {
        assert_eq!(left.line_no, right.line_no);
        assert_eq!(left.raw, right.raw);
        assert_eq!(left.serial, right.serial);
        assert_eq!(left.reason, right.reason);
    }
}

fn assert_bearer(request: &RecordedRequest, api_key: &str) {
    let expected = format!("Bearer {api_key}");
    assert_eq!(
        request.headers.get("authorization").map(String::as_str),
        Some(expected.as_str()),
        "request must carry the Bearer API key"
    );
}

fn assert_json_content_type(request: &RecordedRequest) {
    let content_type = request
        .headers
        .get("content-type")
        .expect("Content-Type header");
    assert!(
        content_type.starts_with("application/json"),
        "unexpected Content-Type: {content_type}"
    );
}

fn assert_no_activities_in_request(request: &RecordedRequest) {
    assert!(
        !request.body.contains("activities"),
        "local `activities` must never be sent to the model"
    );
    assert!(
        !request.body.contains("activity-marker"),
        "local activity labels must never be sent to the model"
    );
}

/// Run one turn against a single canned reply and return both the result and
/// the recorded requests (cloned before the server is dropped).
fn run_single_reply(backend: &Backend, reply: MockReply) -> (Result<AgentTurn, String>, Vec<RecordedRequest>) {
    let server = MockServer::start(vec![reply]);
    let config = test_config(&server, "mock-test-single-reply");
    let result = run_turn(backend, &config, &[user_message("你好")]);
    let requests = server.requests();
    (result, requests)
}

fn assert_friendly_http_error(
    backend: &Backend,
    status: u16,
    reason: &'static str,
    content_type: &'static str,
    body: &str,
    expected: &str,
) {
    let server = MockServer::start(vec![MockReply::raw(status, reason, content_type, body)]);
    let api_key = "mock-super-secret-should-never-leak";
    let config = test_config(&server, api_key);
    let error = run_turn(backend, &config, &[user_message("gt6/46 换外屏多少钱")])
        .expect_err("an HTTP error must fail the turn");
    assert_eq!(error, expected);
    assert!(!error.contains(api_key), "API key leaked in error: {error}");
    assert_eq!(server.requests().len(), 1, "exactly one model call expected");
}

// ---------------------------------------------------------------------------
// Schema / prompt / URL helpers
// ---------------------------------------------------------------------------

#[test]
fn tool_definition_matches_the_watch_quote_contract() {
    let definition = tool_definition();
    assert_eq!(definition["type"], "function");
    assert_eq!(definition["function"]["name"], "watch_quote");

    let parameters = &definition["function"]["parameters"];
    assert_eq!(parameters["type"], "object");
    assert_eq!(parameters["additionalProperties"], false);
    assert_eq!(parameters["required"], json!(["action"]));
    assert_eq!(
        parameters["properties"]["action"]["enum"],
        json!([
            "quote",
            "find",
            "set_price",
            "add_item",
            "update_item",
            "delete_item",
            "rename_model",
            "delete_model"
        ])
    );

    let properties = parameters["properties"]
        .as_object()
        .expect("parameters.properties must be an object");
    let mut keys: Vec<&str> = properties.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "action", "category", "color", "id", "item", "model", "new_name", "price", "query",
            "remark", "text"
        ]
    );
    assert_eq!(properties["price"]["type"], "number");
    let query_description = properties["query"]["description"]
        .as_str()
        .expect("query description");
    for needle in ["别名可用", "gt6男款", "gt6女款", "不带新价格"] {
        assert!(
            query_description.contains(needle),
            "query description should mention {needle:?}: {query_description}"
        );
    }
    for field in [
        "text", "query", "id", "model", "item", "color", "remark", "category", "new_name",
    ] {
        assert_eq!(
            properties[field]["type"], "string",
            "{field} must be described as a string"
        );
    }

    let description = definition["function"]["description"]
        .as_str()
        .expect("tool description");
    for needle in [
        "quote",
        "text",
        "当前清单",
        "set_price",
        "不要带新价格",
        "add_item",
        "category",
        "不写入",
        "update_item",
        "new_name",
        "delete_item",
        "rename_model",
        "delete_model",
        "删整个型号",
    ] {
        assert!(
            description.contains(needle),
            "tool description should mention {needle:?}: {description}"
        );
    }
}

#[test]
fn system_prompt_covers_the_desktop_quote_rules() {
    let prompt = system_prompt();
    for needle in [
        "Pima",
        "watch_quote",
        "报价",
        "序列号",
        "后四位",
        "当前清单",
        "已改价",
        "未修改",
        "category",
        "自动保存",
        "手工保存",
        "已复制",
        "API Key",
        "编造",
        "待确认",
        "update_item",
        "delete_item",
        "rename_model",
        "delete_model",
        "new_name",
        "明确要求删除",
        "确认型号名",
        "型号常识",
        "46 = 男款",
        "41 = 女款",
        "43 只出现在陶瓷款里",
        "gt6男款 = GT6/46",
        "gt6女款 = GT6/41",
        "GT5Pro陶瓷款",
        "不要硬套",
        "set_price {query:\"gt6男款 更换外屏\", price:75}",
    ] {
        assert!(
            prompt.contains(needle),
            "system prompt should mention {needle:?}"
        );
    }
    assert!(
        !prompt.contains("你不能删除报价"),
        "the old no-delete rule must be gone: {prompt}"
    );
    assert!(prompt.contains("不要读写文件"), "prompt must forbid file access");
    // The prompt is regenerated per call and stays stable.
    assert_eq!(prompt, system_prompt());
}

#[test]
fn chat_completions_url_handles_every_base_url_shape() {
    assert_eq!(
        chat_completions_url(""),
        "https://api.deepseek.com/chat/completions"
    );
    assert_eq!(
        chat_completions_url("   "),
        "https://api.deepseek.com/chat/completions"
    );
    assert_eq!(
        chat_completions_url("https://api.deepseek.com"),
        "https://api.deepseek.com/chat/completions"
    );
    assert_eq!(
        chat_completions_url("https://api.deepseek.com/"),
        "https://api.deepseek.com/chat/completions"
    );
    assert_eq!(
        chat_completions_url("https://api.deepseek.com/v1"),
        "https://api.deepseek.com/v1/chat/completions"
    );
    assert_eq!(
        chat_completions_url("https://api.deepseek.com/v1/"),
        "https://api.deepseek.com/v1/chat/completions"
    );
    assert_eq!(
        chat_completions_url("https://api.deepseek.com/v1/chat/completions"),
        "https://api.deepseek.com/v1/chat/completions"
    );
    assert_eq!(
        chat_completions_url("https://api.deepseek.com/chat/completions/"),
        "https://api.deepseek.com/chat/completions"
    );
    assert_eq!(
        chat_completions_url("http://127.0.0.1:8080/proxy"),
        "http://127.0.0.1:8080/proxy/chat/completions"
    );
}

// ---------------------------------------------------------------------------
// Main happy path: one tool round, then a final answer
// ---------------------------------------------------------------------------

#[test]
fn turn_executes_set_price_tool_and_returns_final_answer() {
    let (_temp, backend) = fresh_backend();
    let args = json!({
        "action": "set_price",
        "query": "gt6/46 银色 更换中框组件",
        "price": 80
    })
    .to_string();
    let server = MockServer::start(vec![
        MockReply::json(tool_call_completion(&[("call_price_1", "watch_quote", &args)])),
        MockReply::json(completion(
            "  已将 GT6/46 银色「更换中框组件」的价格从 100 元调整为 80 元。  ",
        )),
    ]);
    let api_key = "mock-test-secret-key-123";
    let config = test_config(&server, api_key);

    // The user's first message carries a local activity that must not be sent.
    let mut history = vec![user_message("把 gt6/46 银色更换中框组件改成 80 元")];
    history[0].activities.push(ToolActivity {
        action: "quote".to_string(),
        label: "activity-marker".to_string(),
        changed: false,
    });

    let before = backend.book_snapshot().row("m9-8").expect("m9-8 exists");
    assert_eq!(before.price, 100.0, "seed price for m9-8");

    let turn = run_turn(&backend, &config, &history).expect("turn should succeed");

    // ---- AgentTurn ------------------------------------------------------
    assert_eq!(
        turn.content,
        "已将 GT6/46 银色「更换中框组件」的价格从 100 元调整为 80 元。"
    );
    assert!(turn.book_changed, "book_changed must be set for set_price");
    assert!(
        !turn.work_list_changed,
        "set_price does not change the work list"
    );
    assert_eq!(turn.activities.len(), 1, "one successful tool activity");
    let activity = &turn.activities[0];
    assert_eq!(activity.action, "set_price");
    assert!(activity.changed, "activity.changed must cover book changes");
    assert!(!activity.label.is_empty(), "activity label must come from ActionOutcome");
    assert!(
        activity.label.contains("改价") || activity.label.contains("价格"),
        "unexpected activity label: {}",
        activity.label
    );

    // ---- Shared state, disk and backup ---------------------------------
    let after = backend.book_snapshot().row("m9-8").expect("m9-8 still exists");
    assert_eq!(after.price, 80.0, "in-memory book must reflect the new price");
    let disk_text = fs::read_to_string(&backend.paths.book_file).expect("read book file");
    assert!(disk_text.ends_with('\n'), "book file ends with a newline");
    assert!(
        disk_text.contains("更换中框组件"),
        "book JSON must keep raw UTF-8 Chinese (no \\u escapes)"
    );
    let disk_book: QuoteBook = serde_json::from_str(&disk_text).expect("disk book parses");
    assert_eq!(disk_book.row("m9-8").expect("disk m9-8").price, 80.0);
    assert_eq!(disk_book.total_items(), 215);
    assert_eq!(disk_book.models.len(), 28);

    let backups = backend.backup_files();
    assert_eq!(backups.len(), 1, "one backup for one price change");
    let backup_text =
        fs::read_to_string(backend.paths.backup_dir.join(&backups[0])).expect("read backup");
    let backup_book: QuoteBook = serde_json::from_str(&backup_text).expect("backup parses");
    assert_eq!(
        backup_book.row("m9-8").expect("backup m9-8").price,
        100.0,
        "backup must contain the pre-change book"
    );
    assert_eq!(backend.book_snapshot().total_items(), 215);

    // ---- Recorded HTTP requests ----------------------------------------
    let requests = server.requests();
    assert_eq!(requests.len(), 2, "one tool round + one final round");

    let first = &requests[0];
    assert_eq!(first.method, "POST");
    assert_eq!(first.path, "/v1/chat/completions");
    assert_bearer(first, api_key);
    assert_json_content_type(first);
    assert_no_activities_in_request(first);
    let body = &first.json;
    assert_eq!(body["model"], "deepseek-chat");
    assert_eq!(body["stream"], false);
    assert_eq!(body["tool_choice"], "auto");
    assert_eq!(body["temperature"], 0.2);
    assert_eq!(body["tools"], json!([tool_definition()]));
    let messages = body["messages"].as_array().expect("messages array");
    assert_eq!(messages.len(), 2, "system + first user message");
    assert_eq!(messages[0]["role"], "system");
    assert_eq!(messages[0]["content"], system_prompt());
    assert_eq!(messages[1]["role"], "user");
    assert_eq!(messages[1]["content"], "把 gt6/46 银色更换中框组件改成 80 元");
    assert!(
        messages[1].get("activities").is_none(),
        "activities must not be forwarded"
    );

    let second = &requests[1];
    assert_eq!(second.method, "POST");
    assert_eq!(second.path, "/v1/chat/completions");
    assert_bearer(second, api_key);
    assert_json_content_type(second);
    assert_eq!(second.json["tools"], json!([tool_definition()]));
    let messages = second.json["messages"]
        .as_array()
        .expect("second messages array");
    assert_eq!(messages.len(), 4, "system + user + assistant(tool_calls) + tool");
    assert_eq!(messages[0]["role"], "system");
    assert_eq!(messages[1], json!({"role": "user", "content": "把 gt6/46 银色更换中框组件改成 80 元"}));
    assert_eq!(messages[2]["role"], "assistant");
    let tool_calls = messages[2]["tool_calls"]
        .as_array()
        .expect("assistant message keeps tool_calls");
    assert_eq!(tool_calls.len(), 1);
    assert_eq!(tool_calls[0]["id"], "call_price_1");
    assert_eq!(tool_calls[0]["function"]["name"], "watch_quote");
    assert_eq!(tool_calls[0]["function"]["arguments"], args);
    assert_eq!(messages[3]["role"], "tool");
    assert_eq!(messages[3]["tool_call_id"], "call_price_1");
    let tool_content = messages[3]["content"].as_str().expect("tool content");
    assert!(
        tool_content.contains("已改价") && tool_content.contains("80"),
        "tool message must carry ActionOutcome.message: {tool_content}"
    );
    assert!(
        tool_content.contains("100"),
        "tool message should mention the old price: {tool_content}"
    );
}

#[test]
fn turn_executes_update_rename_and_delete_tools() {
    let (_temp, backend) = fresh_backend();
    let edit_args = json!({
        "action": "update_item",
        "id": "m9-8",
        "new_name": "更换外框",
        "price": 120
    })
    .to_string();
    let rename_model_args = json!({
        "action": "rename_model",
        "model": "GT7/42",
        "new_name": "GT7/42 新款"
    })
    .to_string();
    let delete_item_args = json!({
        "action": "delete_item",
        "id": "m7-13"
    })
    .to_string();
    let delete_model_args = json!({
        "action": "delete_model",
        "model": "GT6/41"
    })
    .to_string();
    let server = MockServer::start(vec![
        MockReply::json(tool_call_completion(&[
            ("call_edit_1", "watch_quote", &edit_args),
            ("call_rename_model_1", "watch_quote", &rename_model_args),
            ("call_delete_item_1", "watch_quote", &delete_item_args),
            ("call_delete_model_1", "watch_quote", &delete_model_args),
        ])),
        MockReply::json(completion("已改好。")),
    ]);
    let config = test_config(&server, "mock-test-edit-tools");

    let turn = run_turn(
        &backend,
        &config,
        &[user_message(
            "把 GT6/46 的更换中框组件改名为更换外框并改成 120 元，GT7/42 改名为 GT7/42 新款，删除 GT5Pro 黑色偏光外屏和 GT6/41 整个型号",
        )],
    )
    .expect("edit turn should succeed");

    assert_eq!(turn.content, "已改好。");
    assert!(
        turn.book_changed,
        "book_changed must cover update/rename/delete tools"
    );
    assert!(
        !turn.work_list_changed,
        "none of these tools touches the work list"
    );
    assert_eq!(turn.activities.len(), 4);
    let actions: Vec<&str> = turn.activities.iter().map(|a| a.action.as_str()).collect();
    assert_eq!(
        actions,
        ["update_item", "rename_model", "delete_item", "delete_model"]
    );
    assert!(
        turn.activities.iter().all(|a| a.changed),
        "all four tools changed the book"
    );
    assert!(
        turn.activities[0].label.contains("更换外框"),
        "{}",
        turn.activities[0].label
    );
    assert!(
        turn.activities[1].label.contains("GT7/42 新款"),
        "{}",
        turn.activities[1].label
    );
    assert!(
        turn.activities[2].label.contains("删除报价"),
        "{}",
        turn.activities[2].label
    );
    assert!(
        turn.activities[3].label.contains("删除型号"),
        "{}",
        turn.activities[3].label
    );

    let book = backend.book_snapshot();
    let edited = book.row("m9-8").expect("m9-8 still exists");
    assert_eq!(edited.repair_item, "更换外框");
    assert_eq!(edited.price, 120.0);
    assert_eq!(edited.color, "银色");
    assert!(
        book.models
            .iter()
            .any(|model| model.id == "m28" && model.name == "GT7/42 新款")
    );
    assert!(book.row("m7-13").is_none(), "delete_item removed m7-13");
    assert!(book.row("m7-12").is_some(), "neighbouring rows survive delete_item");
    assert!(
        book.models.iter().all(|model| model.id != "m10"),
        "delete_model removed GT6/41"
    );
    assert_eq!(book.models.len(), 27);
    assert_eq!(
        book.total_items(),
        215 - 1 - 7,
        "one deleted item plus seven from GT6/41"
    );

    // On disk the same changes are present, raw UTF-8 Chinese preserved.
    let disk_text = fs::read_to_string(&backend.paths.book_file).expect("read book file");
    assert!(disk_text.contains("更换外框") && disk_text.contains("GT7/42 新款"));
    let disk_book: QuoteBook = serde_json::from_str(&disk_text).expect("disk book parses");
    assert_eq!(disk_book.models.len(), 27);
    assert_eq!(disk_book.total_items(), 207);

    // The second request carries all four tool results back to the model.
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    let messages = requests[1].json["messages"].as_array().expect("messages");
    let tool_messages: Vec<&str> = messages
        .iter()
        .filter(|message| message["role"] == "tool")
        .filter_map(|message| message["content"].as_str())
        .collect();
    assert_eq!(tool_messages.len(), 4);
    assert!(tool_messages[0].contains("已修改"), "{}", tool_messages[0]);
    assert!(tool_messages[1].contains("已改型号名"), "{}", tool_messages[1]);
    assert!(tool_messages[2].starts_with("已删除："), "{}", tool_messages[2]);
    assert!(tool_messages[3].starts_with("已删除型号："), "{}", tool_messages[3]);
}

#[test]
fn turn_executes_quote_tool_and_persists_the_work_list() {
    let (_temp, backend) = fresh_backend();
    let list_text = "gt6/46 银色 0179 换中框\ngt7/42 银色 2649 换外屏\n";
    let args = json!({"action": "quote", "text": list_text}).to_string();
    let server = MockServer::start(vec![
        MockReply::json(tool_call_completion(&[("call_quote_1", "watch_quote", &args)])),
        MockReply::json(completion("报价单已按新清单生成，请查看右侧。")),
    ]);
    let config = test_config(&server, "mock-test-quote");
    let book_before = fs::read(&backend.paths.book_file).expect("book bytes before");

    let turn = run_turn(
        &backend,
        &config,
        &[user_message("按这个清单报价：\ngt6/46 银色 0179 换中框\ngt7/42 银色 2649 换外屏")],
    )
    .expect("quote turn should succeed");

    assert_eq!(turn.content, "报价单已按新清单生成，请查看右侧。");
    assert!(
        turn.work_list_changed,
        "quote with text must report work_list_changed"
    );
    assert!(!turn.book_changed, "quote never changes the price book");
    assert_eq!(turn.activities.len(), 1);
    assert_eq!(turn.activities[0].action, "quote");
    assert!(
        turn.activities[0].changed,
        "work_list_changed must count as changed on the activity"
    );

    let saved = backend.work_list();
    assert!(
        saved.contains("gt6/46 银色 0179 换中框"),
        "work-list.txt must contain the saved list: {saved:?}"
    );
    let quote_now = backend.quote_current();
    let expected = quote_result(&backend.book_snapshot(), &saved);
    assert_same_quote(&quote_now, &expected);
    assert!(
        quote_now.total > 0.0,
        "the saved list should quote to a positive total: {}",
        quote_now.total
    );

    // quote does not touch the price book or create backups.
    assert_eq!(
        fs::read(&backend.paths.book_file).expect("book bytes after"),
        book_before,
        "quote must not rewrite quote-data.json"
    );
    assert!(backend.backup_files().is_empty(), "quote must not create backups");

    // The tool message fed back to the model is the ActionOutcome message.
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    let messages = requests[1].json["messages"].as_array().expect("messages");
    assert_eq!(messages.len(), 4);
    assert_eq!(messages[3]["role"], "tool");
    assert_eq!(messages[3]["tool_call_id"], "call_quote_1");
    let tool_content = messages[3]["content"].as_str().expect("tool content");
    assert!(
        tool_content.contains("报价") || tool_content.contains('¥'),
        "tool message should contain the quote message: {tool_content}"
    );
}

#[test]
fn turn_quote_with_pending_items_passes_followup_hint_to_model() {
    let (_temp, backend) = fresh_backend();
    let list_text = "gt6/42 换外屏\n";
    let args = json!({"action": "quote", "text": list_text}).to_string();
    let server = MockServer::start(vec![
        MockReply::json(tool_call_completion(&[(
            "call_quote_pending",
            "watch_quote",
            &args,
        )])),
        MockReply::json(completion("gt6/42 价目库里没有，已列出相近型号。")),
    ]);
    let config = test_config(&server, "mock-test-pending");
    let turn = run_turn(&backend, &config, &[user_message("gt6/42 换外屏")])
        .expect("pending quote turn should succeed");
    assert_eq!(turn.activities.len(), 1);
    assert!(turn.activities[0].changed, "quote with text saves the work list");

    // The tool result fed back to the model carries the pending follow-up hint.
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    let messages = requests[1].json["messages"].as_array().expect("messages");
    let tool_content = messages[3]["content"].as_str().expect("tool content");
    assert!(tool_content.contains("待确认"), "{tool_content}");
    assert!(tool_content.contains("提示："), "{tool_content}");
    assert!(tool_content.contains("find"), "{tool_content}");

    // The right-hand quote panel result itself stays clean.
    let quoted = backend.quote_current();
    assert_eq!(quoted.pending.len(), 1);
    assert!(!quoted.markdown.contains("提示："));
}

// ---------------------------------------------------------------------------
// History filtering and request shape
// ---------------------------------------------------------------------------

#[test]
fn history_is_filtered_to_recent_user_and_assistant_messages() {
    let (_temp, backend) = fresh_backend();
    let server = MockServer::start(vec![MockReply::json(completion("好的。"))]);
    let config = test_config(&server, "mock-test-history");

    // Noise that must be dropped: system/tool roles and blank content.
    let mut history = vec![
        message("system", "system-noise"),
        message("tool", "tool-noise"),
        message("assistant", "   "),
        user_message("\n\t "),
    ];
    // 31 eligible messages: 15 (user, assistant) pairs followed by a user.
    for index in 0..15 {
        history.push(user_message(&format!("问题 {index}")));
        history.push(message("assistant", &format!("回答 {index}")));
    }
    history.push(user_message("最后的问题"));

    let turn = run_turn(&backend, &config, &history).expect("turn should succeed");
    assert_eq!(turn.content, "好的。");
    assert!(turn.activities.is_empty());
    assert!(!turn.book_changed && !turn.work_list_changed);

    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.method, "POST");
    // The mock server's base URL ends in `/v1`; both forms resolve to the
    // OpenAI-compatible `/chat/completions` path.
    assert_eq!(request.path, "/v1/chat/completions");
    assert_bearer(request, "mock-test-history");
    assert_no_activities_in_request(request);

    let messages = request.json["messages"].as_array().expect("messages");
    assert_eq!(messages.len(), 25, "system + the most recent 24 eligible messages");
    assert_eq!(messages[0]["role"], "system");
    assert_eq!(messages[0]["content"], system_prompt());

    // Last 24 eligible: 回答 3, 问题 4, 回答 4, ... 回答 14, 最后的问题.
    assert_eq!(
        messages[1],
        json!({"role": "assistant", "content": "回答 3", "reasoning_content": ""}),
        "assistant turns carry an empty reasoning_content when none was stored"
    );
    assert_eq!(messages[2], json!({"role": "user", "content": "问题 4"}));
    let last = messages.last().expect("last message");
    assert_eq!(last["role"], "user", "normal path ends with the user's message");
    assert_eq!(last["content"], "最后的问题");
    assert_eq!(
        messages[23],
        json!({"role": "assistant", "content": "回答 14", "reasoning_content": ""})
    );

    for entry in messages {
        let object = entry.as_object().expect("message object");
        assert!(matches!(object["role"].as_str(), Some("system" | "user" | "assistant")));
        if object["role"] == "assistant" {
            assert_eq!(object.len(), 3, "assistant keeps role, content, reasoning_content: {entry}");
            assert_eq!(object["reasoning_content"], "");
        } else {
            assert_eq!(object.len(), 2, "only role + content are sent: {entry}");
        }
        let content = object["content"].as_str().expect("content string");
        assert!(!content.trim().is_empty(), "blank messages must be dropped");
    }
    for noise in ["system-noise", "tool-noise", "问题 0", "回答 0", "问题 3"] {
        assert!(
            !request.body.contains(noise),
            "{noise:?} should have been filtered out of the request"
        );
    }
}

#[test]
fn blank_model_falls_back_to_deepseek_flash() {
    let _env = clean_deepseek_env();
    let (_temp, backend) = fresh_backend();
    let server = MockServer::start(vec![MockReply::json(completion("你好！"))]);
    let config = AppConfig {
        api_key: "mock-test-blank-model".to_string(),
        base_url: server.v1_url(),
        model: "   ".to_string(),
        reasoning_effort: "high".to_string(),
    };
    let turn = run_turn(&backend, &config, &[user_message("你好")]).expect("turn should succeed");
    assert_eq!(turn.content, "你好！");
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].json["model"], "deepseek-flash");
    assert_bearer(&requests[0], "mock-test-blank-model");
}

// ---------------------------------------------------------------------------
// Error mapping
// ---------------------------------------------------------------------------

#[test]
fn missing_api_key_is_reported_before_any_request() {
    let _env = clean_deepseek_env();
    let (_temp, backend) = fresh_backend();
    let config = AppConfig {
        api_key: String::new(),
        base_url: "http://127.0.0.1:1/should-never-be-called".to_string(),
        model: "deepseek-chat".to_string(),
        reasoning_effort: "high".to_string(),
    };
    let error = run_turn(&backend, &config, &[user_message("查价")])
        .expect_err("missing API key must fail immediately");
    assert_eq!(
        error,
        "还没有配置 DeepSeek API Key，请在左下角「设置」中填写。"
    );
}

#[test]
fn http_errors_are_mapped_to_friendly_chinese_messages() {
    let (_temp, backend) = fresh_backend();
    let invalid_key = "DeepSeek API Key 无效或已失效，请在左下角「设置」中检查。";

    assert_friendly_http_error(
        &backend,
        401,
        "Unauthorized",
        "application/json",
        r#"{"error":{"message":"Authentication Fails, Your api key is invalid","type":"authentication_error"}}"#,
        invalid_key,
    );
    assert_friendly_http_error(
        &backend,
        403,
        "Forbidden",
        "application/json",
        r#"{"error":{"message":"Forbidden"}}"#,
        invalid_key,
    );
    assert_friendly_http_error(
        &backend,
        402,
        "Payment Required",
        "application/json",
        r#"{"error":{"message":"Insufficient Balance"}}"#,
        "DeepSeek 账户余额不足，请检查账户。",
    );
    assert_friendly_http_error(
        &backend,
        429,
        "Too Many Requests",
        "application/json",
        r#"{"error":{"message":"Rate Limit Reached"}}"#,
        "DeepSeek 请求过于频繁，请稍后再试。",
    );
    assert_friendly_http_error(
        &backend,
        500,
        "Internal Server Error",
        "application/json",
        r#"{"error":{"message":"Internal boom"}}"#,
        "DeepSeek 请求失败（HTTP 500）：Internal boom",
    );
    assert_friendly_http_error(
        &backend,
        400,
        "Bad Request",
        "application/json",
        r#"{"error":{"message":"Model Not Exist"}}"#,
        "DeepSeek 请求失败（HTTP 400）：Model Not Exist",
    );
    // A non-JSON error body degrades to a short readable snippet.
    assert_friendly_http_error(
        &backend,
        503,
        "Service Unavailable",
        "text/plain",
        "upstream unavailable",
        "DeepSeek 请求失败（HTTP 503）：upstream unavailable",
    );
}

#[test]
fn transport_errors_are_friendly_and_never_leak_the_key() {
    let (_temp, backend) = fresh_backend();
    // Bind and immediately drop a listener to obtain a port nobody listens on.
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    let addr = listener.local_addr().expect("ephemeral address");
    drop(listener);

    let api_key = "mock-transport-secret";
    let config = AppConfig {
        api_key: api_key.to_string(),
        base_url: format!("http://{addr}"),
        model: "deepseek-chat".to_string(),
        reasoning_effort: "high".to_string(),
    };
    let error = run_turn(&backend, &config, &[user_message("你好")])
        .expect_err("connection to a closed port must fail");
    assert!(
        error.starts_with("无法连接 DeepSeek："),
        "unexpected transport error prefix: {error}"
    );
    assert!(
        error.ends_with("请检查网络或 API 地址。"),
        "unexpected transport error suffix: {error}"
    );
    assert!(!error.contains(api_key), "API key leaked in error: {error}");
}

#[test]
fn malformed_json_and_bad_payloads_return_clear_errors() {
    let (_temp, backend) = fresh_backend();

    // 200 OK but the body is not JSON at all.
    let (result, requests) = run_single_reply(
        &backend,
        MockReply::raw(200, "OK", "text/html", "<html>gateway error</html>"),
    );
    let error = result.expect_err("non-JSON body must fail");
    assert!(error.contains("DeepSeek"), "error should name DeepSeek: {error}");
    assert!(
        error.contains("JSON") && error.contains("解析失败"),
        "error should clearly mention the JSON parse failure: {error}"
    );
    assert_eq!(requests.len(), 1);

    // Valid JSON without choices.
    for payload in [json!({}), json!({"choices": []}), json!({"choices": [{}]})] {
        let (result, _) = run_single_reply(&backend, MockReply::json(payload));
        let error = result.expect_err("payload without choices[0].message must fail");
        assert_eq!(
            error, "DeepSeek 返回数据格式异常：缺少 choices[0].message。",
        );
    }

    // tool_calls of the wrong type is a format error, not a panic.
    let (result, _) = run_single_reply(
        &backend,
        MockReply::json(json!({
            "choices": [{"message": {"role": "assistant", "content": "x", "tool_calls": "oops"}}]
        })),
    );
    let error = result.expect_err("non-array tool_calls must fail");
    assert_eq!(error, "DeepSeek 返回数据格式异常：tool_calls 不是数组。");

    // Missing/null content with no tool calls yields a short, honest fallback.
    for payload in [
        json!({"choices": [{"message": {"role": "assistant", "content": null}}]}),
        json!({"choices": [{"message": {"role": "assistant", "content": "   "}}]}),
        json!({"choices": [{"message": {"role": "assistant"}}]}),
        json!({"choices": [{"message": {"role": "assistant", "content": "   ", "tool_calls": []}}]}),
    ] {
        let (result, _) = run_single_reply(&backend, MockReply::json(payload));
        let turn = result.expect("empty content without tool calls is not an error");
        assert_eq!(turn.content, "DeepSeek 没有返回文字内容，请重试。");
        assert!(turn.activities.is_empty());
        assert!(!turn.book_changed && !turn.work_list_changed);
    }
}

// ---------------------------------------------------------------------------
// Tool failure handling
// ---------------------------------------------------------------------------

#[test]
fn unknown_actions_bad_arguments_and_unknown_tools_become_tool_errors() {
    let (_temp, backend) = fresh_backend();
    let book_before = fs::read(&backend.paths.book_file).expect("book before");
    let list_before = fs::read(&backend.paths.work_list_file).expect("work list before");
    let target_before = backend.book_snapshot().row("m9-8").expect("m9-8").price;

    let bad_price = json!({"action": "set_price", "id": "m9-8", "price": "abc"}).to_string();
    let missing_target = json!({"action": "set_price", "price": 50}).to_string();
    let calls = [
        ("call_bad_action", "watch_quote", r#"{"action":"delete_all"}"#),
        ("call_bad_json", "watch_quote", "{not valid json"),
        ("call_wrong_tool", "delete_everything", r#"{"action":"quote"}"#),
        ("call_not_object", "watch_quote", "[1,2,3]"),
        ("call_bad_price", "watch_quote", bad_price.as_str()),
        ("call_missing_id", "watch_quote", missing_target.as_str()),
    ];
    let server = MockServer::start(vec![
        MockReply::json(tool_call_completion(&calls)),
        MockReply::json(completion("这些操作都没有执行，请检查参数后再试。")),
    ]);
    let config = test_config(&server, "mock-test-tool-errors");

    let turn = run_turn(&backend, &config, &[user_message("把 gt6/46 银色中框改成 50 元")])
        .expect("tool errors must not abort the turn");

    assert_eq!(turn.content, "这些操作都没有执行，请检查参数后再试。");
    assert!(
        turn.activities.is_empty(),
        "failed tool calls must not be recorded as activities: {:?}",
        turn.activities
    );
    assert!(!turn.book_changed, "failed calls must not report changes");
    assert!(!turn.work_list_changed);

    // Nothing was written anywhere.
    assert_eq!(backend.book_snapshot().row("m9-8").expect("m9-8").price, target_before);
    assert_eq!(fs::read(&backend.paths.book_file).expect("book after"), book_before);
    assert_eq!(
        fs::read(&backend.paths.work_list_file).expect("work list after"),
        list_before
    );
    assert!(
        backend.backup_files().is_empty(),
        "failed calls must not create backups"
    );

    let requests = server.requests();
    assert_eq!(requests.len(), 2, "all errors go back to the model in one round");
    let messages = requests[1].json["messages"]
        .as_array()
        .expect("second messages");
    // system + user + assistant(tool_calls) + 6 tool results
    assert_eq!(messages.len(), 9);
    let assistant = &messages[2];
    assert_eq!(assistant["role"], "assistant");
    assert_eq!(
        assistant["tool_calls"].as_array().expect("tool_calls").len(),
        6
    );

    let mut tool_messages: HashMap<&str, &str> = HashMap::new();
    for entry in &messages[3..] {
        assert_eq!(entry["role"], "tool", "every result must be a tool message");
        let id = entry["tool_call_id"].as_str().expect("tool_call_id");
        let content = entry["content"].as_str().expect("tool content");
        assert!(
            content.starts_with("工具错误："),
            "rejected calls must tell the model it was a tool error: {id} -> {content}"
        );
        tool_messages.insert(id, content);
    }
    assert_eq!(tool_messages.len(), 6, "one tool message per tool call id");
    assert!(tool_messages["call_bad_action"].contains("action 必须是"));
    assert!(tool_messages["call_bad_json"].contains("JSON"));
    assert!(
        tool_messages["call_wrong_tool"].contains("未知工具")
            && tool_messages["call_wrong_tool"].contains("delete_everything")
    );
    assert!(tool_messages["call_not_object"].contains("JSON 对象"));
    assert!(
        tool_messages["call_bad_price"].len() > "工具错误：".len(),
        "backend rejection must carry a reason"
    );
    assert!(
        tool_messages["call_missing_id"].len() > "工具错误：".len(),
        "missing target must carry a reason"
    );

    // The final answer request keeps the user message last before tool results
    // and still carries the same tools / auth.
    assert_bearer(&requests[1], "mock-test-tool-errors");
    assert_eq!(requests[1].json["tools"], json!([tool_definition()]));
}

#[test]
fn six_consecutive_tool_rounds_stop_with_a_clear_error() {
    let (_temp, backend) = fresh_backend();
    let book_before = fs::read(&backend.paths.book_file).expect("book before");
    let list_before = fs::read(&backend.paths.work_list_file).expect("work list before");

    // The model asks for a harmless `find` on every single round.
    let find_args = json!({"action": "find", "query": "gt6/46 银色 更换中框组件"}).to_string();
    let replies: Vec<MockReply> = (0..6)
        .map(|round| {
            let id = format!("call_round_{round}");
            MockReply::json(tool_call_completion(&[(
                id.as_str(),
                "watch_quote",
                find_args.as_str(),
            )]))
        })
        .collect();
    let server = MockServer::start(replies);
    let config = test_config(&server, "mock-test-round-limit");

    let error = run_turn(&backend, &config, &[user_message("gt6/46 银色换中框多少钱")])
        .expect_err("six tool rounds without a final answer must fail");
    assert_eq!(error, "DeepSeek 连续调用工具次数过多，已停止，请重试。");
    assert!(!error.contains("mock-test-round-limit"));

    let requests = server.requests();
    assert_eq!(requests.len(), 6, "at most six model calls per turn");
    for (index, request) in requests.iter().enumerate() {
        assert_bearer(request, "mock-test-round-limit");
        // Request n carries the results of rounds 0..n-1.
        let expected_messages = 1 + 1 + index * 2;
        assert_eq!(
            request.json["messages"].as_array().expect("messages").len(),
            expected_messages,
            "request {index} should carry previous tool results"
        );
        if index > 0 {
            let messages = request.json["messages"].as_array().expect("messages");
            let tool_message = messages.last().expect("tool message");
            assert_eq!(tool_message["role"], "tool");
            assert_eq!(
                tool_message["tool_call_id"],
                format!("call_round_{}", index - 1)
            );
        }
    }

    // find never writes; the sixth round's tool call is not executed.
    assert!(backend.backup_files().is_empty());
    assert_eq!(fs::read(&backend.paths.book_file).expect("book after"), book_before);
    assert_eq!(
        fs::read(&backend.paths.work_list_file).expect("work list after"),
        list_before
    );
}

// ---------------------------------------------------------------------------
// Environment fallback
// ---------------------------------------------------------------------------

#[test]
fn environment_fallbacks_are_used_for_calls_only() {
    let _env = clean_deepseek_env();
    let (_temp, backend) = fresh_backend();
    let server = MockServer::start(vec![MockReply::json(completion("已查询。"))]);

    let env_api_key = "mock-from-environment-only";
    let env_model = "deepseek-env-model";
    // SAFETY: ENV_LOCK is held by `_env` for the duration of this test.
    unsafe {
        std::env::set_var("DEEPSEEK_API_KEY", env_api_key);
        std::env::set_var("DEEPSEEK_BASE_URL", server.v1_url());
        std::env::set_var("DEEPSEEK_MODEL", env_model);
    }

    // All fields blank: effective() must pick up every variable.
    let config = AppConfig {
        api_key: String::new(),
        base_url: String::new(),
        model: String::new(),
        reasoning_effort: String::new(),
    };
    let turn = run_turn(&backend, &config, &[user_message("你好")]).expect("turn should succeed");
    assert_eq!(turn.content, "已查询。");

    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].path, "/v1/chat/completions");
    assert_bearer(&requests[0], env_api_key);
    assert_eq!(requests[0].json["model"], env_model);

    // Environment fallbacks are never persisted to config.json.
    assert!(
        !backend.paths.config_file.exists(),
        "run_turn must not write config.json"
    );
    let raw = backend.config();
    assert!(raw.api_key.is_empty(), "stored config stays empty");
    assert_eq!(raw.base_url, "https://api.deepseek.com");
    assert_eq!(raw.model, "deepseek-flash");
    assert_eq!(raw.reasoning_effort, "high");

    // Explicit config still wins over the environment.
    let explicit = AppConfig {
        api_key: "mock-explicit".to_string(),
        base_url: server.v1_url(),
        model: "deepseek-explicit".to_string(),
        reasoning_effort: "low".to_string(),
    };
    assert_eq!(explicit.clone().effective().api_key, "mock-explicit");
    let effective = explicit.effective();
    assert_eq!(effective.base_url, server.v1_url());
    assert_eq!(effective.model, "deepseek-explicit");
}

// ---------------------------------------------------------------------------
// Model routing, context metadata and thinking effort
// ---------------------------------------------------------------------------

#[test]
fn model_catalog_urls_and_metadata_are_normalised() {
    assert_eq!(models_url(""), "https://api.deepseek.com/models");
    assert_eq!(
        models_url("https://api.deepseek.com/v1"),
        "https://api.deepseek.com/v1/models"
    );
    assert_eq!(
        models_url("https://api.deepseek.com/v1/chat/completions/"),
        "https://api.deepseek.com/v1/models"
    );
    assert_eq!(
        models_url("https://api.deepseek.com/models"),
        "https://api.deepseek.com/models"
    );

    let built_in = built_in_models();
    assert_eq!(built_in.len(), 2);
    assert_eq!(built_in[0].id, "deepseek-flash");
    assert_eq!(built_in[0].name, "DeepSeek-V4.1-Flash");
    assert_eq!(built_in[0].context_window, Some(1_048_576));
    assert_eq!(built_in[0].max_output_tokens, Some(393_216));
    assert_eq!(built_in[0].default_effort.as_deref(), Some("high"));
    assert_eq!(built_in[0].effort_levels, ["low", "high", "max"]);
    assert_eq!(built_in[1].id, "deepseek-v4-pro");
    assert_eq!(built_in[1].input_modalities, ["text"]);

    // Metadata is optional; aliases fold onto canonical effort levels; entries
    // without an id are ignored.
    let payload = json!({
        "object": "list",
        "data": [
            {
                "id": "deepseek-flash",
                "name": "DeepSeek-V4.1-Flash",
                "context_window": 1048576,
                "max_output_tokens": 393216,
                "input_modalities": ["text", "image"],
                "effort": {
                    "supported_levels": ["low", "high", "max"],
                    "default_level": "high"
                }
            },
            {
                "id": "custom-x",
                "context_window": 131072,
                "max_output_tokens": "8192",
                "effort": {
                    "supported_levels": ["minimal", "medium", "ultra"],
                    "default_level": "ultra"
                }
            },
            { "name": "entry without an id" }
        ]
    });
    let parsed = parse_model_routes(&payload).expect("catalog parses");
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].name, "DeepSeek-V4.1-Flash");
    assert_eq!(parsed[0].context_window, Some(1_048_576));
    assert_eq!(parsed[0].input_modalities, ["text", "image"]);
    assert_eq!(parsed[1].name, "custom-x", "missing name falls back to the ID");
    assert_eq!(parsed[1].context_window, Some(131072));
    assert_eq!(parsed[1].max_output_tokens, Some(8192));
    assert_eq!(parsed[1].effort_levels, ["low", "high", "max"]);
    assert_eq!(parsed[1].default_effort.as_deref(), Some("max"));
    assert!(parsed[1].input_modalities.is_empty());

    assert!(parse_model_routes(&json!({ "object": "list" })).is_err());
    assert!(parse_model_routes(&json!({ "object": "list", "data": [] })).is_err());
}

#[test]
fn fetch_models_uses_models_endpoint_and_maps_errors() {
    let catalog = json!({
        "object": "list",
        "data": [{
            "id": "deepseek-v4-pro",
            "name": "DeepSeek-V4-Pro",
            "context_window": 1048576,
            "max_output_tokens": 393216,
            "input_modalities": ["text"],
            "effort": {
                "supported_levels": ["low", "high", "max"],
                "default_level": "high"
            }
        }]
    });
    let server = MockServer::start(vec![MockReply::json(catalog)]);
    let routes = fetch_models(&server.v1_url(), "mock-catalog-secret").expect("catalog fetched");
    assert_eq!(routes.len(), 1);
    assert_eq!(routes[0].id, "deepseek-v4-pro");
    assert_eq!(routes[0].context_window, Some(1_048_576));
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "GET");
    assert_eq!(requests[0].path, "/v1/models");
    assert_bearer(&requests[0], "mock-catalog-secret");

    let unauthorized = MockServer::start(vec![MockReply::raw(
        401,
        "Unauthorized",
        "application/json",
        r#"{"error":{"message":"Authentication Fails"}}"#,
    )]);
    let error = fetch_models(&unauthorized.v1_url(), "mock-catalog-secret-bad")
        .expect_err("401 must not look like success");
    assert!(error.contains("API Key 无效"), "unexpected error: {error}");
    assert!(!error.contains("mock-catalog-secret-bad"), "key leaked: {error}");

    let missing = MockServer::start(vec![MockReply::raw(
        404,
        "Not Found",
        "application/json",
        r#"{"error":{"message":"No route"}}"#,
    )]);
    let error = fetch_models(&missing.v1_url(), "mock-test").expect_err("404 must be reported");
    assert!(
        error.contains("不支持模型列表接口") && error.contains("手动填写模型 ID"),
        "unexpected error: {error}"
    );

    // A blank key fails locally without contacting the server.
    let uncalled = MockServer::start(vec![MockReply::json(json!({}))]);
    let error = fetch_models(&uncalled.v1_url(), "   ").expect_err("blank key must fail");
    assert!(error.contains("API Key"), "unexpected error: {error}");
    assert!(uncalled.requests().is_empty());
}

#[test]
fn thinking_effort_and_reasoning_content_roundtrip_through_tool_calls() {
    let _env = clean_deepseek_env();
    let (_temp, backend) = fresh_backend();
    let first = with_reasoning(
        tool_call_completion(&[(
            "call_find_think",
            "watch_quote",
            r#"{"action":"find","query":"GT6/46"}"#,
        )]),
        "先查一下 GT6/46 的目录价。",
    );
    let second = with_reasoning(
        completion("已查到，GT6/46 更换外屏 ¥70。"),
        "确认目录价为 70 元。",
    );
    let server = MockServer::start(vec![MockReply::json(first), MockReply::json(second)]);
    let mut config = test_config(&server, "mock-think-secret");
    config.reasoning_effort = "max".to_string();

    let turn = run_turn(&backend, &config, &[user_message("查一下 GT6/46 更换外屏")])
        .expect("thinking turn with tools should succeed");
    assert_eq!(turn.content, "已查到，GT6/46 更换外屏 ¥70。");
    assert_eq!(turn.reasoning_content, "确认目录价为 70 元。");
    assert_eq!(turn.activities.len(), 1);

    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].json["reasoning_effort"], "max");
    assert_eq!(requests[1].json["reasoning_effort"], "max");
    let second_messages = requests[1].json["messages"].as_array().expect("messages");
    let assistant = second_messages
        .iter()
        .find(|message| message["role"] == "assistant")
        .expect("assistant tool-call round");
    assert_eq!(
        assistant["reasoning_content"], "先查一下 GT6/46 的目录价。",
        "tool-enabled follow-ups must pass intermediate reasoning back"
    );
    assert!(assistant.get("tool_calls").is_some());

    // The final reasoning is stored on the assistant message and passed back
    // on the next user turn when thinking is active.
    let mut next_history = vec![user_message("查一下 GT6/46 更换外屏")];
    let mut stored_assistant = message("assistant", "已查到，GT6/46 更换外屏 ¥70。");
    stored_assistant.reasoning_content = "确认目录价为 70 元。".to_string();
    next_history.push(stored_assistant);
    next_history.push(user_message("那更换屏幕总成呢"));

    let next_server = MockServer::start(vec![MockReply::json(completion("更换屏幕总成 ¥185。"))]);
    let mut next_config = test_config(&next_server, "mock-think-secret");
    next_config.reasoning_effort = "low".to_string();
    let next_turn = run_turn(&backend, &next_config, &next_history).expect("follow-up succeeds");
    assert_eq!(next_turn.content, "更换屏幕总成 ¥185。");
    let next_requests = next_server.requests();
    assert_eq!(next_requests.len(), 1);
    assert_eq!(next_requests[0].json["reasoning_effort"], "low");
    let next_messages = next_requests[0].json["messages"]
        .as_array()
        .expect("messages");
    let stored = next_messages
        .iter()
        .find(|message| message["role"] == "assistant")
        .expect("assistant history message");
    assert_eq!(stored["reasoning_content"], "确认目录价为 70 元。");

    // With thinking disabled, no previous reasoning_content is forwarded.
    let off_server = MockServer::start(vec![MockReply::json(completion("好的。"))]);
    let mut off_config = test_config(&off_server, "mock-think-secret");
    off_config.reasoning_effort = "none".to_string();
    run_turn(&backend, &off_config, &next_history).expect("non-thinking follow-up succeeds");
    let off_requests = off_server.requests();
    assert_eq!(off_requests[0].json["reasoning_effort"], "none");
    let off_messages = off_requests[0].json["messages"].as_array().expect("messages");
    let stored = off_messages
        .iter()
        .find(|message| message["role"] == "assistant")
        .expect("assistant history message");
    assert!(
        stored.get("reasoning_content").is_none(),
        "thinking off must not resend stored chain-of-thought: {stored}"
    );
}

#[test]
fn non_deepseek_custom_models_keep_generic_payload_without_reasoning_effort() {
    let _env = clean_deepseek_env();
    let (_temp, backend) = fresh_backend();
    let server = MockServer::start(vec![MockReply::json(completion("你好！"))]);
    let mut config = test_config(&server, "mock-custom");
    config.model = "gpt-4o-mini".to_string();
    config.reasoning_effort = "max".to_string();
    let turn = run_turn(&backend, &config, &[user_message("你好")]).expect("custom model succeeds");
    assert_eq!(turn.content, "你好！");
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].json["model"], "gpt-4o-mini");
    assert!(
        requests[0].json.get("reasoning_effort").is_none(),
        "generic OpenAI-compatible models must not receive DeepSeek extensions"
    );
}

#[test]
fn usage_is_summed_across_tool_rounds_with_served_model() {
    let _env = clean_deepseek_env();
    let (_temp, backend) = fresh_backend();
    let first = with_usage(
        tool_call_completion(&[(
            "call_usage_1",
            "watch_quote",
            r#"{"action":"find","query":"GT6/46"}"#,
        )]),
        1000,
        200,
        800,
        200,
        120,
    );
    let second = with_usage(completion("已查到，GT6/46 更换外屏 ¥70。"), 1300, 150, 1100, 200, 80);
    let server = MockServer::start(vec![MockReply::json(first), MockReply::json(second)]);
    let mut config = test_config(&server, "mock-usage-secret");
    config.model = "deepseek-flash".to_string();

    let turn = run_turn(&backend, &config, &[user_message("查 GT6/46 更换外屏")])
        .expect("usage turn succeeds");
    assert_eq!(turn.model, "deepseek-flash");
    let usage = turn.usage.expect("usage should be captured");
    assert_eq!(usage.calls, 2, "every API round contributes to the turn total");
    assert_eq!(usage.prompt_tokens, 2300);
    assert_eq!(usage.completion_tokens, 350);
    assert_eq!(usage.total_tokens, 2650);
    assert_eq!(usage.cache_hit_tokens, 1900);
    assert_eq!(usage.cache_miss_tokens, 400);
    assert_eq!(usage.reasoning_tokens, 200);
    assert!((usage.cache_hit_rate_percent() - 82.608_695_65).abs() < 1e-5);

    // A response without usage leaves the aggregate empty rather than inventing
    // zeros that would look like a free call.
    let no_usage = MockServer::start(vec![MockReply::json(completion("你好！"))]);
    let mut config = test_config(&no_usage, "mock-usage-secret");
    config.model = "deepseek-flash".to_string();
    let turn = run_turn(&backend, &config, &[user_message("你好")]).expect("turn succeeds");
    assert!(turn.usage.is_none());
    assert_eq!(turn.model, "deepseek-flash");
}

#[test]
fn prompt_and_tool_schema_stay_compact() {
    let prompt = system_prompt();
    let schema = tool_definition().to_string();
    assert!(
        prompt.chars().count() <= 1900,
        "system prompt grew past its token budget: {} chars",
        prompt.chars().count()
    );
    assert!(
        schema.chars().count() <= 1600,
        "tool schema grew past its token budget: {} chars",
        schema.chars().count()
    );
    assert!(schema.contains("watch_quote"));
}

#[test]
fn history_is_trimmed_by_character_budget() {
    let _env = clean_deepseek_env();
    let (_temp, backend) = fresh_backend();
    let server = MockServer::start(vec![MockReply::json(completion("好的。"))]);
    let config = test_config(&server, "mock-budget-secret");
    let big = "甲".repeat(6000);
    let mut history = Vec::new();
    for index in 0..8 {
        history.push(user_message(&format!("问题{index} {big}")));
        history.push(message("assistant", &format!("回答{index} {big}")));
    }
    history.push(user_message("最近的问题"));

    run_turn(&backend, &config, &history).expect("turn succeeds");
    let requests = server.requests();
    let messages = requests[0].json["messages"]
        .as_array()
        .expect("request messages");
    assert!(
        messages.len() <= 4,
        "the 16k-character history budget should drop old giant turns; got {} messages",
        messages.len()
    );
    assert_eq!(messages.last().expect("last message")["content"], "最近的问题");
    let joined = messages
        .iter()
        .filter_map(|message| message["content"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!joined.contains("问题0"), "oldest turn must be dropped");
    assert!(!joined.contains("回答0"), "oldest answer must be dropped");
    assert!(joined.contains("最近的问题"));
    assert!(joined.contains("回答7"), "most recent turns stay in context");
}
