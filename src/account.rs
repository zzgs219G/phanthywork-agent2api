//! 账号：登录入账、凭证续期、对外视图。

use agent2api_wasm_sdk::state::{self as state, Scope};
use agent2api_wasm_sdk::{self as sdk, http, json, Error, Result, Value};

use crate::api::{self, BASE, CLIENT_ID, SCOPE};
use crate::device;
use crate::util::{form_encode, pick_num, pick_str, tail};

pub const REFRESH_LEAD_MS: i64 = 60_000;
/// 一次性刷新凭据的预约键：续期成功保存前不重用同一 refresh_token。
const REFRESH_GUARD_KEY: &str = "credential-refresh";

pub fn view(secret: &Value) -> Value {
    let name = pick_str(secret, &["displayName", "email", "name"]);
    let name = if name.is_empty() {
        format!("Phanthy {}", tail(secret["accountId"].as_str().unwrap_or(""), 6))
    } else {
        name
    };
    json!({
        "name": name,
        "tokenTail": tail(secret["refreshToken"].as_str().unwrap_or(""), 6),
        "hasSession": true,
        "longLived": true,
        "canRefresh": true
    })
}

pub fn identity(secret: &Value) -> Result<String> {
    if let Some(id) = secret["accountId"].as_str().filter(|text| !text.is_empty()) {
        return Ok(format!("phanthy-{id}"));
    }
    // 档案接口还没回来时，用 refresh_token 派生稳定标识，避免同一账号重复入账。
    let refresh = secret["refreshToken"].as_str().unwrap_or("");
    if refresh.is_empty() {
        return Err(Error::http(401, "账号缺少标识，请重新登录").with_code("login_required"));
    }
    Ok(format!("phanthy-{}", &crate::util::sha256_b64url(refresh)[..12]))
}

pub fn methods(locale: &str) -> Value {
    let (login_label, login_hint, token_label, token_placeholder, token_hint) = match locale {
        "en" => (
            "Sign in with browser",
            "Open the official page, finish sign-in, then paste the code it shows (or the full callback URL) back here.",
            "Paste refresh_token / credentials.json",
            "refreshToken or the whole credentials.json content",
            "Works on headless or remote gateways: no local callback is required.",
        ),
        "zh-Hant" => (
            "網頁登入",
            "開啟官方授權頁，完成登入後把頁面上的授權碼（或整條回跳網址）貼回來。",
            "貼上 refresh_token / credentials.json",
            "可直接貼 refreshToken，或整個 credentials.json 檔案內容",
            "適合雲端或遠端閘道：不需要本機回呼。",
        ),
        _ => (
            "网页登录",
            "打开官方授权页完成登录，登录后复制浏览器地址栏里以 code.phanthy.com/oauth/code/success?code= 开头的整条网址粘贴回来（只贴页面上的 code#state 会被网关判为不属于当前流程）。",
            "粘贴 refresh_token / credentials.json",
            "可直接粘贴 refreshToken，或整个 credentials.json 文件内容",
            "适合云端或远程网关：不依赖宿主浏览器通道。",
        ),
    };
    let (phone_label, phone_hint) = match locale {
        "en" => (
            "Sign in with phone",
            "Opens the official Phanthy login page in the desktop app built-in window (not your external browser). Enter your phone number, complete the Tencent slider captcha and SMS code there to add the account automatically.",
        ),
        "zh-Hant" => (
            "手機驗證碼登入",
            "點擊後會在桌面應用內建視窗開啟 Phanthy 官方登入頁（不跳系統瀏覽器），在視窗內完成手機號、騰訊滑塊與簡訊驗證碼後自動新增帳號。",
        ),
        _ => (
            "手机号验证码登录",
            "点击后在桌面应用内置窗口打开 Phanthy 官方登录页（不跳系统浏览器），在窗口内输入手机号，弹出腾讯滑块完成滑动，再输入短信验证码即可自动添加账号。",
        ),
    };
    json!({ "methods": [
        {
            "methodIndex": 0, "type": "oauth", "label": login_label,
            "prompts": [
                { "key": "name", "type": "text", "label": "备注名", "optional": true },
                crate::profile::select_prompt(locale)
            ],
            "browserMode": "choice", "manualCallback": true,
            "callbackInput": "url", "validatesCallback": true,
            "captureCallback": false, "loopbackTargets": [],
            "instructions": login_hint
        },
        {
            "methodIndex": 1, "type": "oauth", "label": phone_label,
            "prompts": [
                { "key": "name", "type": "text", "label": "备注名", "optional": true },
                crate::profile::select_prompt(locale)
            ],
            "browserMode": "plugin", "embeddedOnly": true, "desktopOnly": true,
            "manualCallback": false, "callbackInput": "url", "validatesCallback": true,
            "captureCallback": false,
            "instructions": phone_hint
        },
        {
            "methodIndex": 2, "type": "api", "label": token_label,
            "prompts": [
                { "key": "refreshToken", "type": "text", "label": token_placeholder, "optional": false },
                crate::profile::select_prompt(locale)
            ],
            "instructions": token_hint
        }
    ]})
}

