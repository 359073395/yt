use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{self, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex, RwLock,
    },
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tauri::{Emitter, Manager, State};
use tauri_plugin_dialog::DialogExt;
use tiny_http::{Header, Response, Server, StatusCode};
use tungstenite::{connect, stream::MaybeTlsStream, Message};
use url::Url;
mod team;
mod library;
mod automation;
mod live;
mod live_monitor;
mod accounts;
mod network;
mod tiktok;
mod tiktok_free;
#[cfg(feature = "team-smoke")]
mod engine_smoke;
#[cfg(feature = "team-smoke")]
pub use engine_smoke::run as run_engine_smoke;
#[cfg(feature = "team-smoke")]
pub use team::run_smoke as run_team_smoke;
#[cfg(feature = "team-smoke")]
pub use automation::run_smoke as run_automation_smoke;
#[cfg(feature = "team-smoke")]
pub use live_monitor::run_smoke as run_live_monitor_smoke;
#[cfg(feature = "team-smoke")]
pub use accounts::run_smoke as run_account_smoke;
#[cfg(feature = "team-smoke")]
pub use tiktok::run_smoke as run_tiktok_smoke;
#[cfg(target_os = "windows")]
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    },
};

const MODEL_BASE_URL: &str = "https://huggingface.co/ggerganov/whisper.cpp/resolve/main";
const MODEL_MIRROR_BASE_URL: &str = "https://hf-mirror.com/ggerganov/whisper.cpp/resolve/main";
const TRANSLATION_BASE_URL: &str =
    "https://huggingface.co/Xenova/m2m100_418M/resolve/9c374f0b7aca709787cea97b047bfbbd1559d177";
const TRANSLATION_MIRROR_BASE_URL: &str =
    "https://hf-mirror.com/Xenova/m2m100_418M/resolve/9c374f0b7aca709787cea97b047bfbbd1559d177";
const TRANSLATION_MODEL_BYTES: u64 = 646_109_073;
const TRANSLATION_MODEL_FILES: [(&str, u64); 9] = [
    ("config.json", 908),
    ("generation_config.json", 233),
    ("tokenizer_config.json", 1_813),
    ("tokenizer.json", 7_988_527),
    ("special_tokens_map.json", 1_559),
    ("vocab.json", 3_708_092),
    ("sentencepiece.bpe.model", 2_423_393),
    ("onnx/encoder_model_quantized.onnx", 287_856_370),
    ("onnx/decoder_model_merged_quantized.onnx", 344_128_178),
];
const BROWSER_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/139.0.0.0 Safari/537.36";

fn runtime_log(app: &tauri::AppHandle, event: impl AsRef<str>) {
    let Ok(directory) = app.path().app_log_dir() else {
        return;
    };
    if fs::create_dir_all(&directory).is_err() {
        return;
    }
    let Ok(mut file) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(directory.join("yinglian.log"))
    else {
        return;
    };
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or_default();
    let event = event.as_ref().replace(['\r', '\n'], " ");
    let _ = writeln!(file, "{timestamp}\t{event}");
}

#[derive(Clone)]
struct RuntimeState {
    processes: Arc<Mutex<HashMap<String, u32>>>,
    cancelled: Arc<Mutex<HashSet<String>>>,
    cancel_model: Arc<AtomicBool>,
    model_root: Arc<RwLock<PathBuf>>,
    model_server_url: String,
}

#[derive(Clone, Serialize)]
struct ModelInfo {
    id: &'static str,
    name: &'static str,
    size_bytes: u64,
    installed: bool,
    recommended: bool,
}

#[derive(Serialize)]
struct RuntimeInfo {
    version: String,
    preview_build: bool,
    default_download_dir: String,
    yt_dlp_available: bool,
    ffmpeg_available: bool,
    whisper_available: bool,
    models: Vec<ModelInfo>,
    selected_model: String,
    model_dir: String,
    model_server_url: String,
    translation_model_installed: bool,
    translation_model_size_bytes: u64,
    login_profile_available: bool,
}

#[derive(Clone, Deserialize)]
struct DownloadOptions {
    download_dir: String,
    #[serde(default)]
    category: Option<String>,
    quality: String,
    include_video: bool,
    include_thumbnail: bool,
    include_original_subtitle: bool,
    transcript_mode: String,
    language: String,
    model_id: String,
}

