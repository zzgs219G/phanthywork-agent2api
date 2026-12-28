//! 网页登录：OAuth 2.1 + PKCE，**默认走无头粘贴**（`code=true`）。
//!
//! 不再声明托管回环能力：宿主把插件当"本机应用"时既拿不到地址栏，也拿不到可复制的链接，
//! 在远程/云端网关上必然卡住。粘贴式在所有部署形态下都成立。

use agent2api_wasm_sdk::{self as sdk, http, json, Error, Result, Value};
use sha2::{Digest, Sha256};

use crate::account;
use crate::api::{self, BASE, CALLBACK, CLIENT_ID, SCOPE};
use crate::device;
use crate::util::{b64url, form_encode, percent_decode, pick_num, pick_str};

const KEY: &str = "phanthy.oauth";
const SCHEMA: u32 = 1;
const TTL_MS: i64 = 10 * 60 * 1000;

fn snapshot() -> Result<sdk::state::Snapshot> {
    sdk::state::get(sdk::state::Scope::Login, KEY, SCHEMA)
}

fn active(snapshot: &sdk::state::Snapshot) -> bool {
    let created = snapshot.value["created_at"].as_i64().unwrap_or(0);
    snapshot.compatible
        && created > 0
        && sdk::now() - created < TTL_MS
        && snapshot.value["phase"].as_str() == Some("pending")
}

fn store(snapshot: &sdk::state::Snapshot, value: Value) -> Result<()> {
    if !sdk::state::compare_exchange(
        sdk::state::Scope::Login,
        KEY,
        SCHEMA,
        snapshot.revision,
        value,
        TTL_MS,
    )? {
        return Err(Error::http(409, "登录状态已变化，请重新发起").with_code("account_changed"));
    }
    Ok(())
}

/// 宿主不同版本把登录流程号放在不同位置：顶层、payload、login 里都翻一遍。
pub fn flow_of(params: &Value) -> String {
    for node in [
        &params["flow"],
        &params["flowId"],
        &params["flow_id"],
        &params["loginFlow"],
        &params["payload"]["flow"],
        &params["payload"]["flowId"],
        &params["payload"]["loginFlow"],
        &params["login"]["flow"],
        &params["payload"]["login"]["flow"],
    ] {
        if let Some(text) = node.as_str() {
            let text = text.trim();
            if !text.is_empty() && text.len() <= 256 {
                return text.to_string();
            }
        }
    }
    crate::util::random_hex(16).unwrap_or_else(|_| "login".into())
}

pub fn start(params: &Value) -> Result<Value> {
    match params["payload"]["methodIndex"].as_u64() {
        Some(1) => return crate::webview::start(params),
        Some(0) | None => {}
        Some(_) => return Err(Error::http(400, "Phanthy 网页登录方式索引不正确")),
    }
    let flow = flow_of(params);
    let inputs = &params["payload"]["inputs"];
    let name = pick_str(inputs, &["name"]);
    let requested_profile = pick_str(inputs, &["clientProfile", "profile"]);
    let client_profile = if requested_profile.trim().is_empty() {
        crate::profile::DEFAULT_PROFILE
    } else {
        crate::profile::parse(&requested_profile)?.id
    };
    let verifier = crate::util::random_b64url(32)?;
    let challenge = b64url(&Sha256::digest(verifier.as_bytes()));
    // 宿主用 state == flow 判断回调属于哪一轮；这里必须复用 flow，不能另生成随机值。
    let state = flow.clone();
    let current = snapshot()?;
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
    let fresh = snapshot()?;
    store(
        &fresh,
        json!({
            "phase": "pending",
            "created_at": sdk::now(),
            "flow": flow,
            "state": state,
            "verifier": verifier,
            "redirect_uri": CALLBACK,
            "name": name,
            "clientProfile": client_profile
        }),
    )?;
    let url = format!(
        "{BASE}/oauth/authorize?code=true&client_id={}&response_type=code&redirect_uri={}&scope={}&code_challenge={}&code_challenge_method=S256&state={}",
        form_encode(CLIENT_ID),
        form_encode(CALLBACK),
        form_encode(SCOPE),
        form_encode(&challenge),
        form_encode(&state)
    );
    Ok(json!({
        "flow": flow,
        "url": url,
        "poll_interval_ms": 0,
        "instructions": concat!("插件 v", env!("CARGO_PKG_VERSION"), " · 登录完成后，复制浏览器地址栏里以 https://code.phanthy.com/oauth/code/success?code= 开头的整条网址粘贴回来（页面上的 code#state 不要只复制半段）。"),
        "external_browser": false,
        "allowed_hosts": [],
        "login_ui": {
            "browserMode": "choice",
            "manualCallback": true,
            "callbackInput": "url",
            "validatesCallback": true,
            "captureCallback": false,
            "cookieCapture": null,
            "loopbackTargets": []
        }
    }))
}