/// 账号表单：接受 refresh_token、credentials.json 全文，或刚拿到的授权码。
pub fn normalize(params: &Value) -> Result<Value> {
    let source = &params["source"];
    let form = if source["payload"]["inputs"].is_object() {
        source["payload"]["inputs"].clone()
    } else {
        source["payload"].clone()
    };
    let raw = match source["kind"].as_str() {
        Some("manual") => pick_str(&form, &["credentialText", "refreshToken", "refresh_token", "token", "credentialJson"]),
        Some("file_text") => source["content"].as_str().unwrap_or("").trim().to_string(),
        _ => String::new(),
    };
    if raw.is_empty() {
        return Err(Error::http(400, "请粘贴 refresh_token、credentials.json 或授权码"));
    }
    let name = pick_str(params, &["name"]);
    let client_profile = pick_str(&form, &["clientProfile", "profile"]);
    // 形如授权码/回跳地址时交给登录流程（它持有 PKCE verifier）。
    if raw.contains("code=") || raw.contains('#') || raw.starts_with("http") {
        if let Some(code) = crate::login::code_from_input(&raw) {
            return crate::login::finish_with_code_profile(
                &code,
                crate::login::state_from_input(&raw).as_deref(),
                &name,
                (!client_profile.trim().is_empty()).then_some(client_profile.as_str()),
            );
        }
    }
    let refresh = extract_refresh(&raw)?;
    if refresh.len() < 16 || refresh.len() > 8192 {
        return Err(Error::http(400, "refresh_token 长度异常，请确认复制完整"));
    }
    // 裸串也可能正好是授权码：刷新失败时再按授权码试一次。
    let profile_choice = if client_profile.is_empty() { None } else { Some(client_profile.as_str()) };
    match exchange_refresh(&refresh, &name, BASE, None, profile_choice) {
        Ok(account) => Ok(account),
        Err(error) => {
            if let Some(code) = crate::login::code_from_input(&raw) {
                if let Ok(value) = crate::login::finish_with_code_profile(
                    &code,
                    crate::login::state_from_input(&raw).as_deref(),
                    &name,
                    profile_choice,
                ) {
                    return Ok(value);
                }
            }
            Err(error)
        }
    }
}

/// 递归找出 refresh_token，兼容 snake_case / camelCase / 嵌套 JSON。
fn extract_refresh(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if !trimmed.starts_with('{') && !trimmed.starts_with('[') {
        return Ok(trimmed.to_string());
    }
    let value: Value = serde_json::from_str(trimmed)
        .map_err(|_| Error::http(400, "这段内容既不是 refresh_token，也不是有效 JSON"))?;
    find_refresh(&value, 0).ok_or_else(|| Error::http(400, "JSON 里没有 refresh_token"))
}

fn find_refresh(value: &Value, depth: usize) -> Option<String> {
    if depth > 5 {
        return None;
    }
    for key in ["refresh_token", "refreshToken"] {
        if let Some(text) = value[key].as_str().filter(|text| !text.is_empty()) {
            return Some(text.to_string());
        }
    }
    if let Some(object) = value.as_object() {
        for (_, nested) in object {
            if nested.is_object() || nested.is_array() {
                if let Some(found) = find_refresh(nested, depth + 1) {
                    return Some(found);
                }
            }
        }
    }
    None
}