#[derive(Clone, Deserialize)]
struct DownloadRequest {
    job_id: String,
    url: String,
    options: DownloadOptions,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct DownloadResult {
    output_dir: String,
    title: String,
    platform: String,
    thumbnail: Option<String>,
    uploader: String,
    duration: Option<f64>,
    transcript_available: bool,
    source_language: String,
    segments: Vec<TranslationSegment>,
    warning: Option<String>,
}

#[derive(Deserialize)]
struct ProfileRequest {
    url: String,
    limit: usize,
}

#[derive(Clone, Serialize, Deserialize)]
struct ProfileItem {
    url: String,
    title: String,
    id: String,
}

#[derive(Serialize)]
struct MediaPreview {
    url: String,
    title: String,
    platform: String,
    uploader: String,
    thumbnail: Option<String>,
    duration: Option<f64>,
    size_bytes: Option<u64>,
    error: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
struct TranslationSegment {
    index: usize,
    start: String,
    end: String,
    text: String,
}

#[derive(Deserialize)]
struct SaveTranslationRequest {
    output_dir: String,
    segments: Vec<TranslationSegment>,
    translations: Vec<String>,
}

#[derive(Default, Serialize, Deserialize)]
struct AiSettingsFile {
    base_url: String,
    model: String,
    encrypted_api_key: String,
}

#[derive(Serialize)]
struct AiSettings {
    base_url: String,
    model: String,
    api_key_saved: bool,
}

#[derive(Deserialize)]
struct SaveAiSettingsRequest {
    base_url: String,
    model: String,
    api_key: String,
    clear_api_key: bool,
}

#[derive(Deserialize)]
struct AiTranslateRequest {
    texts: Vec<String>,
    source_language: String,
}

#[derive(Deserialize)]
struct ListAiModelsRequest {
    base_url: String,
    api_key: String,
}

#[derive(Clone, Serialize)]
struct ProgressEvent {
    job_id: String,
    phase: String,
    percent: f64,
    message: String,
}

#[derive(Clone, Serialize)]
struct ModelProgress {
    model_id: String,
    percent: f64,
    downloaded: u64,
    total: u64,
    message: String,
}

#[derive(Default)]
struct ProcessOutput {
    lines: Vec<String>,
    errors: VecDeque<String>,
    output_file: Option<PathBuf>,
}

fn model_specs() -> [(&'static str, &'static str, u64, bool); 3] {
    [
        ("base", "Base · 极速", 147_951_465, false),
        ("small", "Small · 推荐", 487_601_967, true),
        ("medium", "Medium · 高精度", 1_533_775_901, false),
    ]
}

fn default_model_dir(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    Ok(app
        .path()
        .app_local_data_dir()
        .map_err(|error| error.to_string())?
        .join("models"))
}

fn model_location_file(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    Ok(app
        .path()
        .app_local_data_dir()
        .map_err(|error| error.to_string())?
        .join("model-location.txt"))
}

fn model_dir(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    let location_file = model_location_file(app)?;
    let dir = fs::read_to_string(location_file)
        .ok()
        .map(|value| PathBuf::from(value.trim()))
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(default_model_dir(app)?);
    fs::create_dir_all(&dir).map_err(|error| format!("无法创建模型目录：{error}"))?;
    Ok(dir)
}

fn model_path(app: &tauri::AppHandle, model_id: &str) -> Result<PathBuf, String> {
    if !model_specs().iter().any(|model| model.0 == model_id) {
        return Err("不支持的模型".into());
    }
    Ok(model_dir(app)?.join(format!("ggml-{model_id}.bin")))
}

fn translation_model_dir(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    Ok(model_dir(app)?.join("Xenova").join("m2m100_418M"))
}

fn translation_model_installed(app: &tauri::AppHandle) -> bool {
    let Ok(root) = translation_model_dir(app) else {
        return false;
    };
    TRANSLATION_MODEL_FILES.iter().all(|(name, minimum)| {
        fs::metadata(root.join(name))
            .map(|item| item.len() >= *minimum)
            .unwrap_or(false)
    })
}

fn ai_settings_path(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    Ok(app
        .path()
        .app_local_data_dir()
        .map_err(|error| error.to_string())?
        .join("ai-translation.json"))
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(HEX[(byte >> 4) as usize] as char);
        output.push(HEX[(byte & 0x0f) as usize] as char);
    }
    output
}

fn hex_decode(value: &str) -> Result<Vec<u8>, String> {
    let (pairs, remainder) = value.as_bytes().as_chunks::<2>();
    if !remainder.is_empty() {
        return Err("AI 接口密钥数据已损坏".into());
    }
    pairs
        .iter()
        .map(|pair| {
            let text = std::str::from_utf8(pair).map_err(|_| "AI 接口密钥数据已损坏")?;
            u8::from_str_radix(text, 16).map_err(|_| "AI 接口密钥数据已损坏".into())
        })
        .collect()
}

#[cfg(target_os = "windows")]
fn protect_secret(secret: &str) -> Result<String, String> {
    let mut source = secret.as_bytes().to_vec();
    let input = CRYPT_INTEGER_BLOB {
        cbData: source.len() as u32,
        pbData: source.as_mut_ptr(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    let protected = unsafe {
        CryptProtectData(
            &input,
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if protected == 0 {
        return Err(format!(
            "无法安全保存 API Key：{}",
            std::io::Error::last_os_error()
        ));
    }
    let encrypted =
        unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec() };
    unsafe {
        LocalFree(output.pbData.cast());
    }
    Ok(hex_encode(&encrypted))
}

#[cfg(not(target_os = "windows"))]
fn protect_secret(_secret: &str) -> Result<String, String> {
    Err("当前系统不支持安全保存 API Key".into())
}

#[cfg(target_os = "windows")]
fn unprotect_secret(value: &str) -> Result<String, String> {
    let mut encrypted = hex_decode(value)?;
    let input = CRYPT_INTEGER_BLOB {
        cbData: encrypted.len() as u32,
        pbData: encrypted.as_mut_ptr(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    let unprotected = unsafe {
        CryptUnprotectData(
            &input,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if unprotected == 0 {
        return Err(format!(
            "无法读取已保存的 API Key：{}",
            std::io::Error::last_os_error()
        ));
    }
    let secret =
        unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec() };
    unsafe {
        LocalFree(output.pbData.cast());
    }
    String::from_utf8(secret).map_err(|_| "已保存的 API Key 无法识别".into())
}

#[cfg(not(target_os = "windows"))]
fn unprotect_secret(_value: &str) -> Result<String, String> {
    Err("当前系统不支持读取 API Key".into())
}

fn read_ai_settings(app: &tauri::AppHandle) -> Result<AiSettingsFile, String> {
    let path = ai_settings_path(app)?;
    if !path.is_file() {
        return Ok(AiSettingsFile::default());
    }
    let content =
        fs::read_to_string(path).map_err(|error| format!("无法读取 AI 接口设置：{error}"))?;
    serde_json::from_str(&content).map_err(|error| format!("AI 接口设置已损坏：{error}"))
}

fn public_ai_settings(settings: &AiSettingsFile) -> AiSettings {
    AiSettings {
        base_url: settings.base_url.clone(),
        model: settings.model.clone(),
        api_key_saved: !settings.encrypted_api_key.is_empty(),
    }
}

fn normalize_ai_endpoint(base_url: &str) -> Result<String, String> {
    let base_url = base_url.trim().trim_end_matches('/');
    let parsed = Url::parse(base_url).map_err(|_| "请输入有效的 AI 接口 URL")?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err("AI 接口 URL 只支持 http 或 https".into());
    }
    if base_url.ends_with("/chat/completions") {
        Ok(base_url.to_string())
    } else if base_url.ends_with("/v1") {
        Ok(format!("{base_url}/chat/completions"))
    } else {
        Ok(format!("{base_url}/v1/chat/completions"))
    }
}

fn normalize_ai_models_endpoint(base_url: &str) -> Result<String, String> {
    let base_url = base_url.trim().trim_end_matches('/');
    let parsed = Url::parse(base_url).map_err(|_| "请输入有效的 AI 接口 URL")?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err("AI 接口 URL 只支持 http 或 https".into());
    }
    if base_url.ends_with("/models") {
        Ok(base_url.to_string())
    } else if let Some(prefix) = base_url.strip_suffix("/chat/completions") {
        Ok(format!("{prefix}/models"))
    } else if base_url.ends_with("/v1") {
        Ok(format!("{base_url}/models"))
    } else {
        Ok(format!("{base_url}/v1/models"))
    }
}

fn validate_ai_settings(base_url: &str, model: &str) -> Result<(), String> {
    if base_url.len() > 2048 || model.len() > 200 {
        return Err("AI 接口设置内容过长".into());
    }
    normalize_ai_endpoint(base_url)?;
    if model.trim().is_empty() {
        return Err("请填写 AI 模型名称".into());
    }
    Ok(())
}

fn parse_ai_translations(content: &str, expected: usize) -> Result<Vec<String>, String> {
    let cleaned = content
        .trim()
        .trim_start_matches("```json")
        .trim_start_matches("```")
        .trim_end_matches("```")
        .trim();
    let parsed = serde_json::from_str::<Value>(cleaned)
        .or_else(|_| {
            let start = cleaned
                .find(['{', '['])
                .ok_or_else(|| serde_json::Error::io(std::io::Error::other("missing json")))?;
            let end = cleaned
                .rfind(['}', ']'])
                .ok_or_else(|| serde_json::Error::io(std::io::Error::other("missing json")))?;
            serde_json::from_str::<Value>(&cleaned[start..=end])
        })
        .map_err(|_| "AI 返回内容不是有效的翻译 JSON")?;
    let items = parsed
        .get("translations")
        .and_then(Value::as_array)
        .or_else(|| parsed.as_array())
        .ok_or("AI 返回内容缺少 translations 数组")?;
    let translations = items
        .iter()
        .map(|item| item.as_str().unwrap_or_default().trim().to_string())
        .collect::<Vec<_>>();
    if translations.len() != expected || translations.iter().any(|item| item.is_empty()) {
        return Err(format!(
            "AI 返回了 {} 条翻译，但任务需要 {expected} 条",
            translations.len()
        ));
    }
    Ok(translations)
}

fn ai_error_detail(payload: &Value) -> &str {
    payload
        .pointer("/error/message")
        .and_then(Value::as_str)
        .or_else(|| payload.get("error").and_then(Value::as_str))
        .or_else(|| payload.get("message").and_then(Value::as_str))
        .unwrap_or("接口拒绝了请求")
}

fn ai_uses_proxy(endpoint: &str) -> bool {
    let Ok(parsed) = Url::parse(endpoint) else {
        return false;
    };
    let Some(host) = parsed.host_str().map(str::to_ascii_lowercase) else {
        return false;
    };
    let clean = host.trim_matches(['[', ']']);
    if clean == "localhost" {
        return false;
    }
    if let Ok(ip) = clean.parse::<std::net::IpAddr>() {
        return match ip {
            std::net::IpAddr::V4(v4) => {
                !(v4.is_loopback() || v4.is_private() || v4.is_link_local())
            }
            std::net::IpAddr::V6(v6) => !(v6.is_loopback() || v6.is_unspecified()),
        };
    }
    let domestic = [
        "cn",
        "deepseek.com",
        "aliyuncs.com",
        "volces.com",
        "baidubce.com",
        "hunyuan.cloud.tencent.com",
        "minimaxi.com",
        "minimax.chat",
    ];
    !domestic
        .iter()
        .any(|suffix| clean == *suffix || clean.ends_with(&format!(".{suffix}")))
}

fn ai_client(endpoint: &str, timeout: Duration) -> Result<reqwest::blocking::Client, String> {
    let builder = if ai_uses_proxy(endpoint) {
        network::client(endpoint)
    } else {
        reqwest::blocking::Client::builder().no_proxy()
    };
    builder
        .connect_timeout(Duration::from_secs(15))
        .timeout(timeout)
        .build()
        .map_err(|error| format!("无法创建 AI 接口连接：{error}"))
}

fn call_ai_translation(
    base_url: &str,
    model: &str,
    api_key: &str,
    texts: &[String],
    source_language: &str,
) -> Result<Vec<String>, String> {
    if texts.is_empty() {
        return Ok(Vec::new());
    }
    let endpoint = normalize_ai_endpoint(base_url)?;
    let input = serde_json::to_string(texts).map_err(|error| error.to_string())?;
    let body = serde_json::json!({
        "model": model.trim(),
        "temperature": 0.1,
        "messages": [
            {
                "role": "system",
                "content": "你是专业字幕翻译器。把输入数组逐条翻译成自然、准确的简体中文，保持原顺序和条数，不解释、不合并、不删减。只返回 JSON：{\"translations\":[\"译文1\",\"译文2\"]}。"
            },
            {
                "role": "user",
                "content": format!("原文语言：{source_language}\n输入 JSON：{input}")
            }
        ]
    });
    let client = ai_client(&endpoint, Duration::from_secs(90))?;
    let mut request = client
        .post(endpoint)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body.to_string());
    if !api_key.trim().is_empty() {
        request = request.bearer_auth(api_key.trim());
    }
    let response = request
        .send()
        .map_err(|error| format!("AI 接口连接失败：{error}"))?;
    let status = response.status();
    let payload = response
        .text()
        .map_err(|error| format!("无法读取 AI 接口响应：{error}"))?;
    let parsed: Value = serde_json::from_str(&payload)
        .map_err(|_| format!("AI 接口返回了无法识别的响应（HTTP {status}）"))?;
    if !status.is_success() {
        let detail = ai_error_detail(&parsed);
        return Err(format!("AI 接口错误（HTTP {status}）：{detail}"));
    }
    let content = parsed
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .ok_or("AI 接口响应缺少 choices[0].message.content")?;
    parse_ai_translations(content, texts.len())
}

fn fetch_ai_models(base_url: &str, api_key: &str) -> Result<Vec<String>, String> {
    let endpoint = normalize_ai_models_endpoint(base_url)?;
    let client = ai_client(&endpoint, Duration::from_secs(30))?;
    let mut request = client.get(endpoint);
    if !api_key.trim().is_empty() {
        request = request.bearer_auth(api_key.trim());
    }
    let response = request
        .send()
        .map_err(|error| format!("获取上游模型失败：{error}"))?;
    let status = response.status();
    let payload = response
        .text()
        .map_err(|error| format!("无法读取上游模型列表：{error}"))?;
    let parsed: Value = serde_json::from_str(&payload)
        .map_err(|_| format!("上游返回了无法识别的响应（HTTP {status}）"))?;
    if !status.is_success() {
        let detail = ai_error_detail(&parsed);
        return Err(format!("获取上游模型失败（HTTP {status}）：{detail}"));
    }
    let mut models = parsed
        .get("data")
        .and_then(Value::as_array)
        .ok_or("上游响应缺少 data 模型列表")?
        .iter()
        .filter_map(|item| item.get("id").and_then(Value::as_str))
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
        .collect::<Vec<_>>();
    models.sort();
    models.dedup();
    if models.is_empty() {
        return Err("上游没有返回可用模型".into());
    }
    Ok(models)
}

fn start_model_server(model_root: Arc<RwLock<PathBuf>>) -> Result<String, String> {
    let server =
        Server::http("127.0.0.1:0").map_err(|error| format!("无法启动本地模型服务：{error}"))?;
    let address = server
        .server_addr()
        .to_ip()
        .ok_or("无法读取本地模型服务地址")?;
    let base_url = format!("http://127.0.0.1:{}", address.port());
    thread::spawn(move || {
        for request in server.incoming_requests() {
            let requested = request
                .url()
                .split('?')
                .next()
                .unwrap_or("")
                .trim_start_matches('/');
            let safe = Path::new(requested)
                .components()
                .all(|part| matches!(part, std::path::Component::Normal(_)));
            let cors = Header::from_bytes("Access-Control-Allow-Origin", "*").ok();
            if !safe || requested.is_empty() {
                let mut response =
                    Response::from_string("invalid model path").with_status_code(StatusCode(400));
                if let Some(header) = cors {
                    response.add_header(header);
                }
                let _ = request.respond(response);
                continue;
            }
            let root = match model_root.read() {
                Ok(value) => value.clone(),
                Err(_) => {
                    let _ = request.respond(
                        Response::from_string("model storage unavailable")
                            .with_status_code(StatusCode(500)),
                    );
                    continue;
                }
            };
            let file_path = root.join(requested);
            match File::open(file_path) {
                Ok(file) => {
                    let mut response = Response::from_file(file);
                    if let Some(header) = cors {
                        response.add_header(header);
                    }
                    let _ = request.respond(response);
                }
                Err(_) => {
                    let mut response = Response::from_string("model file not found")
                        .with_status_code(StatusCode(404));
                    if let Some(header) = cors {
                        response.add_header(header);
                    }
                    let _ = request.respond(response);
                }
            }
        }
    });
    Ok(base_url)
}

fn resource_bin_dirs(app: &tauri::AppHandle) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(resource) = app.path().resource_dir() {
        dirs.push(resource.join("resources").join("bin"));
        dirs.push(resource.join("bin"));
    }
    dirs.push(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("resources")
            .join("bin"),
    );
    dirs
}

fn hidden(command: &mut Command) -> &mut Command {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    command
}

fn find_tool(app: &tauri::AppHandle, name: &str) -> Option<PathBuf> {
    for dir in resource_bin_dirs(app) {
        let path = dir.join(name);
        if path.is_file() {
            return Some(path);
        }
    }
    let mut where_command = Command::new("where.exe");
    hidden(&mut where_command).arg(name);
    let output = where_command.output().ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(PathBuf::from)
}

fn default_download_dir(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    let base = app
        .path()
        .download_dir()
        .or_else(|_| app.path().document_dir())
        .map_err(|error| error.to_string())?;
    Ok(base.join("影链工坊"))
}

fn edge_profile_dir(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    Ok(app
        .path()
        .app_local_data_dir()
        .map_err(|error| error.to_string())?
        .join("browser")
        .join("edge-user-data"))
}

fn login_profile_exists(app: &tauri::AppHandle) -> bool {
    accounts::has_session(app, "douyin")
}

#[tauri::command]
fn runtime_info(
    app: tauri::AppHandle,
    state: State<'_, RuntimeState>,
) -> Result<RuntimeInfo, String> {
    let models = model_specs()
        .into_iter()
        .map(|(id, name, size_bytes, recommended)| ModelInfo {
            id,
            name,
            size_bytes,
            installed: model_path(&app, id)
                .map(|path| path.is_file())
                .unwrap_or(false),
            recommended,
        })
        .collect::<Vec<_>>();
    let selected_model = models
        .iter()
        .find(|model| model.recommended && model.installed)
        .or_else(|| models.iter().find(|model| model.installed))
        .map(|model| model.id)
        .unwrap_or("small")
        .to_string();

    Ok(RuntimeInfo {
        version: app.package_info().version.to_string(),
        // The storage identifier stays stable when promoting beta users to 1.10.
        preview_build: app.package_info().version.pre.as_str().len() > 0,
        default_download_dir: default_download_dir(&app)?.to_string_lossy().into_owned(),
        yt_dlp_available: find_tool(&app, "yt-dlp.exe").is_some(),
        ffmpeg_available: find_tool(&app, "ffmpeg.exe").is_some(),
        whisper_available: find_tool(&app, "whisper-cli.exe").is_some(),
        models,
        selected_model,
        model_dir: model_dir(&app)?.to_string_lossy().into_owned(),
        model_server_url: state.model_server_url.clone(),
        translation_model_installed: translation_model_installed(&app),
        translation_model_size_bytes: TRANSLATION_MODEL_BYTES,
        login_profile_available: login_profile_exists(&app),
    })
}

#[tauri::command]
fn choose_download_dir(app: tauri::AppHandle) -> Result<Option<String>, String> {
    let picked = app
        .dialog()
        .file()
        .set_title("选择下载目录")
        .blocking_pick_folder();
    Ok(picked
        .and_then(|path| path.into_path().ok())
        .map(|path| path.to_string_lossy().into_owned()))
}

#[tauri::command]
fn choose_model_dir(
    app: tauri::AppHandle,
    state: State<'_, RuntimeState>,
) -> Result<Option<String>, String> {
    let picked = app
        .dialog()
        .file()
        .set_title("选择模型存储目录")
        .blocking_pick_folder()
        .and_then(|path| path.into_path().ok());
    let Some(path) = picked else {
        return Ok(None);
    };
    fs::create_dir_all(&path).map_err(|error| format!("无法使用所选模型目录：{error}"))?;
    let config = model_location_file(&app)?;
    if let Some(parent) = config.parent() {
        fs::create_dir_all(parent).map_err(|error| format!("无法保存模型设置：{error}"))?;
    }
    fs::write(&config, path.to_string_lossy().as_bytes())
        .map_err(|error| format!("无法保存模型位置：{error}"))?;
    *state.model_root.write().map_err(|_| "无法更新模型目录")? = path.clone();
    Ok(Some(path.to_string_lossy().into_owned()))
}

#[tauri::command]
fn get_ai_settings(app: tauri::AppHandle) -> Result<AiSettings, String> {
    read_ai_settings(&app).map(|settings| public_ai_settings(&settings))
}

#[tauri::command]
fn save_ai_settings(
    app: tauri::AppHandle,
    request: SaveAiSettingsRequest,
) -> Result<AiSettings, String> {
    validate_ai_settings(&request.base_url, &request.model)?;
    if request.api_key.len() > 8192 {
        return Err("API Key 内容过长".into());
    }
    let current = read_ai_settings(&app)?;
    let encrypted_api_key = if request.clear_api_key {
        String::new()
    } else if request.api_key.trim().is_empty() {
        current.encrypted_api_key
    } else {
        protect_secret(request.api_key.trim())?
    };
    let settings = AiSettingsFile {
        base_url: request.base_url.trim().trim_end_matches('/').to_string(),
        model: request.model.trim().to_string(),
        encrypted_api_key,
    };
    let path = ai_settings_path(&app)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| format!("无法创建设置目录：{error}"))?;
    }
    let payload = serde_json::to_vec_pretty(&settings)
        .map_err(|error| format!("无法生成 AI 接口设置：{error}"))?;
    fs::write(path, payload).map_err(|error| format!("无法保存 AI 接口设置：{error}"))?;
    Ok(public_ai_settings(&settings))
}

fn saved_ai_credentials(app: &tauri::AppHandle) -> Result<(String, String, String), String> {
    let settings = read_ai_settings(app)?;
    validate_ai_settings(&settings.base_url, &settings.model)?;
    let api_key = if settings.encrypted_api_key.is_empty() {
        String::new()
    } else {
        unprotect_secret(&settings.encrypted_api_key)?
    };
    Ok((settings.base_url, settings.model, api_key))
}

#[tauri::command]
async fn test_ai_translation(app: tauri::AppHandle) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let (base_url, model, api_key) = saved_ai_credentials(&app)?;
        let result = call_ai_translation(
            &base_url,
            &model,
            &api_key,
            &["Hello, this is a connection test.".into()],
            "en",
        )?;
        Ok(format!("连接成功：{}", result[0]))
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn list_ai_models(
    app: tauri::AppHandle,
    request: ListAiModelsRequest,
) -> Result<Vec<String>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        if request.api_key.len() > 8192 {
            return Err("API Key 内容过长".into());
        }
        let api_key = if request.api_key.trim().is_empty() {
            let settings = read_ai_settings(&app)?;
            if settings.encrypted_api_key.is_empty() {
                String::new()
            } else {
                unprotect_secret(&settings.encrypted_api_key)?
            }
        } else {
            request.api_key.trim().to_string()
        };
        fetch_ai_models(&request.base_url, &api_key)
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn translate_with_ai(
    app: tauri::AppHandle,
    request: AiTranslateRequest,
) -> Result<Vec<String>, String> {
    if request.texts.len() > 24 {
        return Err("单次 AI 翻译最多处理 24 段字幕".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let (base_url, model, api_key) = saved_ai_credentials(&app)?;
        let started = std::time::Instant::now();
        runtime_log(
            &app,
            format!("ai_translation_start segments={}", request.texts.len()),
        );
        let result = call_ai_translation(
            &base_url,
            &model,
            &api_key,
            &request.texts,
            &request.source_language,
        );
        runtime_log(
            &app,
            format!(
                "ai_translation_finish success={} segments={} elapsed_ms={}",
                result.is_ok(),
                request.texts.len(),
                started.elapsed().as_millis()
            ),
        );
        result
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
fn open_directory(path: String) -> Result<(), String> {
    let directory = PathBuf::from(path);
    if !directory.is_dir() {
        return Err("下载目录不存在".into());
    }
    let mut command = Command::new("explorer.exe");
    hidden(&mut command).arg(directory);
    command
        .spawn()
        .map_err(|error| format!("无法打开目录：{error}"))?;
    Ok(())
}

fn find_edge() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    for key in ["ProgramFiles(x86)", "ProgramFiles", "LOCALAPPDATA"] {
        if let Some(root) = std::env::var_os(key) {
            candidates.push(
                PathBuf::from(root)
                    .join("Microsoft")
                    .join("Edge")
                    .join("Application")
                    .join("msedge.exe"),
            );
        }
    }
    candidates
        .into_iter()
        .find(|path| path.is_file())
        .or_else(|| {
            let mut command = Command::new("where.exe");
            hidden(&mut command).arg("msedge.exe");
            let output = command.output().ok()?;
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .next()
                .map(PathBuf::from)
        })
}

#[tauri::command]
fn launch_login(app: tauri::AppHandle, platform: String) -> Result<String, String> {
    let url = match platform.as_str() {
        "douyin" => "https://www.douyin.com/",
        "tiktok" => "https://www.tiktok.com/login",
        "youtube" => "https://www.youtube.com/",
        "bilibili" => "https://passport.bilibili.com/login",
        "instagram" => "https://www.instagram.com/accounts/login/",
        "facebook" => "https://www.facebook.com/login/",
        "twitter" => "https://x.com/i/flow/login",
        _ => return Err("不支持的平台".into()),
    };
    let edge = find_edge().ok_or("未找到 Microsoft Edge，无法打开官方登录窗口")?;
    let profile = edge_profile_dir(&app)?;
    fs::create_dir_all(&profile).map_err(|error| format!("无法创建登录会话目录：{error}"))?;
    let mut command = Command::new(edge);
    network::browser(&mut command, url);
    hidden(&mut command)
        .arg(format!("--user-data-dir={}", profile.display()))
        .arg("--no-first-run")
        .arg("--disable-features=msEdgeFirstRunExperience")
        .arg(format!("--app={url}"));
    command
        .spawn()
        .map_err(|error| format!("官方登录窗口启动失败：{error}"))?;
    Ok("官方登录窗口已打开；完成登录后请关闭窗口，账号页会自动检查并保存会话。登录窗口未关闭时可能占用会话文件。".into())
}

fn add_cookie_args(app: &tauri::AppHandle, command: &mut Command, source_url: &str) -> Option<accounts::CookieLease> {
    // The official yt-dlp EXE includes EJS, but needs a JS engine. Pin execution
    // to our verified bundled Deno instead of relying on the user's PATH.
    if let Some(deno) = resource_bin_dirs(app).into_iter().map(|dir| dir.join("deno.exe")).find(|path| path.is_file()) {
        command.arg("--no-js-runtimes").arg("--js-runtimes").arg(format!("deno:{}", deno.display()));
    }
    network::yt(command, source_url);
    // A per-command, per-platform snapshot avoids a locked browser DB breaking every platform.
    if let Some(cookie) = accounts::for_download(app, source_url) {
        command.arg("--cookies").arg(&cookie.0);
        return Some(cookie);
    }
    if !is_douyin_url(source_url) { return None; }
    if let Some(cookie_file) = public_edge_profile_dir(app)
        .ok()
        .map(|profile| profile.join("yinglian-public-cookies.txt"))
        .filter(|path| path.is_file())
    {
        command.arg("--cookies").arg(cookie_file);
    }
    None
}

fn is_douyin_url(value: &str) -> bool {
    Url::parse(value)
        .ok()
        .and_then(|url| url.host_str().map(str::to_lowercase))
        .map(|host| {
            host == "douyin.com"
                || host.ends_with(".douyin.com")
                || host == "iesdouyin.com"
                || host.ends_with(".iesdouyin.com")
        })
        .unwrap_or(false)
}

fn resolve_douyin_url(value: &str) -> Result<Url, String> {
    let client = network::client(value)
        .redirect(reqwest::redirect::Policy::limited(8))
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|error| error.to_string())?;
    let response = client
        .get(value)
        .header(
            reqwest::header::USER_AGENT,
            "facebookexternalhit/1.1 (+http://www.facebook.com/externalhit_uatext.php)",
        )
        .send()
        .map_err(|error| format!("抖音短链接展开失败：{error}"))?;
    let resolved = response.url().clone();
    let host = resolved.host_str().unwrap_or_default().to_lowercase();
    if host != "douyin.com"
        && !host.ends_with(".douyin.com")
        && host != "iesdouyin.com"
        && !host.ends_with(".iesdouyin.com")
    {
        return Err("抖音短链接跳转到了非抖音站点".into());
    }
    Ok(resolved)
}

fn douyin_sec_uid(url: &Url) -> Option<String> {
    let segments = url.path_segments()?.collect::<Vec<_>>();
    for pair in segments.windows(2) {
        if pair[0] == "user" && pair[1].starts_with("MS4wLjABAAAA") {
            return Some(pair[1].to_string());
        }
    }
    url.query_pairs()
        .find(|(name, value)| {
            (name == "sec_uid" || name == "sec_user_id") && value.starts_with("MS4wLjABAAAA")
        })
        .map(|(_, value)| value.into_owned())
}

fn public_edge_profile_dir(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    Ok(app
        .path()
        .app_local_data_dir()
        .map_err(|error| error.to_string())?
        .join("browser")
        .join("public-edge-user-data"))
}

fn public_session_fresh(profile: &Path) -> bool {
    profile
        .join("yinglian-public-cookies.txt")
        .metadata()
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|modified| modified.elapsed().ok())
        .map(|age| age < Duration::from_secs(90))
        .unwrap_or(false)
}

fn export_douyin_cookies<S: Read + Write>(
    socket: &mut tungstenite::WebSocket<S>,
    profile: &Path,
) -> Result<(), String> {
    socket
        .send(Message::Text(
            serde_json::json!({"id": 98, "method": "Network.getAllCookies"})
                .to_string()
                .into(),
        ))
        .map_err(|error| format!("公开会话读取失败：{error}"))?;
    loop {
        let message = socket
            .read()
            .map_err(|error| format!("公开会话读取中断：{error}"))?;
        let Message::Text(text) = message else {
            continue;
        };
        let payload: Value =
            serde_json::from_str(text.as_str()).map_err(|_| "公开会话返回了无效数据")?;
        if payload.get("id").and_then(Value::as_i64) != Some(98) {
            continue;
        }
        if let Some(detail) = payload.pointer("/error/message").and_then(Value::as_str) {
            return Err(format!("公开会话 Cookie 读取失败：{detail}"));
        }
        let cookies = payload
            .pointer("/result/cookies")
            .and_then(Value::as_array)
            .ok_or("官方页面没有返回公开会话 Cookie")?;
        let mut output = String::from("# Netscape HTTP Cookie File\n");
        let mut count = 0;
        for cookie in cookies {
            let Some(domain) = cookie.get("domain").and_then(Value::as_str) else {
                continue;
            };
            let plain_domain = domain.trim_start_matches('.').to_lowercase();
            if plain_domain != "douyin.com" && !plain_domain.ends_with(".douyin.com") {
                continue;
            }
            let Some(name) = cookie.get("name").and_then(Value::as_str) else {
                continue;
            };
            let Some(value) = cookie.get("value").and_then(Value::as_str) else {
                continue;
            };
            if name.contains(['\t', '\r', '\n']) || value.contains(['\t', '\r', '\n']) {
                continue;
            }
            let path = cookie.get("path").and_then(Value::as_str).unwrap_or("/");
            let secure = if cookie
                .get("secure")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                "TRUE"
            } else {
                "FALSE"
            };
            let include_subdomains = if domain.starts_with('.') {
                "TRUE"
            } else {
                "FALSE"
            };
            let expires = cookie
                .get("expires")
                .and_then(Value::as_f64)
                .filter(|value| *value > 0.0)
                .unwrap_or(0.0) as u64;
            let cookie_domain = if cookie
                .get("httpOnly")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                format!("#HttpOnly_{domain}")
            } else {
                domain.to_string()
            };
            output.push_str(&format!(
                "{cookie_domain}\t{include_subdomains}\t{path}\t{secure}\t{expires}\t{name}\t{value}\n"
            ));
            count += 1;
        }
        if count == 0 {
            return Err("官方页面尚未建立抖音公开会话，请稍后重试".into());
        }
        let target = profile.join("yinglian-public-cookies.txt");
        let temporary = profile.join("yinglian-public-cookies.tmp");
        fs::write(&temporary, output).map_err(|error| format!("公开会话保存失败：{error}"))?;
        let _ = fs::remove_file(&target);
        if let Err(rename_error) = fs::rename(&temporary, &target) {
            fs::copy(&temporary, &target).map_err(|copy_error| {
                format!("公开会话保存失败：{rename_error}；复制回退也失败：{copy_error}")
            })?;
            fs::remove_file(&temporary)
                .map_err(|error| format!("公开会话临时文件清理失败：{error}"))?;
        }
        return Ok(());
    }
}

