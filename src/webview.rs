//! 手机号验证码登录（桌面端内置窗口）：通过宿主 `login.webview-capture.v1`
//! 在应用内嵌窗口打开 Phanthy 官方登录页，用户在官方页完成手机号、腾讯滑块
//! 和短信验证码登录，宿主读取 `phanthy_session` Cookie 后，插件再以该网页会话
//! 走官方 OAuth 授权码 + PKCE 换票并返回标准化账号对象。
//!
//! 不再把用户跳到系统默认浏览器，也不尝试绕过任何腾讯滑块验证。

use std::collections::BTreeMap;

use agent2api_wasm_sdk::{self as sdk, http, json, Error, Result, Value};

use crate::api::{self, BASE, CALLBACK, CLIENT_ID, SCOPE};
use crate::util::{form_encode, percent_decode, random_b64url, random_hex, sha256_b64url};

const KEY: &str = "phanthy.web_login";
const SCHEMA: u32 = 1;
const TTL_MS: i64 = 10 * 60 * 1000;
const METHOD_INDEX: u64 = 1;
const LOGIN_URL: &str = "https://code.phanthy.com/login";
const ORIGIN: &str = "https://code.phanthy.com";
const SESSION_COOKIE: &str = "phanthy_session";
const WEB_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

fn load() -> Result<sdk::state::Snapshot> {
    sdk::state::get(sdk::state::Scope::Login, KEY, SCHEMA)
}

fn store(previous: &sdk::state::Snapshot, value: Value) -> Result<()> {
    if !sdk::state::compare_exchange(
        sdk::state::Scope::Login,
        KEY,
        SCHEMA,
        previous.revision,
        value,
        TTL_MS,
    )? {
        return Err(Error::http(409, "登录状态已变化，请重新发起").with_code("account_changed"));
    }
    Ok(())
}

fn clear(previous: &sdk::state::Snapshot, expected_flow: &str) {
    if previous.value.is_null() {
        return;
    }
    if previous.value["flow"].as_str() != Some(expected_flow) {
        return;
    }
    let _ = sdk::state::compare_exchange(
        sdk::state::Scope::Login,
        KEY,
        SCHEMA,
        previous.revision,
        Value::Null,
        1000,
    );
}

pub fn cancel() {
    if let Ok(current) = load() {
        if !current.value.is_null() {
            let _ = sdk::state::compare_exchange(
                sdk::state::Scope::Login,
                KEY,
                SCHEMA,
                current.revision,
                Value::Null,
                1000,
            );
        }
    }
}

pub fn start(params: &Value) -> Result<Value> {
    let payload = &params["payload"];
    if payload
        .get("methodIndex")
        .is_some_and(|index| index.as_u64() != Some(METHOD_INDEX))
    {
        return Err(Error::http(400, "手机号登录方式索引不正确"));
    }
    if payload.get("mode").and_then(Value::as_str) == Some("external") {
        return Err(Error::http(
            400,
            "手机号登录需要使用桌面应用内置窗口完成滑块验证，请改用内置窗口或粘贴凭据",
        ));
    }
    let inputs = &payload["inputs"];
    let name = crate::util::pick_str(inputs, &["name"]);
    let requested_profile = crate::util::pick_str(inputs, &["clientProfile", "profile"]);
    let client_profile = if requested_profile.trim().is_empty() {
        crate::profile::DEFAULT_PROFILE
    } else {
        crate::profile::parse(&requested_profile)?.id
    };

    let flow = format!("phanthy_web_{}", random_hex(16)?);
    let current = load()?;
    if !current.value.is_null() {
        let _ = sdk::state::compare_exchange(
            sdk::state::Scope::Login,
            KEY,
            SCHEMA,
            current.revision,
            Value::Null,
            1000,
        );
    }
    let fresh = load()?;
    store(
        &fresh,
        json!({
            "phase": "pending",
            "created_at": sdk::now(),
            "flow": flow,
            "name": name,
            "clientProfile": client_profile
        }),
    )?;

    let instructions = "请在桌面应用内置窗口完成 Phanthy 手机号登录：输入手机号后点击「发送验证码」，在弹出的腾讯滑块验证中完成滑动，再输入短信验证码登录；成功后会自动添加账号，不会跳转系统浏览器。";
    Ok(json!({
        "flow": flow,
        "url": LOGIN_URL,
        "poll_interval_ms": 0,
        "instructions": instructions,
        "external_browser": false,
        "allowed_hosts": ["phanthy.com", "captcha.qcloud.com"],
        "login_ui": {
            "browserMode": "plugin",
            "manualCallback": false,
            "callbackInput": "url",
            "validatesCallback": true,
            "captureCallback": false,
            "cookieCapture": null,
            "loopbackTargets": []
        }
    }))
}