pub fn exchange_refresh(
    refresh: &str,
    name: &str,
    base: &str,
    device: Option<&Value>,
    client_profile: Option<&str>,
) -> Result<Value> {
    let mut device = match device {
        Some(device) if device.is_object() => device.clone(),
        _ => json!({}),
    };
    device::ensure_device_with_profile(&mut device, client_profile)?;
    device::ensure_keys(&mut device)?;
    let body = format!(
        "grant_type=refresh_token&refresh_token={}&client_id={}&scope={}",
        form_encode(refresh),
        form_encode(CLIENT_ID),
        form_encode(SCOPE)
    );
    let response = http::open_raw_timeout(
        "POST",
        &format!("{base}/oauth/token"),
        device::data_headers(&device, None, Some("application/x-www-form-urlencoded")),
        Some(body.as_bytes()),
        30_000,
    )?;
    let status = response.status;
    let headers = response.headers.clone();
    let bytes = api::decode(&headers, response.bytes(1024 * 1024).unwrap_or_default())?;
    let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    if !(200..300).contains(&status) {
        let error = api::redacted(api::http_error(status, &value), &json!({ "refreshToken": refresh }));
        // 上游明确判定刷新凭据失效：映射成网关认识的「需要重新登录」码，
        // 避免后台把死票当成可重试的普通失败每轮重刷。
        if is_refresh_token_rejected(status, &error) {
            return Err(Error::http(401, "Phanthy 刷新凭据已失效，请重新登录该账号")
                .with_code("refresh_token_expired"));
        }
        return Err(error);
    }
    let access = pick_str(&value, &["access_token", "accessToken"]);
    if access.is_empty() {
        return Err(Error::http(502, "换票响应缺少 access_token"));
    }
    let next_refresh = pick_str(&value, &["refresh_token", "refreshToken"]);
    let ttl = pick_num(&value, &["expires_in", "expiresIn"]).unwrap_or(1800.0) as i64;
    let mut secret = json!({
        "accessToken": access,
        "refreshToken": if next_refresh.is_empty() { refresh.to_string() } else { next_refresh },
        "expiresAt": sdk::now() + ttl.max(60) * 1000,
        "baseUrl": base,
        "device": device
    });
    if let Ok(profile) = api::profile(&secret, secret["accessToken"].as_str().unwrap_or("")) {
        apply_profile(&mut secret, &profile);
    }
    let mut public = view(&secret);
    let explicit = name.trim();
    if !explicit.is_empty() {
        public["name"] = json!(explicit);
    }
    Ok(json!({
        "identity": identity(&secret)?,
        "public": public,
        "secret": secret,
        "desktop": false
    }))
}

/// 上游是否明确拒绝了这个 refresh_token（OAuth 的 invalid_grant）。
/// 只有明确的凭据失效才算「已确认死亡」；网络错误 / 5xx / 429 都不算。
fn is_refresh_token_rejected(status: u16, error: &Error) -> bool {
    if status != 400 && status != 401 {
        return false;
    }
    let code = error.code.as_deref().unwrap_or("");
    if matches!(code, "invalid_grant" | "invalid_refresh_token" | "refresh_token_invalidated" | "refresh_token_reused") {
        return true;
    }
    let text = error.message.to_ascii_lowercase();
    text.contains("invalid_grant") || text.contains("refresh token is invalid") || text.contains("refresh token is expired")
}

/// 清掉预约记录：仅在上游明确判定凭据失效时调用（票已死，不必再保留「未确认」）。
fn clear_refresh_guard() -> Result<()> {
    let snapshot = state::get(Scope::Account, REFRESH_GUARD_KEY, 1)?;
    if snapshot.value.is_null() {
        return Ok(());
    }
    state::compare_exchange(Scope::Account, REFRESH_GUARD_KEY, 1, snapshot.revision, Value::Null, 0)?;
    Ok(())
}

pub fn apply_profile(secret: &mut Value, profile: &Value) {
    let account = &profile["account"];
    let id = pick_str(account, &["uuid", "id"]);
    if !id.is_empty() {
        secret["accountId"] = json!(id);
    }
    let email = pick_str(account, &["email"]);
    if !email.is_empty() {
        secret["email"] = json!(email);
    }
    let display = pick_str(account, &["name", "display_name", "displayName"]);
    if !display.is_empty() {
        secret["displayName"] = json!(display);
    }
    let org = pick_str(&profile["organization"], &["name"]);
    if !org.is_empty() {
        secret["orgName"] = json!(org);
    }
}