fn scan_profile_with_edge(
    edge: &Path,
    profile: &Path,
    target: &str,
    limit: usize,
) -> Result<Vec<ProfileItem>, String> {
    static PROFILE_SCAN: Mutex<()> = Mutex::new(());
    let _scan = PROFILE_SCAN.try_lock().map_err(|_| "另一个抖音主页正在检查，请稍后重试")?;
    fs::create_dir_all(profile).map_err(|error| format!("无法创建公开会话目录：{error}"))?;
    let active_port = profile.join("DevToolsActivePort");
    let _ = fs::remove_file(&active_port);
    let mut command = Command::new(edge);
    network::browser(&mut command, target);
    hidden(&mut command)
        .arg("--disable-gpu")
        .arg("--disable-blink-features=AutomationControlled")
        .arg("--no-first-run")
        .arg("--start-minimized")
        .arg("--remote-debugging-port=0")
        .arg("--remote-allow-origins=*")
        .arg("--window-size=1280,900")
        .arg(format!("--user-data-dir={}", profile.display()))
        .arg("https://www.douyin.com/")
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = command
        .spawn()
        .map_err(|error| format!("官方公开主页启动失败：{error}"))?;

    let result = (|| {
        let mut port = None;
        for _ in 0..60 {
            if let Ok(content) = fs::read_to_string(&active_port) {
                port = content
                    .lines()
                    .next()
                    .and_then(|value| value.trim().parse::<u16>().ok());
                if port.is_some() {
                    break;
                }
            }
            if child.try_wait().ok().flatten().is_some() {
                break;
            }
            thread::sleep(Duration::from_millis(200));
        }
        let port = port.ok_or("官方公开主页没有正常启动")?;
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(2))
            .build()
            .map_err(|error| error.to_string())?;
        let mut websocket = None;
        for _ in 0..10 {
            if let Ok(response) = client
                .get(format!("http://127.0.0.1:{port}/json/list"))
                .send()
            {
                if let Ok(bytes) = response.bytes() {
                    if let Ok(tabs) = serde_json::from_slice::<Value>(&bytes) {
                        websocket = tabs.as_array().and_then(|items| {
                            items.iter().find_map(|item| {
                                let page_url =
                                    item.get("url").and_then(Value::as_str).unwrap_or_default();
                                let page_type =
                                    item.get("type").and_then(Value::as_str).unwrap_or_default();
                                if page_type == "page"
                                    && (page_url.contains("douyin.com")
                                        || page_url.contains("iesdouyin.com"))
                                {
                                    item.get("webSocketDebuggerUrl")
                                        .and_then(Value::as_str)
                                        .map(str::to_string)
                                } else {
                                    None
                                }
                            })
                        });
                    }
                }
            }
            if websocket.is_some() {
                break;
            }
            thread::sleep(Duration::from_millis(250));
        }
        let websocket = websocket.ok_or("无法连接官方公开主页")?;
        let (mut socket, _) = connect(websocket.as_str())
            .map_err(|error| format!("公开主页读取通道失败：{error}"))?;
        if let MaybeTlsStream::Plain(stream) = socket.get_mut() {
            stream.set_read_timeout(Some(Duration::from_secs(90))).map_err(|e| e.to_string())?;
            stream.set_write_timeout(Some(Duration::from_secs(5))).map_err(|e| e.to_string())?;
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(120);
        // Establish the same first-party visitor session as a normal homepage visit,
        // then navigate to the requested work/profile inside that browser context.
        thread::sleep(Duration::from_secs(5));
        socket
            .send(Message::Text(
                serde_json::json!({
                    "id": 97,
                    "method": "Page.navigate",
                    "params": { "url": target }
                })
                .to_string()
                .into(),
            ))
            .map_err(|error| format!("官方公开页面跳转失败：{error}"))?;
        loop {
            if std::time::Instant::now() >= deadline { return Err("公开主页跳转超时，请检查平台验证或网络".into()); }
            let Message::Text(text) = socket
                .read()
                .map_err(|error| format!("官方公开页面跳转中断：{error}"))?
            else {
                continue;
            };
            let payload: Value =
                serde_json::from_str(text.as_str()).map_err(|_| "官方公开页面返回了无效数据")?;
            if payload.get("id").and_then(Value::as_i64) == Some(97) {
                if let Some(detail) = payload.pointer("/error/message").and_then(Value::as_str) {
                    return Err(format!("官方公开页面跳转失败：{detail}"));
                }
                break;
            }
        }
        thread::sleep(Duration::from_secs(5));
        if limit == 0 {
            export_douyin_cookies(&mut socket, profile)?;
            let _ = socket.send(Message::Text(
                serde_json::json!({"id": 99, "method": "Browser.close"})
                    .to_string()
                    .into(),
            ));
            return Ok(Vec::new());
        }
        let rounds = if limit > 100 {
            80
        } else if limit > 30 {
            50
        } else {
            30
        };
        let expression = format!(
            r#"(async () => {{
              const found = new Map();
              let unchanged = 0;
              let previous = -1;
              for (let round = 0; round < {rounds}; round++) {{
                document.querySelectorAll('a[href*="/video/"]').forEach(anchor => {{
                  const match = anchor.href.match(/https?:\/\/(?:www\.)?douyin\.com\/video\/(\d{{10,24}})/);
                  if (!match) return;
                  const title = (anchor.getAttribute('aria-label') || anchor.getAttribute('title') || anchor.innerText || anchor.textContent || '').trim();
                  found.set(match[1], {{ url: `https://www.douyin.com/video/${{match[1]}}`, title }});
                }});
                if (found.size >= {limit}) break;
                unchanged = found.size === previous ? unchanged + 1 : 0;
                if (unchanged >= (found.size ? 5 : 12)) break;
                previous = found.size;
                window.scrollTo(0, document.documentElement.scrollHeight);
                await new Promise(resolve => setTimeout(resolve, 900));
              }}
              return JSON.stringify([...found.values()].slice(0, {limit}));
            }})()"#
        );
        let request = serde_json::json!({
            "id": 1,
            "method": "Runtime.evaluate",
            "params": {
                "expression": expression,
                "awaitPromise": true,
                "returnByValue": true
            }
        });
        socket
            .send(Message::Text(request.to_string().into()))
            .map_err(|error| format!("公开主页扫描启动失败：{error}"))?;
        loop {
            if std::time::Instant::now() >= deadline { return Err("公开主页扫描超时，请检查平台验证或网络".into()); }
            let message = socket
                .read()
                .map_err(|error| format!("公开主页扫描中断：{error}"))?;
            let Message::Text(text) = message else {
                continue;
            };
            let payload: Value =
                serde_json::from_str(text.as_str()).map_err(|_| "公开主页返回了无效数据")?;
            if payload.get("id").and_then(Value::as_i64) != Some(1) {
                continue;
            }
            if payload.get("error").is_some()
                || payload.pointer("/result/exceptionDetails").is_some()
            {
                let detail = payload
                    .pointer("/result/exceptionDetails/exception/description")
                    .or_else(|| payload.pointer("/error/message"))
                    .and_then(Value::as_str)
                    .unwrap_or("未知脚本错误");
                return Err(format!("官方主页脚本执行失败：{detail}"));
            }
            let value = payload
                .pointer("/result/result/value")
                .and_then(Value::as_str)
                .ok_or("官方主页没有返回作品列表")?;
            let entries: Vec<Value> =
                serde_json::from_str(value).map_err(|_| "官方主页作品列表格式无效")?;
            let items = entries
                .into_iter()
                .filter_map(|entry| {
                    let url = entry.get("url")?.as_str()?.to_string();
                    let id = url.rsplit('/').next()?.to_string();
                    Some(ProfileItem {
                        url,
                        id: id.clone(),
                        title: entry
                            .get("title")
                            .and_then(Value::as_str)
                            .filter(|title| !title.trim().is_empty())
                            .unwrap_or("抖音视频")
                            .to_string(),
                    })
                })
                .collect::<Vec<_>>();
            export_douyin_cookies(&mut socket, profile)?;
            let _ = socket.send(Message::Text(
                serde_json::json!({"id": 99, "method": "Browser.close"})
                    .to_string()
                    .into(),
            ));
            return if items.is_empty() {
                Err("抖音公开主页没有返回作品；可打开“平台登录”完成验证后重试".into())
            } else {
                Ok(items)
            };
        }
    })();
    for _ in 0..20 {
        if child.try_wait().ok().flatten().is_some() {
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    let _ = child.kill();
    let _ = child.wait();
    result
}

fn scan_douyin_profile(
    app: &tauri::AppHandle,
    source: &str,
    limit: usize,
) -> Result<Vec<ProfileItem>, String> {
    let resolved = resolve_douyin_url(source)?;
    let sec_uid =
        douyin_sec_uid(&resolved).ok_or("没有识别出抖音博主主页，请复制作者主页分享链接后重试")?;
    let target = format!("https://www.douyin.com/user/{sec_uid}");
    let edge = find_edge().ok_or("未找到 Windows 自带的 Microsoft Edge")?;
    let profile = if login_profile_exists(app) {
        edge_profile_dir(app)?
    } else {
        public_edge_profile_dir(app)?
    };
    scan_profile_with_edge(&edge, &profile, &target, limit)
}

#[tauri::command]
async fn scan_profile(
    app: tauri::AppHandle,
    request: ProfileRequest,
) -> Result<Vec<ProfileItem>, String> {
    tauri::async_runtime::spawn_blocking(move || scan_profile_sync(&app, request))
        .await.map_err(|error| error.to_string())?
}

fn scan_profile_sync(app: &tauri::AppHandle, request: ProfileRequest) -> Result<Vec<ProfileItem>, String> {
    if request.limit == 0 || request.limit > 500 {
        return Err("主页数量必须在 1 到 500 之间".into());
    }
    let url = validate_url(&request.url)?;
    let _ = accounts::sync(app, false);
    let yt_dlp = find_tool(&app, "yt-dlp.exe").ok_or("下载引擎尚未就绪")?;
        if is_douyin_url(&url) {
            return scan_douyin_profile(&app, &url, request.limit);
        }
        let mut command = Command::new(yt_dlp);
        hidden(&mut command)
            .arg("--flat-playlist")
            .arg("--dump-single-json")
            .arg("--no-warnings")
            .arg("--playlist-end")
            .arg(request.limit.to_string())
            .arg(url);
        let _cookies = add_cookie_args(&app, &mut command, &request.url);
        command.args(["--socket-timeout", "15", "--retries", "1", "--extractor-retries", "1"]);
        let output = live::capture(&mut command, Duration::from_secs(120), &AtomicBool::new(false))?;
        if !output.status.success() {
            return Err(user_error(&String::from_utf8_lossy(&output.stderr)));
        }
        let payload: Value =
            serde_json::from_slice(&output.stdout).map_err(|_| "平台没有返回可识别的主页列表")?;
        let entries = payload
            .get("entries")
            .and_then(Value::as_array)
            .ok_or("该链接不是可扫描的公开主页或播放列表")?;
        let mut seen = HashSet::new();
        let mut items = Vec::new();
        for entry in entries {
            let id = entry.get("id").and_then(Value::as_str).unwrap_or_default();
            let extractor = entry
                .get("extractor_key")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let raw_url = entry
                .get("webpage_url")
                .or_else(|| entry.get("original_url"))
                .or_else(|| entry.get("url"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            let item_url = if raw_url.starts_with("http://") || raw_url.starts_with("https://") {
                raw_url.to_string()
            } else if extractor.to_lowercase().contains("youtube") && !id.is_empty() {
                format!("https://www.youtube.com/watch?v={id}")
            } else {
                continue;
            };
            if seen.insert(item_url.clone()) {
                items.push(ProfileItem {
                    url: item_url,
                    title: entry
                        .get("title")
                        .and_then(Value::as_str)
                        .unwrap_or("未命名视频")
                        .to_string(),
                    id: id.to_string(),
                });
            }
        }
        if items.is_empty() {
            return Err(
                "没有扫描到可下载的公开视频；该平台可能要求先登录或暂不开放主页列表".into(),
            );
        }
        Ok(items)
}

fn platform_from_preview(source: &str, payload: &Value) -> String {
    let extractor = payload
        .get("extractor_key")
        .or_else(|| payload.get("extractor"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_lowercase();
    let host = Url::parse(source)
        .ok()
        .and_then(|url| url.host_str().map(str::to_lowercase))
        .unwrap_or_default();
    if extractor.contains("douyin") || host.contains("douyin.com") {
        "抖音".into()
    } else if extractor.contains("tiktok") || host.contains("tiktok.com") {
        "TikTok".into()
    } else if extractor.contains("youtube")
        || host.contains("youtube.com")
        || host.contains("youtu.be")
    {
        "YouTube".into()
    } else if extractor.contains("bilibili")
        || host.contains("bilibili.com")
        || host.contains("b23.tv")
    {
        "哔哩哔哩".into()
    } else if extractor.contains("instagram") || host.contains("instagram.com") {
        "Instagram".into()
    } else if extractor.contains("facebook")
        || host.contains("facebook.com")
        || host.contains("fb.watch")
    {
        "Facebook".into()
    } else if extractor.contains("twitter")
        || host.contains("twitter.com")
        || host.contains("x.com")
    {
        "X / Twitter".into()
    } else {
        "自动识别".into()
    }
}

fn preview_from_payload(source: String, payload: Value) -> MediaPreview {
    let thumbnail = payload
        .get("thumbnail")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| {
            payload
                .get("thumbnails")
                .and_then(Value::as_array)
                .and_then(|items| items.iter().rev().find_map(|item| item.get("url")))
                .and_then(Value::as_str)
                .map(str::to_string)
        });
    let size_bytes = payload
        .get("filesize")
        .or_else(|| payload.get("filesize_approx"))
        .and_then(Value::as_u64);
    MediaPreview {
        platform: platform_from_preview(&source, &payload),
        url: source,
        title: payload
            .get("title")
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .unwrap_or("未命名视频")
            .to_string(),
        uploader: payload
            .get("uploader")
            .or_else(|| payload.get("channel"))
            .or_else(|| payload.get("creator"))
            .and_then(Value::as_str)
            .unwrap_or("未知作者")
            .to_string(),
        thumbnail,
        duration: payload.get("duration").and_then(Value::as_f64),
        size_bytes,
        error: None,
    }
}

fn thumbnail_data(bytes: &[u8]) -> Option<String> {
    if bytes.len() > 2 * 1024 * 1024 {
        return None;
    }
    let mime = if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        "image/jpeg"
    } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        "image/webp"
    } else {
        return None;
    };
    Some(format!("data:{mime};base64,{}", BASE64.encode(bytes)))
}

fn inline_thumbnail(mut preview: MediaPreview) -> MediaPreview {
    let image = (|| {
        let url = preview.thumbnail.as_ref()?;
        if !url.starts_with("https://") {
            return None;
        }
        let client = network::client(&preview.url)
            .timeout(Duration::from_secs(6))
            .build()
            .ok()?;
        let response = client
            .get(url)
            .header(reqwest::header::USER_AGENT, BROWSER_USER_AGENT)
            .header(reqwest::header::REFERER, &preview.url)
            .send()
            .ok()?
            .error_for_status()
            .ok()?;
        let mut bytes = Vec::new();
        response
            .take(2 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        thumbnail_data(&bytes)
    })();
    if image.is_some() {
        preview.thumbnail = image;
    }
    preview
}

fn inspect_item(app: &tauri::AppHandle, yt_dlp: &Path, source: String) -> MediaPreview {
    let fallback = |message: String| MediaPreview {
        platform: platform_from_preview(&source, &Value::Null),
        url: source.clone(),
        title: "等待下载时读取详情".into(),
        uploader: "公开作品".into(),
        thumbnail: None,
        duration: None,
        size_bytes: None,
        error: Some(message),
    };
    let url = match validate_url(&source) {
        Ok(url) => url,
        Err(error) => return fallback(error),
    };
    let _ = accounts::sync(app, false);
    if is_douyin_url(&url) && !login_profile_exists(app) {
        let profile = match public_edge_profile_dir(app) {
            Ok(profile) => profile,
            Err(error) => return fallback(error),
        };
        if !public_session_fresh(&profile) {
            let edge = match find_edge() {
                Some(edge) => edge,
                None => return fallback("未找到 Windows 自带的 Microsoft Edge".into()),
            };
            if let Err(error) = scan_profile_with_edge(&edge, &profile, &url, 0) {
                return fallback(error);
            }
        }
    }
    if is_tiktok_url(&url) {
        let cache = match app.path().app_cache_dir() {
            Ok(cache) => cache,
            Err(error) => return fallback(error.to_string()),
        };
        if let Err(error) = fs::create_dir_all(&cache) {
            return fallback(format!("无法创建预览缓存：{error}"));
        }
        let path = cache.join(format!(
            "preview-tiktok-{}.json",
            tiktok_video_id(&url).unwrap_or_default()
        ));
        let result = prepare_tiktok_info_json(app, &url, &path, false)
            .and_then(|prepared| fs::read(&prepared.info_path).map_err(|error| error.to_string()))
            .and_then(|bytes| {
                serde_json::from_slice::<Value>(&bytes).map_err(|error| error.to_string())
            });
        let _ = fs::remove_file(path);
        return match result {
            Ok(payload) => inline_thumbnail(preview_from_payload(url, payload)),
            Err(error) => fallback(error),
        };
    }
    let mut command = Command::new(yt_dlp);
    hidden(&mut command)
        .arg("--dump-single-json")
        .arg("--skip-download")
        .arg("--no-playlist")
        .arg("--no-warnings")
        .arg(&url);
    let _cookies = add_cookie_args(app, &mut command, &url);
    command.args(["--ignore-config", "--socket-timeout", "20", "--retries", "1", "--extractor-retries", "1"]);
    let output = match live::capture(&mut command, Duration::from_secs(75), &AtomicBool::new(false)) {
        Ok(output) => output,
        Err(error) => return fallback(format!("解析启动失败：{error}")),
    };
    if !output.status.success() {
        return fallback(user_error(&String::from_utf8_lossy(&output.stderr)));
    }
    match serde_json::from_slice::<Value>(&output.stdout) {
        Ok(payload) => inline_thumbnail(preview_from_payload(url, payload)),
        Err(_) => fallback("平台没有返回可识别的视频信息".into()),
    }
}

#[tauri::command]
async fn inspect_items(
    app: tauri::AppHandle,
    urls: Vec<String>,
) -> Result<Vec<MediaPreview>, String> {
    if urls.is_empty() || urls.len() > 50 {
        return Err("一次可以解析 1 到 50 条作品".into());
    }
    let yt_dlp = find_tool(&app, "yt-dlp.exe").ok_or("下载引擎尚未就绪")?;
    tauri::async_runtime::spawn_blocking(move || {
        Ok(urls
            .into_iter()
            .map(|url| inspect_item(&app, &yt_dlp, url))
            .collect::<Vec<_>>())
    })
    .await
    .map_err(|error| error.to_string())?
}

fn is_tiktok_url(value: &str) -> bool {
    Url::parse(value)
        .ok()
        .and_then(|url| url.host_str().map(str::to_lowercase))
        .map(|host| host == "tiktok.com" || host.ends_with(".tiktok.com"))
        .unwrap_or(false)
}

fn tiktok_video_id(value: &str) -> Option<String> {
    let url = Url::parse(value).ok()?;
    let parts = url.path_segments()?.collect::<Vec<_>>();
    parts.windows(2).find_map(|pair| {
        if pair[0] == "video"
            && pair[1].len() >= 10
            && pair[1].chars().all(|character| character.is_ascii_digit())
        {
            Some(pair[1].to_string())
        } else {
            None
        }
    })
}

fn tiktok_media_url(value: &str) -> bool {
    Url::parse(value)
        .ok()
        .map(|url| {
            if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some()
                || url.port_or_known_default() != Some(443) { return false; }
            let host = url.host_str().unwrap_or_default().to_lowercase();
            (host == "www.tiktok.com" && url.path() == "/aweme/v1/play/"
                && url.query_pairs().any(|(key, value)| key == "video_id" && !value.is_empty()))
                || host.ends_with("-webapp-prime.tiktok.com")
                || host == "webapp-prime.tiktok.com"
                || host.strip_suffix(".tiktok.com").and_then(|prefix| prefix.rsplit_once('.'))
                    .is_some_and(|(server, region)| server.ends_with("-webapp-prime")
                        && !server.contains('.') && region.len() == 2
                        && region.bytes().all(|byte| byte.is_ascii_lowercase()))
                || host.strip_suffix(".com").and_then(|value| value.rsplit('.').next())
                    .and_then(|value| value.strip_prefix("tiktokcdn-"))
                    .is_some_and(|region| region.len() == 2 && region.bytes().all(|byte| byte.is_ascii_lowercase()))
                || [
                    "tiktokcdn.com",
                    "tiktokv.com",
                    "byteoversea.com",
                    "ibytedtos.com",
                ]
                .iter()
                .any(|domain| host == *domain || host.ends_with(&format!(".{domain}")))
        })
        .unwrap_or(false)
}

#[cfg(test)]
fn tiktok_media_from_public_fallback(payload: &Value, video_id: &str) -> Option<String> {
    if payload.get("code").and_then(Value::as_i64) != Some(0)
        || payload.pointer("/data/id").and_then(Value::as_str) != Some(video_id)
    {
        return None;
    }
    ["/data/hdplay", "/data/play"]
        .into_iter()
        .filter_map(|pointer| payload.pointer(pointer).and_then(Value::as_str))
        .find(|candidate| tiktok_media_url(candidate))
        .map(str::to_string)
}

fn tiktok_embed_state(html: &str) -> Result<Value, String> {
    let marker = "__FRONTITY_CONNECT_STATE__";
    let marker_at = html
        .find(marker)
        .ok_or("TikTok 官方嵌入页没有返回作品状态")?;
    let script_at = html[..marker_at]
        .rfind("<script")
        .ok_or("TikTok 官方嵌入页结构无效")?;
    let content_at = html[script_at..]
        .find('>')
        .map(|offset| script_at + offset + 1)
        .ok_or("TikTok 官方嵌入页脚本无效")?;
    let end_at = html[content_at..]
        .find("</script>")
        .map(|offset| content_at + offset)
        .ok_or("TikTok 官方嵌入页脚本不完整")?;
    serde_json::from_str(&html[content_at..end_at]).map_err(|_| "TikTok 官方嵌入页数据无效".into())
}

fn cdp_call<S: Read + Write>(
    socket: &mut tungstenite::WebSocket<S>,
    id: i64,
    method: &str,
    params: Value,
) -> Result<Value, String> {
    cdp_call_observe(socket, id, method, params, |_| {})
}

fn cdp_call_observe<S: Read + Write>(
    socket: &mut tungstenite::WebSocket<S>, id: i64, method: &str, params: Value,
    mut observe: impl FnMut(&Value),
) -> Result<Value, String> {
    socket
        .send(Message::Text(
            serde_json::json!({ "id": id, "method": method, "params": params })
                .to_string()
                .into(),
        ))
        .map_err(|error| format!("浏览器会话请求失败：{error}"))?;
    let started = std::time::Instant::now();
    let budget = Duration::from_secs(if method == "Page.navigate" { 20 } else { 8 });
    loop {
        if started.elapsed() > budget { return Err(format!("浏览器会话响应超时（{method}）")); }
        let message = match socket.read() {
            Ok(message) => message,
            Err(tungstenite::Error::Io(error)) if matches!(error.kind(),
                std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock) => continue,
            Err(error) => return Err(format!("浏览器会话读取失败（{method}）：{error}")),
        };
        let Message::Text(text) = message else {
            continue;
        };
        let payload: Value =
            serde_json::from_str(text.as_str()).map_err(|_| "浏览器会话返回了无效数据")?;
        if payload.get("id").and_then(Value::as_i64) != Some(id) {
            observe(&payload);
            continue;
        }
        if let Some(detail) = payload.pointer("/error/message").and_then(Value::as_str) {
            return Err(format!("浏览器会话执行失败：{detail}"));
        }
        return Ok(payload);
    }
}

struct PreparedTikTok {
    info_path: PathBuf,
    cookie_path: Option<PathBuf>,
    attempted: Vec<tiktok::Route>,
    info: Value,
}

impl Drop for PreparedTikTok {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.info_path);
        if let Some(path) = &self.cookie_path { let _ = fs::remove_file(path); }
    }
}

fn tiktok_media_with_edge(
    app: &tauri::AppHandle,
    page_url: &str,
    embed_url: &str,
) -> Result<(String, String), String> {
    let edge = find_edge().ok_or("未找到 Windows 自带的 Microsoft Edge")?;
    let saved_session = accounts::tiktok_browser_cookies(app);
    let session_id = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or_default();
    let profile = public_edge_profile_dir(app)?
        .join("tiktok-sessions")
        .join(format!("{}-{session_id}", process::id()));
    fs::create_dir_all(&profile).map_err(|error| format!("无法创建 TikTok 公开会话：{error}"))?;
    let active_port = profile.join("DevToolsActivePort");
    let _ = fs::remove_file(&active_port);
    let mut command = Command::new(edge);
    network::browser(&mut command, page_url);
    hidden(&mut command)
        .arg("--headless=new")
        .arg("--edge-skip-compat-layer-relaunch")
        .arg("--disable-gpu")
        .arg("--disable-extensions")
        .arg("--disable-background-networking")
        .arg("--disable-component-update")
        .arg("--disable-sync")
        .arg("--disable-default-apps")
        .arg("--disable-blink-features=AutomationControlled")
        .arg("--no-first-run")
        .arg("--no-default-browser-check")
        .arg("--remote-debugging-port=0")
        .arg("--remote-allow-origins=*")
        .arg("--window-size=720,960")
        .arg("--autoplay-policy=no-user-gesture-required")
        .arg(format!("--user-data-dir={}", profile.display()))
        .arg("about:blank")
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = command
        .spawn()
        .map_err(|error| format!("TikTok 官方播放器启动失败：{error}"))?;

    let mut browser_socket = None;
    let result = (|| {
        let mut port = None;
        for _ in 0..60 {
            if let Ok(content) = fs::read_to_string(&active_port) {
                port = content
                    .lines()
                    .next()
                    .and_then(|value| value.trim().parse::<u16>().ok());
                if port.is_some() {
                    break;
                }
            }
            if child.try_wait().ok().flatten().is_some() {
                break;
            }
            thread::sleep(Duration::from_millis(200));
        }
        let port = port.ok_or("TikTok 官方播放器没有正常启动")?;
        let client = reqwest::blocking::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(8))
            .build()
            .map_err(|error| error.to_string())?;
        let mut websocket = None;
        for _ in 0..40 {
            if let Ok(response) = client
                .get(format!("http://127.0.0.1:{port}/json/list"))
                .send()
            {
                if let Ok(tabs) = response
                    .text()
                    .ok()
                    .and_then(|body| serde_json::from_str::<Value>(&body).ok())
                    .ok_or(())
                {
                    websocket = tabs.as_array().and_then(|items| {
                        items.iter().find_map(|item| {
                            let page_url = item.get("url").and_then(Value::as_str)?;
                            if item.get("type").and_then(Value::as_str) == Some("page")
                                && page_url == "about:blank"
                            {
                                item.get("webSocketDebuggerUrl")
                                    .and_then(Value::as_str)
                                    .map(str::to_string)
                            } else {
                                None
                            }
                        })
                    });
                }
            }
            if websocket.is_some() {
                break;
            }
            thread::sleep(Duration::from_millis(250));
        }
        let websocket = websocket.ok_or("无法连接 TikTok 官方播放器")?;
        let (mut socket, _) = connect(websocket.as_str())
            .map_err(|error| format!("TikTok 播放器读取通道失败：{error}"))?;
        if let MaybeTlsStream::Plain(stream) = socket.get_mut() {
            stream
                .set_read_timeout(Some(Duration::from_secs(4)))
                .map_err(|error| format!("TikTok 播放器读取超时设置失败：{error}"))?;
            stream
                .set_write_timeout(Some(Duration::from_secs(4)))
                .map_err(|error| format!("TikTok 播放器写入超时设置失败：{error}"))?;
        }
        browser_socket = Some(socket);
        let socket = browser_socket
            .as_mut()
            .ok_or("TikTok 播放器读取通道不可用")?;
        cdp_call(socket, 800, "Network.enable", serde_json::json!({}))?;
        if !saved_session.is_empty() {
            cdp_call(socket, 801, "Network.setCookies", serde_json::json!({"cookies":saved_session}))
                .map_err(|_| "TikTok 官方播放器无法复用工坊已保存的登录会话")?;
        }
        runtime_log(app, format!("tiktok_player_saved_login={}", !saved_session.is_empty()));
        #[cfg(feature = "team-smoke")]
        tiktok::configure_smoke_mobile(socket)?;
        // Shop videos can play on the work page while the embed player has no video.
        // Try that page first, in this isolated profile, never the user's browser.
        let media_url = match tiktok::browser_media(app, socket, page_url, 100, Duration::from_secs(35))? {
            Some(media) => media,
            None => tiktok::browser_media(app, socket, embed_url, 500, Duration::from_secs(35))?
                .ok_or("TikTok 官方作品页和嵌入播放器均未生成视频地址")?,
        };
        let payload = cdp_call(socket, 300, "Network.getAllCookies", serde_json::json!({}))?;
        let cookie_file = tiktok::playback_cookie_jar(&payload["result"]["cookies"]);
        Ok((media_url, cookie_file))
    })();
    if let Some(socket) = browser_socket.as_mut() {
        let _ = socket.send(Message::Text(
            serde_json::json!({"id": 9999, "method": "Browser.close"})
                .to_string()
                .into(),
        ));
    }
    drop(browser_socket);
    for _ in 0..20 {
        if child.try_wait().ok().flatten().is_some() {
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    let _ = child.kill();
    let _ = child.wait();
    let mut removed = false;
    for _ in 0..40 {
        match fs::remove_dir_all(&profile) {
            Ok(()) => {
                removed = true;
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                removed = true;
                break;
            }
            Err(_) => thread::sleep(Duration::from_millis(100)),
        }
    }
    if !removed {
        runtime_log(
            app,
            format!(
                "tiktok_session_cleanup_failed profile={}",
                profile.display()
            ),
        );
    }
    result
}

fn prepare_tiktok_info_json(
    app: &tauri::AppHandle,
    source: &str,
    destination: &Path,
    browser_fallback: bool,
) -> Result<PreparedTikTok, String> {
    prepare_tiktok_remaining(app, source, destination, browser_fallback, &[], None, || Ok(()))
}

fn prepare_tiktok_remaining(
    app: &tauri::AppHandle, source: &str, destination: &Path, browser_fallback: bool,
    excluded: &[tiktok::Route], metadata: Option<Value>, mut check_cancel: impl FnMut() -> Result<(), String>,
) -> Result<PreparedTikTok, String> {
    let client = network::client(source)
        .redirect(reqwest::redirect::Policy::limited(8))
        .timeout(Duration::from_secs(12))
        .build()
        .map_err(|error| error.to_string())?;
    let mut canonical = source.to_string();
    let mut video_id = tiktok_video_id(source);
    if video_id.is_none() {
        let response = client
            .get(source)
            .header(reqwest::header::USER_AGENT, BROWSER_USER_AGENT)
            .send()
            .map_err(|error| format!("TikTok 短链接展开失败：{error}"))?;
        canonical = response.url().to_string();
        video_id = tiktok_video_id(&canonical);
    }
    let video_id = video_id.ok_or("没有从 TikTok 链接识别出作品 ID")?;
    let player_url = format!("https://www.tiktok.com/player/v1/{video_id}?autoplay=1&muted=1&loop=0");
    let mut attempted = Vec::new();
    let resolved = tiktok::resolve_remaining(&video_id, source, browser_fallback, accounts::has_session(app, "tiktok"), excluded, metadata, |route| {
        check_cancel()?;
        attempted.push(route);
        runtime_log(app, format!("tiktok_resolve id={video_id} route={route:?}"));
        #[cfg(feature = "team-smoke")]
        println!("RESOLVER {route:?}");
        match route {
            tiktok::Route::Embed => tiktok::embed_info(&client, &video_id, &canonical),
            tiktok::Route::Extractor => {
                let tool = find_tool(app, "yt-dlp.exe").ok_or("下载引擎尚未就绪")?;
                let mut command = Command::new(tool);
                command.args(["--ignore-config", "--no-cache-dir", "--dump-single-json", "--skip-download",
                    "--no-playlist", "--no-warnings", "--socket-timeout", "10", "--retries", "0", "--extractor-retries", "0"])
                    .arg(&canonical);
                let _cookies = add_cookie_args(app, &mut command, &canonical);
                let output = live::capture(&mut command, Duration::from_secs(30), &AtomicBool::new(false))?;
                if !output.status.success() {
                    return Err(format!("TikTok 下载引擎解析失败：{}", user_error(&String::from_utf8_lossy(&output.stderr))));
                }
                let info = serde_json::from_slice(&output.stdout).map_err(|_| "TikTok 下载引擎返回了无效数据")?;
                Ok(tiktok::Resolved { info, cookies: None })
            }
            tiktok::Route::Public | tiktok::Route::MusicalDown | tiktok::Route::SssTik => {
                tiktok_free::resolve(route.provider().unwrap(), &canonical, &video_id)
            }
            tiktok::Route::Player => {
                let (media, cookies) = tiktok_media_with_edge(app, &canonical, &player_url)?;
                let mut info = tiktok::media_info(&video_id, &canonical, Some(&media), &canonical);
                info["formats"][0]["http_headers"].as_object_mut().unwrap().remove("User-Agent");
                Ok(tiktok::Resolved { info, cookies: Some(cookies) })
            }
        }
    });
    let tiktok::Resolved { info, cookies } = resolved?;
    let cookie_path = cookies
        .map(|body| {
            let path = destination.with_extension("cookies.txt");
            fs::write(&path, body)
                .map(|_| path)
                .map_err(|error| format!("无法准备 TikTok 匿名会话：{error}"))
        })
        .transpose()?;
    if let Err(error) = fs::write(
        destination,
        serde_json::to_vec(&info).map_err(|error| error.to_string())?,
    ) {
        if let Some(path) = cookie_path.as_ref() {
            let _ = fs::remove_file(path);
        }
        return Err(format!("无法准备 TikTok 下载信息：{error}"));
    }
    Ok(PreparedTikTok {
        info_path: destination.to_path_buf(),
        cookie_path,
        attempted,
        info,
    })
}

fn validate_url(raw: &str) -> Result<String, String> {
    let value = raw.trim();
    if value.len() > 4096 || !(value.starts_with("https://") || value.starts_with("http://")) {
        return Err("请输入有效的 HTTP/HTTPS 链接".into());
    }
    Ok(value.to_string())
}

fn quality_selector(value: &str) -> &'static str {
    match value {
        "2160" => {
            "bv*[height<=2160]+ba/b[height<=2160]/bv*[width<=2160]+ba/b[width<=2160]/bv*+ba/b"
        }
        "1440" => {
            "bv*[height<=1440]+ba/b[height<=1440]/bv*[width<=1440]+ba/b[width<=1440]/bv*+ba/b"
        }
        "1080" => {
            "bv*[height<=1080]+ba/b[height<=1080]/bv*[width<=1080]+ba/b[width<=1080]/bv*+ba/b"
        }
        "720" => "bv*[height<=720]+ba/b[height<=720]/bv*[width<=720]+ba/b[width<=720]/bv*+ba/b",
        "480" => "bv*[height<=480]+ba/b[height<=480]/bv*[width<=480]+ba/b[width<=480]/bv*+ba/b",
        _ => "bv*+ba/b",
    }
}

fn find_tiktok_media_file(root: &Path, video_id: &str) -> Option<PathBuf> {
    let mut pending = VecDeque::from([(root.to_path_buf(), 0_u8)]);
    let mut matches = Vec::new();
    while let Some((directory, depth)) = pending.pop_front() {
        let Ok(entries) = fs::read_dir(directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() && depth < 3 {
                pending.push_back((path, depth + 1));
                continue;
            }
            if !file_type.is_file() || !path.to_string_lossy().contains(video_id) {
                continue;
            }
            let is_media = path
                .extension()
                .and_then(|value| value.to_str())
                .map(|value| {
                    ["mp4", "webm", "mkv", "mov", "m4v"]
                        .iter()
                        .any(|extension| value.eq_ignore_ascii_case(extension))
                })
                .unwrap_or(false);
            if is_media {
                matches.push(path);
            }
        }
    }
    matches.into_iter().max_by_key(|path| {
        path.metadata()
            .and_then(|metadata| metadata.modified())
            .unwrap_or(UNIX_EPOCH)
    })
}

fn emit_progress(
    app: &tauri::AppHandle,
    job_id: &str,
    phase: &str,
    percent: f64,
    message: impl Into<String>,
) {
    let _ = app.emit(
        "job-progress",
        ProgressEvent {
            job_id: job_id.to_string(),
            phase: phase.to_string(),
            percent,
            message: message.into(),
        },
    );
}

fn parse_percent(line: &str) -> Option<f64> {
    let marker = line.find('%')?;
    let prefix = &line[..marker];
    let start = prefix
        .char_indices()
        .rev()
        .find(|(_, character)| !(character.is_ascii_digit() || *character == '.'))
        .map(|(index, character)| index + character.len_utf8())
        .unwrap_or(0);
    let value: f64 = prefix.get(start..)?.trim().parse().ok()?;
    (value.is_finite() && (0.0..=100.0).contains(&value)).then_some(value)
}

fn run_streaming(
    app: &tauri::AppHandle,
    state: &RuntimeState,
    job_id: &str,
    phase: &str,
    command: &mut Command,
) -> Result<ProcessOutput, String> {
    if state.cancelled.lock().map_err(|_| "任务状态不可用")?.contains(job_id) { return Err("任务已取消".into()); }
    hidden(command)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|error| format!("任务启动失败：{error}"))?;
    state
        .processes
        .lock()
        .map_err(|_| "任务状态不可用")?
        .insert(job_id.to_string(), child.id());
    let stdout = child.stdout.take().ok_or("无法读取任务输出")?;
    let stderr = child.stderr.take().ok_or("无法读取错误信息")?;
    let (sender, receiver) = mpsc::channel::<(bool, String)>();
    let stdout_sender = sender.clone();
    thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            let _ = stdout_sender.send((false, line));
        }
    });
    thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            let _ = sender.send((true, line));
        }
    });

    let mut result = ProcessOutput::default();
    let started = std::time::Instant::now();
    loop {
        let cancelled = state.cancelled.lock().map_err(|_| "任务状态不可用")?.contains(job_id);
        if cancelled || started.elapsed() > Duration::from_secs(1800) {
            let mut kill = Command::new("taskkill.exe");
            let _ = hidden(&mut kill).args(["/PID", &child.id().to_string(), "/T", "/F"]).status();
            let _ = child.kill();
            let _ = child.wait();
            state.processes.lock().map_err(|_| "任务状态不可用")?.remove(job_id);
            return Err(if cancelled { "任务已取消" } else { "单阶段超过 30 分钟，已停止；可缩短任务后重试" }.into());
        }
        let (is_error, line) = match receiver.recv_timeout(Duration::from_millis(250)) {
            Ok(line) => line,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                if child.try_wait().map_err(|error| error.to_string())?.is_some() { break; }
                thread::sleep(Duration::from_millis(100));
                continue;
            },
        };
        if let Some(path) = line.strip_prefix("__YINGLIAN_FILE__") {
            result.output_file = Some(PathBuf::from(path.trim()));
        }
        if let Some(percent) = parse_percent(&line) {
            emit_progress(app, job_id, phase, percent, line.trim());
        }
        if is_error {
            if result.errors.len() >= 30 {
                result.errors.pop_front();
            }
            result.errors.push_back(line.clone());
        }
        if result.lines.len() >= 300 { result.lines.remove(0); }
        result.lines.push(line);
    }
    let status = child
        .wait()
        .map_err(|error| format!("无法读取任务结果：{error}"))?;
    state
        .processes
        .lock()
        .map_err(|_| "任务状态不可用")?
        .remove(job_id);
    if !status.success() {
        if state.cancelled.lock().map_err(|_| "任务状态不可用")?.contains(job_id) { return Err("任务已取消".into()); }
        let detail = result.errors.iter().cloned().collect::<Vec<_>>().join("\n");
        return Err(user_error(&detail));
    }
    Ok(result)
}