pub fn poll(params: &Value) -> Result<Value> {
    let _ = params;
    Ok(sdk::login::pending(None))
}

pub fn cancel() -> Result<Value> {
    crate::webview::cancel();
    let snapshot = snapshot()?;
    if !snapshot.value.is_null() {
        let _ = sdk::state::compare_exchange(
            sdk::state::Scope::Login,
            KEY,
            SCHEMA,
            snapshot.revision,
            Value::Null,
            1000,
        );
    }
    Ok(json!({ "state": "cancelled" }))
}

/// 登录回调与账号表单共用的入口。
pub fn callback(params: &Value) -> Result<Value> {
    if crate::webview::is_callback(params) {
        return crate::webview::callback(params);
    }
    let raw = pick_str(params, &["code", "url", "input", "callback", "value"]);
    let raw = if raw.is_empty() {
        pick_str(&params["payload"]["inputs"], &["code", "url", "credentialText"])
    } else {
        raw
    };
    let code = code_from_input(&raw)
        .ok_or_else(|| Error::http(400, "没有识别到授权码，请粘贴完成页地址或页面上的登录代码"))?;
    let explicit = pick_str(params, &["state"]);
    let state = if explicit.is_empty() {
        state_from_input(&raw)
    } else {
        Some(explicit)
    };
    let requested_profile = pick_str(&params["payload"]["inputs"], &["clientProfile", "profile"]);
    finish_with_code_profile(
        &code,
        state.as_deref(),
        "",
        (!requested_profile.trim().is_empty()).then_some(requested_profile.as_str()),
    )
}

pub fn submit(params: &Value) -> Result<Value> {
    callback(params)
}

/// 用当前流程里的 verifier 换账号，成功后清状态。授权码来自更早的页面时给出明确提示。
pub fn finish_with_code_profile(
    code: &str,
    state: Option<&str>,
    name: &str,
    profile_override: Option<&str>,
) -> Result<Value> {
    let snapshot = snapshot()?;
    if !active(&snapshot) {
        return Err(Error::http(400, "没有进行中的网页登录：请先点「网页登录」打开授权页，再回来粘贴完成页地址"));
    }
    let expected = snapshot.value["state"].as_str().unwrap_or("");
    let _ = (expected, state); // 宿主比较 state==flow 后才把回调送到这里；这里不再二次拦截
    let verifier = snapshot.value["verifier"].as_str().unwrap_or("").to_string();
    let flow_name = snapshot.value["name"].as_str().unwrap_or("").to_string();
    let snapshot_profile = snapshot.value["clientProfile"].as_str().unwrap_or("");
    let client_profile = profile_override
        .filter(|text| !text.trim().is_empty())
        .or_else(|| (!snapshot_profile.trim().is_empty()).then_some(snapshot_profile))
        .unwrap_or(crate::profile::DEFAULT_PROFILE);
    let label = if !name.trim().is_empty() {
        name.trim().to_string()
    } else {
        flow_name
    };
    let result = account_from_code(code, &verifier, &label, Some(client_profile))?;
    let _ = sdk::state::compare_exchange(
        sdk::state::Scope::Login,
        KEY,
        SCHEMA,
        snapshot.revision,
        Value::Null,
        1000,
    );
    Ok(sdk::login::done(result))
}

/// 使用授权码 + PKCE verifier 换票并返回标准化的账号对象（不包 `login.done`）。
/// 网页粘贴登录与手机号验证码登录共用，调用方负责保存/结束各自流程状态。
pub fn account_from_code(
    code: &str,
    verifier: &str,
    name: &str,
    profile_override: Option<&str>,
) -> Result<Value> {
    let client_profile = profile_override
        .filter(|text| !text.trim().is_empty())
        .unwrap_or(crate::profile::DEFAULT_PROFILE);
    let client_profile = crate::profile::parse(client_profile)?.id;
    let device = {
        let mut device = json!({});
        device::ensure_device_with_profile(&mut device, Some(client_profile))?;
        device::ensure_keys(&mut device)?;
        device
    };
    let mut secret = exchange_code(code, verifier, &device)?;
    secret["baseUrl"] = json!(BASE);
    if let Ok(profile) = api::profile(&secret, secret["accessToken"].as_str().unwrap_or("")) {
        account::apply_profile(&mut secret, &profile);
    }
    let mut public = account::view(&secret);
    if !name.trim().is_empty() {
        public["name"] = json!(name.trim());
    }
    Ok(json!({
        "identity": account::identity(&secret)?,
        "public": public,
        "secret": secret,
        "desktop": false
    }))
}