/// 取可用 access_token；过期或 force 时用 refresh_token 续期并 CAS 写回。
pub fn ensure(force: bool) -> Result<String> {
    let record = sdk::account()?;
    let secret = record["secret"].clone();
    if !force && usable(&secret) {
        return Ok(secret["accessToken"].as_str().unwrap_or("").to_string());
    }
    let _lock = sdk::AccountLock::acquire()?;
    let record = sdk::account()?;
    let secret = record["secret"].clone();
    if !force && usable(&secret) {
        return Ok(secret["accessToken"].as_str().unwrap_or("").to_string());
    }
    let refresh = secret["refreshToken"]
        .as_str()
        .filter(|text| !text.is_empty())
        .ok_or_else(|| Error::http(401, "账号缺少 refresh_token，请重新登录").with_code("login_required"))?
        .to_string();
    // 续期预约：发请求前登记旧票的 stamp。成功保存新 secret 后才 complete()；
    // 网络超时 / 断连 / 5xx 等「不知道上游有没有处理」的失败保留预约，下次直接
    // 报 refresh_result_unconfirmed，不再拿可能已被轮换作废的旧票反复换。
    let reservation = sdk::refresh_guard::Reservation::acquire(REFRESH_GUARD_KEY, &refresh)?;
    let mut fresh = match exchange_refresh(&refresh, "", &api::base(&secret), secret["device"].as_object().map(|_| &secret["device"]), None) {
        Ok(fresh) => fresh,
        Err(error) => {
            if error.code.as_deref() == Some("refresh_token_expired") {
                // 上游明确说票已失效：清掉预约，让错误归类为需要重新登录。
                let _ = clear_refresh_guard();
            }
            return Err(error);
        }
    };
    let mut next = fresh["secret"].clone();
    // 保留原设备档案，避免续期后指纹漂移。
    if secret["device"].is_object() && next["device"].as_object().map(|object| object.is_empty()).unwrap_or(true) {
        next["device"] = secret["device"].clone();
    }
    for key in ["baseUrl", "accountId", "email", "displayName", "orgName"] {
        if next[key].is_null() {
            if let Some(value) = secret.get(key).filter(|value| !value.is_null()) {
                next[key] = value.clone();
            }
        }
    }
    let updated = sdk::host(
        "account.update",
        json!({ "expect": secret, "secret": next.clone(), "public": view(&next) }),
    )?;
    if updated["updated"] != true {
        return Err(Error::http(409, "账号在续期期间已变化，请重试").with_code("account_changed"));
    }
    // 新 secret 已落库，此时才算「续期结果已确认」，释放预约。
    reservation.complete()?;
    fresh = next;
    Ok(fresh["accessToken"].as_str().unwrap_or("").to_string())
}

fn usable(secret: &Value) -> bool {
    let token = secret["accessToken"].as_str().unwrap_or("");
    let expires = secret["expiresAt"].as_i64().unwrap_or(0);
    !token.is_empty() && expires - sdk::now() > REFRESH_LEAD_MS
}

pub fn expiring(params: &Value) -> bool {
    let Ok(record) = sdk::account() else { return false };
    let expires = record["secret"]["expiresAt"].as_i64().unwrap_or(0);
    let lead = sdk::expiring_lead(params, REFRESH_LEAD_MS);
    if expires <= 0 || expires - sdk::now() > lead {
        return false;
    }
    // 上次续期结果未确认的账号不再进入自动刷新，避免每轮拿旧票重刷。
    let refresh = record["secret"]["refreshToken"].as_str().unwrap_or("");
    matches!(sdk::refresh_guard::available(REFRESH_GUARD_KEY, refresh), Ok(true))
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_grant_maps_to_refresh_token_expired() {
        let err = Error::http(400, "Phanthy 上游错误（HTTP 400）：Refresh token is invalid or expired.")
            .with_code("invalid_grant");
        assert!(is_refresh_token_rejected(400, &err));
        assert!(is_refresh_token_rejected(401, &Error::new("invalid_grant")));
    }

    #[test]
    fn network_and_server_errors_are_not_token_rejection() {
        assert!(!is_refresh_token_rejected(500, &Error::http(500, "invalid_grant")));
        assert!(!is_refresh_token_rejected(429, &Error::http(429, "invalid_grant")));
        let timeout = Error::new("error sending request for url (https://code.phanthy.com/oauth/token)");
        assert!(!is_refresh_token_rejected(0, &timeout));
    }
}