fn user_error(detail: &str) -> String {
    let lower = detail.to_lowercase();
    if lower.contains("could not copy") && lower.contains("cookie") || lower.contains("database is locked") {
        "官方登录窗口正在占用会话文件，请关闭该窗口后在“账号”中刷新状态；这不是视频链接失效。".into()
    } else if lower.contains("decrypt") && lower.contains("cookie") || lower.contains("dpapi") {
        "浏览器会话解密失败，请在“账号”中重新同步；这不是视频下载权限不足。".into()
    } else if lower.contains("429") || lower.contains("too many requests") {
        "平台请求过于频繁（429），请暂停一段时间，不要反复登录或重试。".into()
    } else if lower.contains("403") {
        "平台拒绝请求（403），可能是验证、地区或访问权限限制；这不一定是 Cookie 失效。".into()
    } else if lower.contains("timed out") || lower.contains("timeout") {
        "连接超时，请检查网络或代理后重试；已保存文件会保留。".into()
    } else if lower.contains("login") || lower.contains("cookies") || lower.contains("sign in") {
        "平台要求登录或登录会话已经失效；请先打开对应平台的官方登录窗口。".into()
    } else if lower.contains("unsupported url") {
        "当前下载引擎暂不支持该链接；请确认粘贴的是公开作品或主页链接。".into()
    } else if lower.contains("private") || lower.contains("not available") {
        "该内容不是公开可用状态，或受到地区/账号权限限制。".into()
    } else if lower.contains("unable to extract") {
        "平台页面已经变化，当前解析引擎暂时无法读取；请更新跑量影链工坊后重试。".into()
    } else {
        detail
            .lines()
            .rev()
            .find(|line| !line.trim().is_empty())
            .unwrap_or("任务失败")
            .trim()
            .to_string()
    }
}