pub fn is_callback(params: &Value) -> bool {
    let flow = params["flow"]
        .as_str()
        .or_else(|| params["state"].as_str())
        .unwrap_or("");
    if flow.starts_with("phanthy_web_") {
        return true;
    }
    params["code"]
        .as_str()
        .is_some_and(|raw| raw.trim_start().starts_with('{') && raw.contains("\"origin\""))
}

pub fn callback(params: &Value) -> Result<Value> {
    let flow = params["flow"]
        .as_str()
        .or_else(|| params["state"].as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if flow.is_empty() || !flow.starts_with("phanthy_web_") || flow.len() > 128 {
        return Err(Error::http(400, "手机号登录流程无效，请重新发起"));
    }
    let previous = load()?;
    let created = previous.value["created_at"].as_i64().unwrap_or(0);
    let live = previous.compatible
        && previous.value["phase"].as_str() == Some("pending")
        && previous.value["flow"].as_str() == Some(flow.as_str())
        && created > 0
        && sdk::now() - created < TTL_MS;
    if !live {
        return Err(Error::http(409, "手机号登录流程已取消、过期或已处理，请重新发起"));
    }

    let raw = params["code"]
        .as_str()
        .or_else(|| params["callbackUrl"].as_str())
        .unwrap_or("")
        .trim();
    if raw.is_empty() || raw.len() > 512 * 1024 {
        return Err(Error::http(400, "官方登录窗口没有返回有效凭据，请重试"));
    }
    let payload: Value = serde_json::from_str(raw)
        .map_err(|_| Error::http(400, "官方登录窗口返回的凭据格式无效"))?;
    let origin = payload["origin"].as_str().unwrap_or("").trim_end_matches('/');
    if origin != ORIGIN {
        return Err(Error::http(400, "官方登录窗口来源不匹配"));
    }

    let mut cookies = BTreeMap::new();
    let mut session: Option<String> = None;
    if let Some(rows) = payload["cookies"].as_array() {
        for row in rows {
            let name = row["name"].as_str().unwrap_or("");
            let value = row["value"].as_str().unwrap_or("");
            if name != SESSION_COOKIE || value.is_empty() || value.len() > 8192 {
                continue;
            }
            if session.is_some_and(|previous| previous != value) {
                return Err(Error::http(400, "登录窗口出现多个不同的会话，请重试"));
            }
            session = Some(value.to_string());
            cookies.insert(name.to_string(), value.to_string());
        }
    }
    if session.is_none() {
        return Err(Error::http(400, "登录窗口尚未返回有效的 Phanthy 会话，请确认已在窗口内完成手机号登录"));
    }

    let name = previous.value["name"].as_str().unwrap_or("").to_string();
    let client_profile = previous.value["clientProfile"]
        .as_str()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(crate::profile::DEFAULT_PROFILE)
        .to_string();
    let account = complete_with_cookies(&mut cookies, &name, &client_profile)?;
    clear(&previous, &flow);
    Ok(sdk::login::done(account))
}

fn complete_with_cookies(
    cookies: &mut BTreeMap<String, String>,
    name: &str,
    client_profile: &str,
) -> Result<Value> {
    let verifier = random_b64url(32)?;
    let challenge = sha256_b64url(&verifier);
    let state = random_hex(16)?;
    let oauth_code = fetch_oauth_code(cookies, &challenge, &state)?;
    crate::login::account_from_code(&oauth_code, &verifier, name, Some(client_profile))
}

fn fetch_oauth_code(
    cookies: &mut BTreeMap<String, String>,
    challenge: &str,
    state: &str,
) -> Result<String> {
    let mut current = format!(
        "{BASE}/oauth/authorize?code=true&client_id={}&response_type=code&redirect_uri={}&scope={}&code_challenge={}&code_challenge_method=S256&state={}",
        form_encode(CLIENT_ID),
        form_encode(CALLBACK),
        form_encode(SCOPE),
        form_encode(challenge),
        form_encode(state)
    );
    for _ in 0..6 {
        if !current.starts_with(BASE) {
            return Err(Error::http(502, "官网授权发生跨域跳转，已停止跟随"));
        }
        let mut headers = json!({
            "user-agent": WEB_UA,
            "accept": "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
            "accept-language": "zh-CN,zh;q=0.9",
            "referer": LOGIN_URL,
            "accept-encoding": "gzip, deflate"
        });
        let cookie = cookie_header(cookies);
        if !cookie.is_empty() {
            headers["cookie"] = json!(cookie);
        }
        let response = http::open_raw_timeout("GET", &current, headers, None, 30_000)?;
        let status = response.status;
        let headers_value = response.headers.clone();
        let location = response.header_values("location").first().map(|value| value.to_string());
        absorb_cookies(cookies, &response);
        if (300..400).contains(&status) {
            let Some(target) = location else {
                return Err(Error::http(502, "官网授权跳转缺少地址"));
            };
            if let Some(code) = code_in_location(&target) {
                if let Some(returned) = state_in_location(&target) {
                    if returned != state {
                        return Err(Error::http(502, "官网授权 state 不匹配，请重新登录"));
                    }
                }
                return Ok(code);
            }
            let next = resolve_location(&current, &target);
            if next.starts_with(&format!("{BASE}/login")) || next == format!("{BASE}/login") {
                return Err(Error::http(400, "官网登录会话未生效，请重新在登录窗口完成手机号登录"));
            }
            if !next.starts_with(BASE) {
                return Err(Error::http(502, "官网授权发生跨域跳转，已停止跟随"));
            }
            current = next;
            continue;
        }
        let bytes = api::decode(&headers_value, response.bytes(1024 * 1024).unwrap_or_default())?;
        if (200..300).contains(&status) {
            let text = String::from_utf8_lossy(&bytes);
            if let Some(code) = code_in_success_text(&text) {
                return Ok(code);
            }
            return Err(Error::http(502, "官网未自动返回 OAuth 授权码"));
        }
        return Err(Error::http(502, format!("官网 OAuth 授权失败（HTTP {status}）")));
    }
    Err(Error::http(502, "官网授权跳转次数过多"))
}

fn resolve_location(current: &str, location: &str) -> String {
    let target = location.trim();
    if target.starts_with("https://") || target.starts_with("http://") {
        return target.to_string();
    }
    if target.starts_with('/') {
        return format!("{BASE}{target}");
    }
    let base_path = current.split(['?', '#']).next().unwrap_or(current);
    let directory = base_path.rsplit_once('/').map(|(dir, _)| dir).unwrap_or(BASE);
    format!("{directory}/{target}")
}

fn code_in_location(location: &str) -> Option<String> {
    let index = location.find("code=")?;
    let rest = &location[index + 5..];
    let end = rest
        .find(|ch: char| matches!(ch, '&' | '#' | '"' | '\'' | '\\') || ch.is_whitespace())
        .unwrap_or(rest.len());
    let code = percent_decode(&rest[..end]);
    (!code.is_empty() && code.len() <= 4096).then_some(code)
}

fn state_in_location(location: &str) -> Option<String> {
    let index = location.find("state=")?;
    let rest = &location[index + 6..];
    let end = rest
        .find(|ch: char| matches!(ch, '&' | '#' | '"' | '\'' | '\\') || ch.is_whitespace())
        .unwrap_or(rest.len());
    let state = percent_decode(&rest[..end]);
    (!state.is_empty() && state.len() <= 512).then_some(state)
}

fn code_in_success_text(text: &str) -> Option<String> {
    if let Some(index) = text.find("/oauth/code/success?") {
        let slice = &text[index..];
        let end = slice
            .find(|ch: char| matches!(ch, '"' | '\'' | '<' | '>' | '\\') || ch.is_whitespace())
            .unwrap_or(slice.len());
        if let Some(code) = code_in_location(&slice[..end]) {
            return Some(code);
        }
    }
    if let Some(index) = text.find("\"code\":\"") {
        let rest = &text[index + 8..];
        let end = rest.find('"').unwrap_or(rest.len());
        let code = rest[..end].replace("\\/", "/");
        if !code.is_empty() && code.len() <= 4096 && !code.chars().any(char::is_control) {
            return Some(code);
        }
    }
    None
}

fn cookie_header(cookies: &BTreeMap<String, String>) -> String {
    let mut out = String::new();
    for (name, value) in cookies {
        let piece = format!("{name}={value}");
        if !out.is_empty() {
            out.push_str("; ");
        }
        out.push_str(&piece);
        if out.len() > 8192 {
            break;
        }
    }
    out
}

fn absorb_cookies(cookies: &mut BTreeMap<String, String>, response: &http::Response) {
    for header in response.header_values("set-cookie") {
        for piece in split_set_cookie_header(header) {
            let first = piece.split(';').next().unwrap_or("").trim();
            let Some((name, value)) = first.split_once('=') else { continue };
            let name = name.trim();
            let value = value.trim();
            if name.is_empty()
                || name.len() > 128
                || !name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
            {
                continue;
            }
            if value.len() > 8192 || value.bytes().any(|byte| byte.is_ascii_control() || byte == b';') {
                continue;
            }
            if value.is_empty() {
                cookies.remove(name);
            } else {
                cookies.insert(name.to_string(), value.to_string());
            }
        }
    }
}

fn split_set_cookie_header(header: &str) -> Vec<&str> {
    let bytes = header.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0;
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b',' {
            let mut cursor = index + 1;
            while cursor < bytes.len() && bytes[cursor] == b' ' {
                cursor += 1;
            }
            let name_start = cursor;
            while cursor < bytes.len()
                && (bytes[cursor].is_ascii_alphanumeric() || matches!(bytes[cursor], b'_' | b'-' | b'.'))
            {
                cursor += 1;
            }
            if cursor > name_start && cursor < bytes.len() && bytes[cursor] == b'=' {
                parts.push(&header[start..index]);
                start = name_start;
                index = cursor + 1;
                continue;
            }
        }
        index += 1;
    }
    parts.push(&header[start..]);
    parts
}