fn exchange_code(code: &str, verifier: &str, device: &Value) -> Result<Value> {
    let body = format!(
        "grant_type=authorization_code&code={}&redirect_uri={}&client_id={}&code_verifier={}&scope={}",
        form_encode(code),
        form_encode(CALLBACK),
        form_encode(CLIENT_ID),
        form_encode(verifier),
        form_encode(SCOPE)
    );
    let response = http::open_raw_timeout(
        "POST",
        &format!("{BASE}/oauth/token"),
        device::data_headers(device, None, Some("application/x-www-form-urlencoded")),
        Some(body.as_bytes()),
        30_000,
    )?;
    let status = response.status;
    let headers = response.headers.clone();
    let bytes = api::decode(&headers, response.bytes(1024 * 1024).unwrap_or_default())?;
    let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    if !(200..300).contains(&status) {
        let message = api::error_text(&value);
        let hint = if message.contains("invalid_grant") {
            "；授权码已失效或与本次登录不匹配，请重新打开授权页再试"
        } else {
            ""
        };
        return Err(Error::http(status, format!("{message}{hint}")));
    }
    let access = pick_str(&value, &["access_token", "accessToken"]);
    let refresh = pick_str(&value, &["refresh_token", "refreshToken"]);
    if access.is_empty() || refresh.is_empty() {
        return Err(Error::http(502, "换票响应缺少 access_token 或 refresh_token"));
    }
    let ttl = pick_num(&value, &["expires_in", "expiresIn"]).unwrap_or(1800.0) as i64;
    Ok(json!({
        "accessToken": access,
        "refreshToken": refresh,
        "expiresAt": sdk::now() + ttl.max(60) * 1000,
        "device": device
    }))
}

/// 从粘贴内容里提取 state：URL 的 `state=` 或 `code#state` 的后半段。
pub fn state_from_input(raw: &str) -> Option<String> {
    let text = raw.trim();
    if let Some((_, state)) = text.split_once('#') {
        let state = state.trim();
        if !state.is_empty() {
            return Some(state.to_string());
        }
    }
    if text.starts_with("http") {
        if let Some(index) = text.find("state=") {
            let rest = &text[index + 6..];
            let end = rest.find(['&', '#']).unwrap_or(rest.len());
            let state = percent_decode(&rest[..end]);
            if !state.is_empty() {
                return Some(state);
            }
        }
    }
    None
}

/// 从粘贴内容里提取授权码：完整回跳地址、`code#state`、裸 code、base64 封装码都认。
pub fn code_from_input(raw: &str) -> Option<String> {
    let text = raw.trim();
    if text.is_empty() {
        return None;
    }
    if text.starts_with('{') {
        if let Ok(value) = serde_json::from_str::<Value>(text) {
            for key in ["code", "authorization_code"] {
                if let Some(code) = value[key].as_str().filter(|code| !code.is_empty()) {
                    return Some(code.to_string());
                }
            }
        }
        return None;
    }
    if text.starts_with("http") {
        if let Some(index) = text.find("code=") {
            let rest = &text[index + 5..];
            let end = rest.find(['&', '#']).unwrap_or(rest.len());
            let code = percent_decode(&rest[..end]);
            if !code.is_empty() {
                return Some(code);
            }
        }
        return None;
    }
    if let Some((code, _state)) = text.split_once('#') {
        let code = code.trim();
        if !code.is_empty() {
            return Some(code.to_string());
        }
    }
    if let Some(index) = text.find("code=") {
        let rest = &text[index + 5..];
        let end = rest.find('&').unwrap_or(rest.len());
        let code = percent_decode(&rest[..end]);
        if !code.is_empty() {
            return Some(code);
        }
    }
    // base64url 封装码：解出来可能是 JSON 或 code#state。
    if text.len() >= 24 && text.len() <= 16 * 1024 && !text.contains('=') {
        use base64::Engine;
        if let Ok(bytes) = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(text) {
            if let Ok(decoded) = String::from_utf8(bytes) {
                let decoded = decoded.trim().to_string();
                if decoded != text {
                    if let Some(code) = code_from_input(&decoded) {
                        return Some(code);
                    }
                }
            }
        }
    }
    if text.len() >= 8 && text.len() <= 4096 && !text.contains(char::is_whitespace) {
        return Some(text.to_string());
    }
    None
}