fn parse_srt(path: &Path) -> Result<Vec<TranslationSegment>, String> {
    let source = fs::read_to_string(path).map_err(|error| format!("无法读取字幕：{error}"))?;
    let normalized = source.replace("\r\n", "\n");
    let mut segments = Vec::new();
    for block in normalized.split("\n\n") {
        let lines = block
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>();
        let timing_index = lines.iter().position(|line| line.contains("-->"));
        let Some(timing_index) = timing_index else {
            continue;
        };
        let timing = lines[timing_index]
            .split("-->")
            .map(str::trim)
            .collect::<Vec<_>>();
        if timing.len() != 2 {
            continue;
        }
        let text = lines[(timing_index + 1)..].join(" ");
        if text.is_empty() {
            continue;
        }
        segments.push(TranslationSegment {
            index: segments.len() + 1,
            start: timing[0].to_string(),
            end: timing[1].to_string(),
            text,
        });
    }
    Ok(segments)
}

fn language_from_subtitle(path: &Path) -> Option<String> {
    let stem = path.file_stem()?.to_str()?;
    let candidate = stem.rsplit('.').next()?;
    if candidate.eq_ignore_ascii_case("视频") || candidate.len() > 16 {
        None
    } else {
        Some(
            candidate
                .split('-')
                .next()
                .unwrap_or(candidate)
                .to_lowercase(),
        )
    }
}

fn detect_whisper_language(lines: &[String]) -> Option<String> {
    for line in lines {
        let lower = line.to_lowercase();
        if let Some(index) = lower.find("auto-detected language:") {
            return line[(index + "auto-detected language:".len())..]
                .split_whitespace()
                .next()
                .map(|value| {
                    value
                        .trim_matches(|character: char| !character.is_ascii_alphabetic())
                        .to_lowercase()
                })
                .filter(|value| !value.is_empty());
        }
    }
    None
}

#[tauri::command]
fn save_translation(request: SaveTranslationRequest) -> Result<(), String> {
    if request.segments.is_empty()
        || request.segments.len() != request.translations.len()
        || request
            .translations
            .iter()
            .any(|text| text.trim().is_empty())
    {
        return Err("翻译结果数量不完整".into());
    }
    let output_dir = PathBuf::from(request.output_dir);
    if !output_dir.is_dir() {
        return Err("任务输出目录不存在".into());
    }
    let bilingual = request
        .segments
        .iter()
        .zip(&request.translations)
        .map(|(segment, translated)| {
            if segment.text.trim() == translated.trim() {
                segment.text.clone()
            } else {
                format!("{}\n{}", segment.text, translated)
            }
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    fs::write(output_dir.join("双语文案.txt"), bilingual)
        .map_err(|error| format!("无法保存双语文案：{error}"))?;
    Ok(())
}

fn postprocess_metadata(job_dir: &Path) -> Result<(String, String), String> {
    let mut title = "未命名视频".to_string();
    let mut platform = "自动识别".to_string();
    let entries = fs::read_dir(job_dir).map_err(|error| format!("无法读取下载目录：{error}"))?;
    for entry in entries.flatten() {
        let path = entry.path();
        let name = path
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or_default()
            .to_string();
        if name.ends_with(".info.json") {
            if let Ok(payload) = fs::read_to_string(&path)
                .ok()
                .and_then(|text| serde_json::from_str::<Value>(&text).ok())
                .ok_or(())
            {
                title = payload
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or(&title)
                    .to_string();
                platform = payload
                    .get("extractor_key")
                    .or_else(|| payload.get("extractor"))
                    .and_then(Value::as_str)
                    .unwrap_or(&platform)
                    .to_string();
            }
            let _ = fs::rename(&path, job_dir.join("视频信息.json"));
        } else if name.ends_with(".description") {
            let _ = fs::remove_file(&path);
        } else if ["jpg", "jpeg", "png", "webp"].iter().any(|extension| {
            path.extension()
                .and_then(|value| value.to_str())
                .map(|value| value.eq_ignore_ascii_case(extension))
                .unwrap_or(false)
        }) {
            let extension = path
                .extension()
                .and_then(|value| value.to_str())
                .unwrap_or("jpg");
            let _ = fs::rename(&path, job_dir.join(format!("封面.{extension}")));
        }
    }
    Ok((title, platform))
}

fn transcribe(
    app: &tauri::AppHandle,
    state: &RuntimeState,
    request: &DownloadRequest,
    media_file: &Path,
) -> Result<(String, Vec<TranslationSegment>), String> {
    let ffmpeg = find_tool(app, "ffmpeg.exe").ok_or("缺少 FFmpeg，无法提取语音")?;
    let whisper = find_tool(app, "whisper-cli.exe").ok_or("本地转写引擎尚未就绪")?;
    let model = model_path(app, &request.options.model_id)?;
    if !model.is_file() {
        return Err(format!("尚未下载 {} 模型", request.options.model_id));
    }
    let scratch_id = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let scratch = app
        .path()
        .app_cache_dir()
        .map_err(|error| error.to_string())?
        .join("transcribe")
        .join(format!("{}-{scratch_id}", process::id()));
    fs::create_dir_all(&scratch).map_err(|error| format!("无法创建语音识别临时目录：{error}"))?;
    let result = (|| {
        let audio = scratch.join("audio.wav");
        emit_progress(app, &request.job_id, "transcribing", 2.0, "正在提取音轨");
        let mut ffmpeg_command = Command::new(ffmpeg);
        hidden(&mut ffmpeg_command)
            .arg("-hide_banner")
            .arg("-loglevel")
            .arg("error")
            .arg("-y")
            .arg("-i")
            .arg(media_file)
            .arg("-vn")
            .arg("-ar")
            .arg("16000")
            .arg("-ac")
            .arg("1")
            .arg("-c:a")
            .arg("pcm_s16le")
            .arg(&audio);
        run_streaming(app, state, &request.job_id, "transcribing", &mut ffmpeg_command)?;

        emit_progress(
            app,
            &request.job_id,
            "transcribing",
            8.0,
            "正在识别视频语言和语音",
        );
        let output_base = scratch.join("result");
        let mut whisper_command = Command::new(whisper);
        whisper_command
            .arg("-m")
            .arg(model)
            .arg("-f")
            .arg(&audio)
            .arg("-osrt")
            .arg("-of")
            .arg(&output_base)
            .arg("-l")
            .arg(if request.options.language.trim().is_empty() {
                "auto"
            } else {
                request.options.language.as_str()
            });
        let process_output = run_streaming(
            app,
            state,
            &request.job_id,
            "transcribing",
            &mut whisper_command,
        )?;
        let subtitle = output_base.with_extension("srt");
        if !subtitle.is_file() {
            return Err("语音识别完成但没有生成文案或字幕".into());
        }
        let segments = parse_srt(&subtitle)?;
        if segments.is_empty() {
            return Err("没有识别到可用的语音文案".into());
        }
        Ok((
            detect_whisper_language(&process_output.lines).unwrap_or_else(|| {
                if request.options.language == "auto" {
                    "unknown".into()
                } else {
                    request.options.language.clone()
                }
            }),
            segments,
        ))
    })();
    let _ = fs::remove_dir_all(&scratch);
    result
}

fn preferred_subtitle_language(info: &Value, requested: &str) -> Option<String> {
    let native = info.get("subtitles").and_then(Value::as_object);
    let automatic = info.get("automatic_captions").and_then(Value::as_object);
    let usable = |key: &str| key != "live_chat";
    let keys = native
        .into_iter()
        .flat_map(|map| map.keys())
        .chain(automatic.into_iter().flat_map(|map| map.keys()))
        .filter(|key| usable(key))
        .collect::<Vec<_>>();
    let original = keys.iter().find(|key| key.ends_with("-orig"));
    let source = if requested != "auto" && !requested.is_empty() {
        Some(requested)
    } else {
        info.get("language")
            .and_then(Value::as_str)
            .or_else(|| original.map(|key| key.trim_end_matches("-orig")))
    };
    if let Some(language) = source {
        // A single track only: prefer an original-language track, never all translations.
        return keys
            .iter()
            .find(|key| key.as_str() == format!("{language}-orig"))
            .or_else(|| keys.iter().find(|key| key.as_str() == language))
            .or_else(|| {
                keys.iter()
                    .find(|key| key.starts_with(&format!("{language}-")))
            })
            .map(|key| (*key).clone());
    }
    let native_keys = native
        .into_iter()
        .flat_map(|map| map.keys())
        .filter(|key| usable(key))
        .collect::<Vec<_>>();
    // Without source-language metadata, multiple translated tracks are ambiguous.
    // Let auto mode transcribe speech instead of choosing alphabetically (e.g. German).
    (native_keys.len() == 1)
        .then(|| native_keys[0].clone())
        .or_else(|| (keys.len() == 1).then(|| keys[0].clone()))
}

fn download_native_subtitle(
    app: &tauri::AppHandle,
    state: &RuntimeState,
    request: &DownloadRequest,
    job_dir: &Path,
) -> Result<Option<PathBuf>, String> {
    let info_path = job_dir.join("视频信息.json");
    let info: Value =
        serde_json::from_str(&fs::read_to_string(&info_path).map_err(|error| error.to_string())?)
            .map_err(|error| error.to_string())?;
    let Some(language) = preferred_subtitle_language(&info, &request.options.language) else {
        return Ok(None);
    };
    emit_progress(
        app,
        &request.job_id,
        "transcribing",
        0.0,
        format!("正在获取 {language} 原文字幕"),
    );
    let mut command = Command::new(find_tool(app, "yt-dlp.exe").ok_or("下载引擎尚未就绪")?);
    command
        .args([
            "--encoding",
            "utf-8",
            "--no-color",
            "--skip-download",
            "--write-subs",
            "--write-auto-subs",
            "--sub-langs",
            &language,
            "--convert-subs",
            "srt",
            "--socket-timeout",
            "15",
            "--retries",
            "1",
            "--ignore-config",
        ])
        .arg("--ffmpeg-location")
        .arg(find_tool(app, "ffmpeg.exe").ok_or("媒体处理引擎尚未就绪")?)
        .arg("--paths")
        .arg(job_dir)
        .arg("--output")
        .arg("视频.%(ext)s")
        .arg("--load-info-json")
        .arg(&info_path);
    let _cookies = add_cookie_args(app, &mut command, &request.url);
    run_streaming(app, state, &request.job_id, "transcribing", &mut command)?;
    let path = job_dir.join(format!("视频.{language}.srt"));
    Ok(path.is_file().then_some(path))
}

// Only this newly created task directory is disposable, never a previous download.
struct DownloadWorkspace(PathBuf);

impl DownloadWorkspace {
    fn create(output_root: &Path, job_id: &str) -> Result<Self, String> {
        if job_id.is_empty()
            || job_id.len() > 80
            || !job_id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-')
        {
            return Err("任务标识无效".into());
        }
        let root = fs::canonicalize(output_root).map_err(|error| error.to_string())?;
        let path = root.join(format!(".yinglian-{job_id}"));
        fs::create_dir(&path).map_err(|error| format!("无法创建独立下载任务：{error}"))?;
        Ok(Self(path))
    }

    fn publish(
        &self,
        media: &Path,
        keep_video: bool,
        subtitle: Option<&Path>,
    ) -> Result<PathBuf, String> {
        let job_dir = media.parent().ok_or("输出目录无效")?;
        let relative = job_dir
            .strip_prefix(&self.0)
            .map_err(|_| "下载结果不在本次任务目录内")?;
        let root = self.0.parent().ok_or("保存目录无效")?;
        let destination = root.join(relative);
        let parent = destination.parent().ok_or("任务目录无效")?;
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        let name = destination
            .file_name()
            .ok_or("任务名称无效")?
            .to_string_lossy();
        // Re-downloading the same video gets its own folder; never overwrite old files.
        let mut index = 1;
        let destination = loop {
            let candidate = if index == 1 {
                destination.clone()
            } else {
                parent.join(format!("{name} ({index})"))
            };
            match fs::create_dir(&candidate) {
                Ok(()) => break candidate,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => index += 1,
                Err(error) => return Err(format!("无法创建成品目录：{error}")),
            }
        };
        let mut files = Vec::new();
        if keep_video {
            files.push((
                media.to_path_buf(),
                media.file_name().ok_or("视频文件名无效")?.to_os_string(),
            ));
        }
        for entry in fs::read_dir(job_dir)
            .map_err(|error| error.to_string())?
            .flatten()
        {
            let name = entry.file_name();
            if matches!(
                name.to_str(),
                Some("封面.jpg" | "封面.jpeg" | "封面.png" | "封面.webp")
            ) {
                files.push((entry.path(), name));
            }
        }
        if let Some(path) = subtitle {
            files.push((path.to_path_buf(), "原版字幕.srt".into()));
        }
        for (source, name) in files {
            fs::rename(source, destination.join(name))
                .map_err(|error| format!("无法保存成品文件：{error}"))?;
        }
        Ok(destination)
    }
}

impl Drop for DownloadWorkspace {
    fn drop(&mut self) {
        // Canonical parent and create_dir (not create_dir_all) above establish ownership.
        // Refuse cleanup if the directory was replaced with a link/reparse point.
        if fs::canonicalize(&self.0).ok().as_ref() == Some(&self.0) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

fn visible_directory(path: &Path) -> String {
    let path = path.to_string_lossy();
    if let Some(unc) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else {
        path.strip_prefix(r"\\?\").unwrap_or(&path).to_string()
    }
}

fn download_with_engine(app: &tauri::AppHandle, state: &RuntimeState, request: &DownloadRequest,
    url: &str, directory: &Path, prepared: Option<&PreparedTikTok>) -> Result<PathBuf, String> {
    let ffmpeg = find_tool(app, "ffmpeg.exe").ok_or("媒体处理引擎尚未就绪")?;
    let mut command = Command::new(find_tool(app, "yt-dlp.exe").ok_or("下载引擎尚未就绪")?);
    command
        .arg("--encoding")
        .arg("utf-8")
        .arg("--newline")
        .arg("--no-color")
        .arg("--no-playlist")
        .args(["--ignore-config", "--socket-timeout", "20", "--retries", "2"])
        .arg("--continue")
        .arg("--windows-filenames")
        .arg("--trim-filenames")
        .arg("140")
        .arg("--ffmpeg-location")
        .arg(ffmpeg.parent().unwrap_or(Path::new(".")))
        .arg("--merge-output-format")
        .arg("mp4")
        .arg("--format")
        .arg(quality_selector(&request.options.quality))
        .arg("--write-info-json")
        .arg("--clean-info-json")
        .arg("--progress-template")
        .arg("download:%(progress._percent_str)s %(progress._speed_str)s ETA %(progress._eta_str)s")
        .arg("--print")
        .arg("after_move:__YINGLIAN_FILE__%(filepath)s")
        .arg("--paths")
        .arg(directory)
        .arg("--output")
        .arg("%(uploader,uploader_id|未知作者)s/%(upload_date>%Y-%m-%d)s_%(title).80B_[%(id)s]/视频.%(ext)s");
    if request.options.include_thumbnail {
        command
            .arg("--write-thumbnail")
            .arg("--convert-thumbnails")
            .arg("jpg");
    }
    let _cookies;
    if let Some(prepared) = prepared {
        command.args(["--force-overwrites", "--no-continue", "--retries", "0"]);
        if let Some(cookie_path) = prepared.cookie_path.as_ref() {
            _cookies = None;
            network::yt(&mut command, &url);
            command
                .arg("--impersonate")
                .arg("Edge-101:Windows-10")
                .arg("--cookies")
                .arg(cookie_path)
                .arg("--http-chunk-size")
                .arg("1M");
        } else {
            _cookies = add_cookie_args(&app, &mut command, &url);
        }
        command.arg("--load-info-json").arg(&prepared.info_path);
    } else {
        _cookies = add_cookie_args(&app, &mut command, &url);
        command.arg(&url);
    }
    let download = run_streaming(&app, &state, &request.job_id, "downloading", &mut command);
    let output = download?;
    let media_file = output
        .output_file
        .or_else(|| {
            tiktok_video_id(&url)
                .and_then(|video_id| find_tiktok_media_file(directory, &video_id))
        })
        .ok_or("下载完成但没有找到输出文件")?;
    Ok(media_file)
}

fn execute_download(
    app: tauri::AppHandle,
    state: RuntimeState,
    request: DownloadRequest,
) -> Result<DownloadResult, String> {
    let url = validate_url(&request.url)?;
    let mut output_root = PathBuf::from(request.options.download_dir.trim());
    if output_root.as_os_str().is_empty() {
        return Err("请选择下载目录".into());
    }
    if let Some(category) = &request.options.category {
        output_root = library::category_path(&output_root, category)?;
    }
    fs::create_dir_all(&output_root).map_err(|error| format!("无法创建下载目录：{error}"))?;
    let workspace = DownloadWorkspace::create(&output_root, &request.job_id)?;
    emit_progress(
        &app,
        &request.job_id,
        "downloading",
        0.0,
        "正在读取视频信息",
    );

    let _ = accounts::sync(&app, false);
    if is_douyin_url(&url) && !login_profile_exists(&app) {
        let profile = public_edge_profile_dir(&app)?;
        if !public_session_fresh(&profile) {
            emit_progress(
                &app,
                &request.job_id,
                "downloading",
                0.0,
                "正在建立抖音匿名访客会话",
            );
            let edge = find_edge().ok_or("未找到 Windows 自带的 Microsoft Edge")?;
            scan_profile_with_edge(&edge, &profile, &url, 0)?;
        }
    }

    let media_file = if is_tiktok_url(&url) {
        tiktok::download(&app, &state, &request, &url, &workspace.0)?
    } else {
        download_with_engine(&app, &state, &request, &url, &workspace.0, None)?
    };
    let job_dir = media_file.parent().ok_or("输出目录无效")?.to_path_buf();
    let (title, platform) = postprocess_metadata(&job_dir)?;
    let payload = fs::read(job_dir.join("视频信息.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or(Value::Null);
    let mut preview = preview_from_payload(url.clone(), payload);
    if let Some(image) = fs::read(job_dir.join("封面.jpg"))
        .ok()
        .and_then(|bytes| thumbnail_data(&bytes))
    {
        preview.thumbnail = Some(image);
    } else {
        preview = inline_thumbnail(preview);
    }
    let mut warning = None;
    let mut native_subtitle = if request.options.include_original_subtitle
        || matches!(request.options.transcript_mode.as_str(), "native" | "auto")
    {
        match download_native_subtitle(&app, &state, &request, &job_dir) {
            Ok(path) => path,
            Err(error) => {
                warning = Some(format!("原文字幕获取失败：{error}"));
                None
            }
        }
    } else {
        None
    };
    let mut source_language = if request.options.language == "auto" {
        native_subtitle
            .as_ref()
            .and_then(|path| language_from_subtitle(path))
            .unwrap_or_else(|| "unknown".into())
    } else {
        request.options.language.clone()
    };
    let mut segments = Vec::new();

    if request.options.transcript_mode == "native" || request.options.transcript_mode == "auto" {
        if let Some(subtitle) = native_subtitle.as_ref() {
            match parse_srt(subtitle) {
                Ok(parsed) if !parsed.is_empty() => segments = parsed,
                Ok(_) => warning = Some("平台字幕内容为空".into()),
                Err(error) => warning = Some(error),
            }
        } else if request.options.transcript_mode == "native" {
            warning.get_or_insert_with(|| "平台没有提供可用的原文字幕".into());
        }
    }
    let needs_ai = request.options.transcript_mode == "ai"
        || (request.options.transcript_mode == "auto" && segments.is_empty());
    if needs_ai {
        match transcribe(&app, &state, &request, &media_file) {
            Ok((detected, parsed)) => {
                source_language = detected;
                segments = parsed;
                if !request.options.include_original_subtitle {
                    warning = None;
                }
            }
            Err(error) => warning = Some(format!("视频已下载，AI 文案未生成：{error}")),
        }
    }
    // If platform metadata did not identify the original language, use ASR's
    // detected language to select one original track, not a translated track at random.
    if request.options.include_original_subtitle
        && native_subtitle.is_none()
        && !segments.is_empty()
        && source_language != "unknown"
        && request.options.language == "auto"
    {
        let mut original_request = request.clone();
        original_request.options.language = source_language.clone();
        match download_native_subtitle(&app, &state, &original_request, &job_dir) {
            Ok(path) => native_subtitle = path,
            Err(error) => warning = Some(format!("原版字幕获取失败：{error}")),
        }
    }
    let output_dir = workspace.publish(
        &media_file,
        request.options.include_video,
        native_subtitle
            .as_deref()
            .filter(|_| request.options.include_original_subtitle),
    )?;
    Ok(DownloadResult {
        output_dir: visible_directory(&output_dir),
        title,
        platform,
        thumbnail: preview.thumbnail,
        uploader: preview.uploader,
        duration: preview.duration,
        transcript_available: !segments.is_empty(),
        source_language,
        segments,
        warning,
    })
}

#[tauri::command]
async fn download_item(
    app: tauri::AppHandle,
    state: State<'_, RuntimeState>,
    request: DownloadRequest,
) -> Result<DownloadResult, String> {
    let runtime = state.inner().clone();
    let log_app = app.clone();
    let job_id = request.job_id.clone();
    let platform = if is_tiktok_url(&request.url) {
        "tiktok"
    } else if is_douyin_url(&request.url) {
        "douyin"
    } else {
        "other"
    };
    runtime_log(
        &log_app,
        format!("download_start job={job_id} platform={platform}"),
    );
    let result =
        tauri::async_runtime::spawn_blocking(move || execute_download(app, runtime, request))
            .await
            .map_err(|error| error.to_string());
    if let Ok(mut cancelled) = state.cancelled.lock() { cancelled.remove(&job_id); }
    let result = result?;
    match &result {
        Ok(download) => runtime_log(
            &log_app,
            format!(
                "download_complete job={job_id} platform={} transcript={} language={} warning={} output={}",
                download.platform,
                download.transcript_available,
                download.source_language,
                download.warning.as_deref().unwrap_or("none"),
                download.output_dir
            ),
        ),
        Err(error) => runtime_log(
            &log_app,
            format!("download_failed job={job_id} platform={platform} error={error}"),
        ),
    }
    result
}

#[tauri::command]
fn cancel_job(state: State<'_, RuntimeState>, job_id: String) -> Result<(), String> {
    state.cancelled.lock().map_err(|_| "任务状态不可用")?.insert(job_id.clone());
    let process_id = state
        .processes
        .lock()
        .map_err(|_| "任务状态不可用")?
        .get(&job_id)
        .copied();
    let Some(process_id) = process_id else { return Ok(()); };
    let mut command = Command::new("taskkill.exe");
    hidden(&mut command)
        .arg("/PID")
        .arg(process_id.to_string())
        .arg("/T")
        .arg("/F");
    command
        .status()
        .map_err(|error| format!("取消任务失败：{error}"))?;
    Ok(())
}

fn model_download_candidates(
    official_url: String,
    mirror_url: String,
    proxy: Option<String>,
    prefer_mirror: bool,
) -> Vec<(String, Option<String>, &'static str)> {
    match (proxy, prefer_mirror) {
        (Some(addr), false) => vec![
            (official_url, Some(addr), "官方源（代理）"),
            (mirror_url, None, "国内镜像（直连）"),
        ],
        (Some(addr), true) => vec![
            (mirror_url, None, "国内镜像（直连）"),
            (official_url, Some(addr), "官方源（代理）"),
        ],
        (None, _) => vec![
            (mirror_url, None, "国内镜像（直连）"),
            (official_url, None, "官方源（直连）"),
        ],
    }
}

fn download_file_to_part<F>(
    partial: &Path,
    candidates: &[(String, Option<String>, &'static str)],
    min_bytes: u64,
    cancel: &AtomicBool,
    mut on_progress: F,
) -> Result<(u64, bool), String>
where
    F: FnMut(u64, Option<u64>),
{
    let mut errors = Vec::new();
    for (url, proxy, label) in candidates {
        if cancel.load(Ordering::Relaxed) {
            let _ = fs::remove_file(partial);
            return Err("模型下载已取消".into());
        }
        let client = match network::client_at(proxy.as_deref())
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(20 * 60))
            .build()
        {
            Ok(client) => client,
            Err(error) => {
                errors.push(format!("{label}初始化失败：{error}"));
                continue;
            }
        };
        let mut response = match client
            .get(url)
            .header(reqwest::header::USER_AGENT, BROWSER_USER_AGENT)
            .send()
            .and_then(reqwest::blocking::Response::error_for_status)
        {
            Ok(response) => response,
            Err(error) => {
                errors.push(format!("{label}连接失败：{error}"));
                continue;
            }
        };
        let total = response.content_length();
        let mut file = match File::create(partial) {
            Ok(file) => file,
            Err(error) => return Err(format!("无法创建模型文件：{error}")),
        };
        let mut buffer = vec![0u8; 128 * 1024];
        let mut downloaded = 0u64;
        let mut stream_err: Option<String> = None;
        loop {
            if cancel.load(Ordering::Relaxed) {
                drop(file);
                let _ = fs::remove_file(partial);
                return Err("模型下载已取消".into());
            }
            let size = match response.read(&mut buffer) {
                Ok(size) => size,
                Err(error) => {
                    stream_err = Some(format!("{label}下载中断：{error}"));
                    break;
                }
            };
            if size == 0 {
                break;
            }
            if let Err(error) = file.write_all(&buffer[..size]) {
                drop(file);
                let _ = fs::remove_file(partial);
                return Err(format!("模型写入失败：{error}"));
            }
            downloaded += size as u64;
            on_progress(downloaded, total);
        }
        if let Some(err) = stream_err {
            drop(file);
            let _ = fs::remove_file(partial);
            errors.push(err);
            continue;
        }
        if let Err(error) = file.sync_all() {
            drop(file);
            let _ = fs::remove_file(partial);
            return Err(format!("模型保存失败：{error}"));
        }
        if downloaded < min_bytes {
            let _ = fs::remove_file(partial);
            errors.push(format!("{label}文件不完整（仅 {downloaded} 字节）"));
            continue;
        }
        let used_mirror = url.starts_with(MODEL_MIRROR_BASE_URL)
            || url.starts_with(TRANSLATION_MIRROR_BASE_URL);
        return Ok((downloaded, used_mirror));
    }
    Err(format!(
        "模型下载失败（已尝试国内镜像直连与官方源）：{}",
        errors.join("；")
    ))
}

#[tauri::command]
async fn download_model(
    app: tauri::AppHandle,
    state: State<'_, RuntimeState>,
    model_id: String,
) -> Result<(), String> {
    let target = model_path(&app, &model_id)?;
    if target.is_file() {
        return Ok(());
    }
    let spec = model_specs()
        .into_iter()
        .find(|model| model.0 == model_id)
        .ok_or("不支持的模型")?;
    let cancel = state.cancel_model.clone();
    cancel.store(false, Ordering::Relaxed);
    tauri::async_runtime::spawn_blocking(move || {
        let partial = target.with_extension("bin.part");
        let official_url = format!("{MODEL_BASE_URL}/ggml-{model_id}.bin");
        let mirror_url = format!("{MODEL_MIRROR_BASE_URL}/ggml-{model_id}.bin");
        let proxy = network::endpoint(&official_url);
        let prefer_mirror = proxy.is_none();
        let candidates = model_download_candidates(official_url, mirror_url, proxy, prefer_mirror);
        let mut last_percent = -1i64;
        download_file_to_part(
            &partial,
            &candidates,
            spec.2.saturating_mul(9) / 10,
            &cancel,
            |downloaded, total_len| {
                let total = total_len.unwrap_or(spec.2);
                let percent = downloaded
                    .saturating_mul(100)
                    .checked_div(total)
                    .unwrap_or(0) as i64;
                if percent != last_percent {
                    last_percent = percent;
                    let _ = app.emit(
                        "model-progress",
                        ModelProgress {
                            model_id: model_id.clone(),
                            percent: percent as f64,
                            downloaded,
                            total,
                            message: format!("正在下载 {} 模型", spec.1),
                        },
                    );
                }
            },
        )?;
        fs::rename(&partial, &target).map_err(|error| format!("模型安装失败：{error}"))?;
        Ok(())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn download_translation_model(
    app: tauri::AppHandle,
    state: State<'_, RuntimeState>,
) -> Result<(), String> {
    if translation_model_installed(&app) {
        return Ok(());
    }
    let root = translation_model_dir(&app)?;
    let cancel = state.cancel_model.clone();
    cancel.store(false, Ordering::Relaxed);
    tauri::async_runtime::spawn_blocking(move || {
        let proxy = network::endpoint(TRANSLATION_BASE_URL);
        let mut prefer_mirror = proxy.is_none();
        let mut completed = TRANSLATION_MODEL_FILES
            .iter()
            .filter_map(|(name, expected)| {
                fs::metadata(root.join(name))
                    .ok()
                    .filter(|item| item.len() >= *expected)
                    .map(|_| *expected)
            })
            .sum::<u64>();

        for (name, expected) in TRANSLATION_MODEL_FILES {
            if cancel.load(Ordering::Relaxed) {
                return Err("模型下载已取消".into());
            }
            let target = root.join(name);
            if fs::metadata(&target)
                .map(|item| item.len() >= expected)
                .unwrap_or(false)
            {
                continue;
            }
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)
                    .map_err(|error| format!("无法创建翻译模型目录：{error}"))?;
            }
            let partial = PathBuf::from(format!("{}.part", target.to_string_lossy()));
            let _ = fs::remove_file(&partial);
            let official_url = format!("{TRANSLATION_BASE_URL}/{name}");
            let mirror_url = format!("{TRANSLATION_MIRROR_BASE_URL}/{name}");
            let candidates =
                model_download_candidates(official_url, mirror_url, proxy.clone(), prefer_mirror);
            let (_, used_mirror) =
                download_file_to_part(&partial, &candidates, expected, &cancel, |current, _| {
                    let downloaded = completed.saturating_add(current);
                    let _ = app.emit(
                        "model-progress",
                        ModelProgress {
                            model_id: "translation".into(),
                            percent: (downloaded.saturating_mul(100) / TRANSLATION_MODEL_BYTES)
                                .min(100) as f64,
                            downloaded,
                            total: TRANSLATION_MODEL_BYTES,
                            message: "正在下载中文翻译模型".into(),
                        },
                    );
                })?;
            if used_mirror {
                prefer_mirror = true;
            }
            fs::rename(&partial, &target).map_err(|error| format!("翻译模型安装失败：{error}"))?;
            completed = completed.saturating_add(expected);
        }
        Ok(())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
fn cancel_model_download(state: State<'_, RuntimeState>) {
    state.cancel_model.store(true, Ordering::Relaxed);
}

#[tauri::command]
fn delete_model(app: tauri::AppHandle, model_id: String) -> Result<(), String> {
    let path = model_path(&app, &model_id)?;
    if path.is_file() {
        fs::remove_file(path).map_err(|error| format!("无法删除模型：{error}"))?;
    }
    Ok(())
}

#[tauri::command]
fn delete_translation_model(app: tauri::AppHandle) -> Result<(), String> {
    let path = translation_model_dir(&app)?;
    if path.is_dir() {
        fs::remove_dir_all(path).map_err(|error| format!("无法删除翻译模型：{error}"))?;
    }
    Ok(())
}

pub fn run() {
    #[allow(unused_mut)]
    let mut context = tauri::generate_context!();
    #[cfg(feature = "team-smoke")]
    if std::env::var_os("PAOLIANG_NETWORK_QA").is_some() {
        context.config_mut().identifier = format!("org.yinglian.network-qa-{}", process::id());
        if let Some(window) = context.config_mut().app.windows.first_mut() {
            window.title = "跑量影链工坊 · 代理验收（隔离配置）".into();
        }
    }
    #[cfg(feature = "team-smoke")]
    if std::env::var_os("YINGLIAN_PERSONAL_PREVIEW").is_some() {
        context.config_mut().identifier = "org.yinglian.personal-preview".into();
        if let Some(window) = context.config_mut().app.windows.first_mut() {
            window.title = "跑量影链工坊 · 个人直连测试版（未安装）".into();
        }
    }
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _, _| {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.show();
                let _ = window.set_focus();
            }
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .setup(|app| {
            // Logical defaults can exceed a laptop's work area at 125–200% DPI.
            // Reserve space for decorations/taskbar; never change system scaling.
            if let Some(window) = app.get_webview_window("main") {
                if let Ok(Some(monitor)) = window.current_monitor() {
                    let area = monitor.work_area();
                    let scale = monitor.scale_factor();
                    let width = (area.size.width as f64 / scale - 32.0).clamp(320.0, 1280.0);
                    let height = (area.size.height as f64 / scale - 64.0).clamp(300.0, 800.0);
                    let _ = window.set_min_size(Some(tauri::LogicalSize::new(width.min(720.0), height.min(480.0))));
                    let _ = window.set_size(tauri::LogicalSize::new(width, height));
                    // Center the *outer* window inside the work area, not the
                    // full monitor: the taskbar may be on any edge.
                    if let Ok(outer) = window.outer_size() {
                        let x = area.position.x + area.size.width.saturating_sub(outer.width) as i32 / 2;
                        let y = area.position.y + area.size.height.saturating_sub(outer.height) as i32 / 2;
                        let _ = window.set_position(tauri::PhysicalPosition::new(x, y));
                    }
                }
            }
            network::init(app.handle())?;
            let panic_app = app.handle().clone();
            std::panic::set_hook(Box::new(move |info| {
                // Do not log arbitrary panic payloads: they can contain signed URLs or cookies.
                if let Some(location) = info.location() {
                    runtime_log(&panic_app, format!("panic file={} line={} column={}", location.file(), location.line(), location.column()));
                }
            }));
            let model_root = Arc::new(RwLock::new(model_dir(app.handle())?));
            let model_server_url = start_model_server(model_root.clone())?;
            app.manage(RuntimeState {
                processes: Arc::new(Mutex::new(HashMap::new())),
                cancelled: Arc::new(Mutex::new(HashSet::new())),
                cancel_model: Arc::new(AtomicBool::new(false)),
                model_root,
                model_server_url,
            });
            team::start(app.handle())?;
            automation::start(app.handle())?;
            let show =
                tauri::menu::MenuItem::with_id(app, "show", "打开跑量影链工坊", true, None::<&str>)?;
            let quit = tauri::menu::MenuItem::with_id(
                app,
                "quit",
                "退出（停止收件、订阅和录制）",
                true,
                None::<&str>,
            )?;
            let menu = tauri::menu::Menu::with_items(app, &[&show, &quit])?;
            let mut tray = tauri::tray::TrayIconBuilder::new()
                .tooltip("跑量影链工坊 · 飞书视频收件")
                .menu(&menu)
                .on_menu_event(|app, event| {
                    if event.id.as_ref() == "quit" {
                        let app = app.clone();
                        thread::spawn(move || { automation::shutdown(&app); app.exit(0); });
                    } else if let Some(window) = app.get_webview_window("main") {
                        let _ = window.show();
                        let _ = window.set_focus();
                    }
                });
            if let Some(icon) = app.default_window_icon() {
                tray = tray.icon(icon.clone());
            }
            tray.build(app)?;
            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                if team::enabled(window.app_handle()) || automation::enabled(window.app_handle()) {
                    api.prevent_close();
                    let _ = window.hide();
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            automation::automation_snapshot,
            automation::subscription_add,
            automation::subscription_action,
            automation::automation_ack,
            automation::live_start,
            automation::live_stop,
            live_monitor::live_monitor_add,
            live_monitor::live_monitor_action,
            library::library_load,
            library::library_save,
            library::read_bilingual,
            library::relocate_output,
            team::team_snapshot,
            team::team_register,
            team::team_cancel_register,
            team::team_open_registration,
            team::team_confirm_pair,
            team::team_save,
            team::team_action,
            team::team_prepare_text,
            team::team_text_done,
            runtime_info,
            choose_download_dir,
            choose_model_dir,
            get_ai_settings,
            save_ai_settings,
            test_ai_translation,
            list_ai_models,
            translate_with_ai,
            open_directory,
            launch_login,
            accounts::account_statuses,
            network::network_settings,
            network::update_proxy,
            network::save_network_settings,
            network::detect_local_proxy,
            network::test_network_proxy,
            scan_profile,
            inspect_items,
            download_item,
            cancel_job,
            download_model,
            download_translation_model,
            cancel_model_download,
            delete_model,
            delete_translation_model,
            save_translation
        ])
        .run(context)
        .expect("跑量影链工坊启动失败");
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unicode_progress_never_slices_inside_a_character() {
        for prefix in ["download:", "下载", "文件\u{a0}", "中文标题😃", "进度\u{3000}", "100％ "] {
            assert_eq!(parse_percent(&format!("{prefix}42.5% 1MiB/s")), Some(42.5));
            assert_eq!(parse_percent(&format!("{prefix}%")), None);
        }
        assert_eq!(parse_percent("download: 100.0%"), Some(100.0));
        assert_eq!(parse_percent("1000%"), None);
        assert_eq!(parse_percent("无进度"), None);
        // Regression covers every UTF-8 scalar before the numeric token, including NBSP.
        for c in (0..=0x10ffff).filter_map(char::from_u32).filter(|c| !c.is_ascii()) {
            assert_eq!(parse_percent(&format!("{c}1%")), Some(1.0));
        }
    }

    #[test]
    fn cookie_lock_is_not_reported_as_bad_link_or_missing_login() {
        let message = user_error("ERROR: Could not copy Chrome cookie database. See issue/7271");
        assert!(message.contains("占用会话"));
        assert!(!message.contains("会话已经失效"));
        assert!(user_error("Failed to decrypt with DPAPI").contains("解密失败"));
    }

    #[test]
    fn subtitle_selection_uses_one_original_language_not_all_translations() {
        let info = serde_json::json!({"language":"id", "subtitles":{"en":[{}]}, "automatic_captions":{"id-orig":[{}],"id":[{}],"en":[{}],"zh-Hans":[{}]}});
        assert_eq!(
            preferred_subtitle_language(&info, "auto").as_deref(),
            Some("id-orig")
        );
        assert_eq!(
            preferred_subtitle_language(&info, "en").as_deref(),
            Some("en")
        );
        assert!(preferred_subtitle_language(&info, "ja").is_none());
        assert!(preferred_subtitle_language(
            &serde_json::json!({"subtitles":{"en":[{}],"de":[{}]}}),
            "auto"
        )
        .is_none());
        assert!(preferred_subtitle_language(
            &serde_json::json!({"subtitles":{"live_chat":[{}]}}),
            "auto"
        )
        .is_none());
    }

    #[test]
    fn translation_saves_only_bilingual_copy_and_rejects_empty_results() {
        let directory = std::env::temp_dir().join(format!(
            "yinglian-translation-test-{}-{}",
            process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&directory).unwrap();
        let output_dir = directory.to_string_lossy().into_owned();
        fs::write(directory.join("字幕.srt"), "1\r\n00:00:00,000 --> 00:00:02,000\r\nHello\r\n\r\n2\r\n00:00:02,000 --> 00:00:04,000\r\nSelamat pagi\r\n").unwrap();
        let segments = parse_srt(&directory.join("字幕.srt")).unwrap();
        assert_eq!(segments.len(), 2);
        assert_eq!(segments[1].start, "00:00:02,000");
        let translated = vec!["你好".to_string(), "早上好".to_string()];
        save_translation(SaveTranslationRequest {
            output_dir: output_dir.clone(),
            segments: segments.clone(),
            translations: translated.clone(),
        })
        .unwrap();
        assert_eq!(
            fs::read_to_string(directory.join("双语文案.txt")).unwrap(),
            "Hello\n你好\n\nSelamat pagi\n早上好"
        );
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 2);
        assert!(save_translation(SaveTranslationRequest {
            output_dir,
            segments,
            translations: vec!["".into(), "".into()]
        })
        .is_err());
        // Only this uniquely named test directory and its known outputs are removed.
        for name in ["字幕.srt", "双语文案.txt"] {
            fs::remove_file(directory.join(name)).unwrap();
        }
        fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn finished_folders_exclude_work_files_preserve_old_downloads_and_honor_choices() {
        let root = std::env::temp_dir().join(format!(
            "yinglian-output-test-{}-{}",
            process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        let old = root.join("作者/视频");
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("旧文件.txt"), "keep").unwrap();
        for (index, (video, cover, subtitle)) in [
            (true, true, true),
            (true, true, false),
            (false, false, true),
            (true, false, false),
        ]
        .into_iter()
        .enumerate()
        {
            let workspace = DownloadWorkspace::create(&root, &format!("test-{index}")).unwrap();
            let staged = workspace.0.join("作者/视频");
            fs::create_dir_all(&staged).unwrap();
            fs::write(staged.join("视频.mp4"), "video").unwrap();
            if cover {
                fs::write(staged.join("封面.jpg"), "cover").unwrap();
            }
            fs::write(staged.join("视频.en.srt"), "original").unwrap();
            fs::write(staged.join("视频.info.json"), "{}").unwrap();
            fs::write(staged.join("中间文案.txt"), "work only").unwrap();
            let native = staged.join("视频.en.srt");
            let output = workspace
                .publish(
                    &staged.join("视频.mp4"),
                    video,
                    subtitle.then_some(native.as_path()),
                )
                .unwrap();
            assert_ne!(output, old);
            assert!(output
                .file_name()
                .unwrap()
                .to_string_lossy()
                .ends_with(&format!("({})", index + 2)));
            let names: HashSet<_> = fs::read_dir(&output)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            assert_eq!(
                names.len(),
                video as usize + cover as usize + subtitle as usize
            );
            assert_eq!(names.contains("视频.mp4"), video);
            assert_eq!(names.contains("封面.jpg"), cover);
            assert_eq!(names.contains("原版字幕.srt"), subtitle);
            let scratch = workspace.0.clone();
            drop(workspace);
            assert!(!scratch.exists());
            assert_eq!(fs::read_to_string(old.join("旧文件.txt")).unwrap(), "keep");
            for entry in fs::read_dir(&output).unwrap() {
                fs::remove_file(entry.unwrap().path()).unwrap();
            }
            // Keep the folder until all iterations finish, exercising duplicate naming.
        }
        assert!(DownloadWorkspace::create(&root, "../unsafe").is_err());
        let unfinished = DownloadWorkspace::create(&root, "cancelled").unwrap();
        let scratch = unfinished.0.clone();
        fs::write(scratch.join("视频.part"), "partial").unwrap();
        drop(unfinished);
        assert!(!scratch.exists());
        fs::remove_file(old.join("旧文件.txt")).unwrap();
        for entry in fs::read_dir(root.join("作者")).unwrap() {
            fs::remove_dir(entry.unwrap().path()).unwrap();
        }
        fs::remove_dir(root.join("作者")).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn thumbnail_inline_data_rejects_html_and_oversized_responses() {
        assert!(thumbnail_data(b"<html>Access denied</html>").is_none());
        assert!(thumbnail_data(&vec![0xff; 2 * 1024 * 1024 + 1]).is_none());
        assert!(thumbnail_data(&[0xff, 0xd8, 0xff, 1])
            .unwrap()
            .starts_with("data:image/jpeg;base64,"));
    }

    #[test]
    fn ai_endpoint_accepts_common_openai_urls() {
        assert_eq!(
            normalize_ai_endpoint("https://api.openai.com/v1").unwrap(),
            "https://api.openai.com/v1/chat/completions"
        );
        assert_eq!(
            normalize_ai_endpoint("https://example.com").unwrap(),
            "https://example.com/v1/chat/completions"
        );
        assert_eq!(
            normalize_ai_endpoint("http://127.0.0.1:11434/v1/chat/completions").unwrap(),
            "http://127.0.0.1:11434/v1/chat/completions"
        );
        assert!(normalize_ai_endpoint("file:///tmp/model").is_err());
        assert_eq!(
            normalize_ai_models_endpoint("https://api.openai.com/v1").unwrap(),
            "https://api.openai.com/v1/models"
        );
        assert_eq!(
            normalize_ai_models_endpoint("https://example.com/v1/chat/completions").unwrap(),
            "https://example.com/v1/models"
        );
    }

    #[test]
    fn ai_translation_response_preserves_segment_count() {
        let translations =
            parse_ai_translations("```json\n{\"translations\":[\"你好\",\"欢迎\"]}\n```", 2)
                .unwrap();
        assert_eq!(translations, ["你好", "欢迎"]);
        assert!(parse_ai_translations("{\"translations\":[\"只有一条\"]}", 2).is_err());
    }

    #[test]
    fn ai_error_detail_supports_common_response_shapes() {
        assert_eq!(
            ai_error_detail(&serde_json::json!({"error": "Invalid API key"})),
            "Invalid API key"
        );
        assert_eq!(
            ai_error_detail(&serde_json::json!({"error": {"message": "quota exceeded"}})),
            "quota exceeded"
        );
        assert_eq!(
            ai_error_detail(&serde_json::json!({"message": "model unavailable"})),
            "model unavailable"
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn api_key_is_protected_with_windows_dpapi() {
        let encrypted = protect_secret("sk-local-test").unwrap();
        assert!(!encrypted.contains("sk-local-test"));
        assert_eq!(unprotect_secret(&encrypted).unwrap(), "sk-local-test");
    }

    #[test]
    fn openai_compatible_translation_call_works() {
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buffer = [0_u8; 16_384];
            let size = stream.read(&mut buffer).unwrap();
            let request = String::from_utf8_lossy(&buffer[..size]);
            assert!(request.starts_with("POST /v1/chat/completions HTTP/1.1"));
            assert!(request
                .to_ascii_lowercase()
                .contains("authorization: bearer unit-secret"));
            let content = "{\"choices\":[{\"message\":{\"content\":\"{\\\"translations\\\":[\\\"你好\\\"]}\"}}]}";
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                content.len(),
                content
            );
            stream.write_all(response.as_bytes()).unwrap();
        });
        let translated = call_ai_translation(
            &format!("http://{address}/v1"),
            "unit-model",
            "unit-secret",
            &["hello".into()],
            "en",
        )
        .unwrap();
        server.join().unwrap();
        assert_eq!(translated, ["你好"]);
    }

    #[test]
    fn upstream_model_list_is_loaded_and_sorted() {
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buffer = [0_u8; 4096];
            let size = stream.read(&mut buffer).unwrap();
            let request = String::from_utf8_lossy(&buffer[..size]);
            assert!(request.starts_with("GET /v1/models HTTP/1.1"));
            assert!(request
                .to_ascii_lowercase()
                .contains("authorization: bearer unit-secret"));
            let content = "{\"data\":[{\"id\":\"model-z\"},{\"id\":\"model-a\"}]}";
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                content.len(),
                content
            );
            stream.write_all(response.as_bytes()).unwrap();
        });
        let models = fetch_ai_models(&format!("http://{address}/v1"), "unit-secret").unwrap();
        server.join().unwrap();
        assert_eq!(models, ["model-a", "model-z"]);
    }

    #[test]
    fn preview_uses_public_metadata() {
        let preview = preview_from_payload(
            "https://www.tiktok.com/@creator/video/1234567890123456789".into(),
            serde_json::json!({
                "title": "测试作品",
                "uploader": "creator",
                "thumbnail": "https://example.com/cover.jpg",
                "duration": 12.5,
                "filesize_approx": 1024_u64
            }),
        );
        assert_eq!(preview.platform, "TikTok");
        assert_eq!(preview.title, "测试作品");
        assert_eq!(preview.uploader, "creator");
        assert_eq!(preview.duration, Some(12.5));
        assert_eq!(preview.size_bytes, Some(1024));
        assert!(preview.error.is_none());
    }

    #[test]
    fn browser_command_survives_a_temporary_socket_timeout() {
        struct TimeoutOnce { bytes: std::io::Cursor<Vec<u8>>, first: bool }
        impl Read for TimeoutOnce {
            fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
                if self.first { self.first = false; return Err(std::io::ErrorKind::TimedOut.into()); }
                self.bytes.read(buffer)
            }
        }
        impl Write for TimeoutOnce {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> { Ok(bytes.len()) }
            fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
        }
        let text = br#"{"id":7,"result":{}}"#;
        let mut frame = vec![0x81, text.len() as u8]; frame.extend_from_slice(text);
        let stream = TimeoutOnce { bytes:std::io::Cursor::new(frame), first:true };
        let mut socket = tungstenite::WebSocket::from_raw_socket(stream, tungstenite::protocol::Role::Client, None);
        assert_eq!(cdp_call(&mut socket, 7, "Page.navigate", serde_json::json!({})).unwrap()["id"], 7);
    }
    #[test]
    fn tiktok_media_hosts_are_strictly_limited() {
        for url in ["http://v19.tiktokcdn.com/video", "https://user:pass@v19.tiktokcdn.com/video",
            "https://v19.tiktokcdn.com:8443/video", "https://evil.tiktokcdn-attack.com/video"] {
            assert!(!tiktok_media_url(url));
        }
        assert!(tiktok_media_url(
            "https://v16-webapp-prime.tiktok.com/video/tos/example"
        ));
        assert!(tiktok_media_url("https://v19-webapp-prime.us.tiktok.com/video/tos/example"));
        assert!(!tiktok_media_url("https://v19-webapp-prime.us.tiktok.com.evil.test/video"));
        assert!(tiktok_media_url("https://www.tiktok.com/aweme/v1/play/?video_id=example"));
        assert!(!tiktok_media_url("https://www.tiktok.com/aweme/v1/play/?video_id="));
        assert!(!tiktok_media_url("https://www.tiktok.com/other/?video_id=example"));
        assert!(tiktok_media_url(
            "https://v19.tiktokcdn.com/video/tos/example"
        ));
        assert!(tiktok_media_url(
            "https://v16m.tiktokcdn-us.com/video/tos/example"
        ));
        assert!(!tiktok_media_url(
            "https://v16-webapp-prime.tiktok.com.evil.example/video"
        ));
        assert!(!tiktok_media_url(
            "https://www.tiktok.com/@creator/video/1234567890123456789"
        ));
        assert!(!tiktok_media_url(
            "https://www.tiktok.com/aweme/v1/play/?item_id=123&tk=tt_chain_token"
        ));
    }

    #[test]
    fn tiktok_public_fallback_requires_matching_id_and_safe_cdn() {
        let payload = serde_json::json!({
            "code": 0,
            "data": {
                "id": "1234567890123456789",
                "hdplay": "https://v16m.tiktokcdn-us.com/video/tos/example",
                "play": "https://untrusted.example/video.mp4"
            }
        });
        assert_eq!(
            tiktok_media_from_public_fallback(&payload, "1234567890123456789").as_deref(),
            Some("https://v16m.tiktokcdn-us.com/video/tos/example")
        );
        assert!(tiktok_media_from_public_fallback(&payload, "9876543210123456789").is_none());
    }

    #[test]
    fn limited_quality_keeps_portrait_and_best_fallbacks() {
        let selector = quality_selector("480");
        assert!(selector.contains("height<=480"));
        assert!(selector.contains("width<=480"));
        assert!(selector.ends_with("/bv*+ba/b"));
    }

    #[test]
    fn ai_client_skips_proxy_for_local_and_domestic_endpoints() {
        assert!(!ai_uses_proxy("http://127.0.0.1:11434/v1"));
        assert!(!ai_uses_proxy("http://localhost:8000/v1"));
        assert!(!ai_uses_proxy("http://192.168.1.10:11434/v1"));
        assert!(!ai_uses_proxy("https://api.deepseek.com/v1"));
        assert!(!ai_uses_proxy("https://open.bigmodel.cn/api/paas/v4"));
        assert!(ai_uses_proxy("https://api.openai.com/v1"));
        assert!(ai_uses_proxy("https://openrouter.ai/api/v1"));
    }

    #[test]
    fn model_download_candidates_prioritize_domestic_mirror_direct_when_no_proxy() {
        let with_proxy = model_download_candidates(
            "https://huggingface.co/model.bin".into(),
            "https://hf-mirror.com/model.bin".into(),
            Some("http://127.0.0.1:17892".into()),
            false,
        );
        assert_eq!(with_proxy[0].0, "https://huggingface.co/model.bin");
        assert_eq!(with_proxy[0].1.as_deref(), Some("http://127.0.0.1:17892"));
        assert_eq!(with_proxy[1].0, "https://hf-mirror.com/model.bin");
        assert_eq!(with_proxy[1].1, None);

        let fallback_mirror = model_download_candidates(
            "https://huggingface.co/model.bin".into(),
            "https://hf-mirror.com/model.bin".into(),
            Some("http://127.0.0.1:17892".into()),
            true,
        );
        assert_eq!(fallback_mirror[0].0, "https://hf-mirror.com/model.bin");
        assert_eq!(fallback_mirror[0].1, None);

        let direct = model_download_candidates(
            "https://huggingface.co/model.bin".into(),
            "https://hf-mirror.com/model.bin".into(),
            None,
            true,
        );
        assert_eq!(direct[0].0, "https://hf-mirror.com/model.bin");
        assert_eq!(direct[0].1, None);
        assert_eq!(direct[1].0, "https://huggingface.co/model.bin");
        assert_eq!(direct[1].1, None);
    }
}
