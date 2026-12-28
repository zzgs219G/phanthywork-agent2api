//! PhanthyWork provider plugin for Agent2API.
//!
//! 与参考实现的取舍：
//! - 身份对齐 PhanthyWork 桌面端 2.56.2 + `phanthy-codeo` 0.2.22 内核，支持
//!   `windows-x64` / `macos-arm64`（默认） / `macos-x64` 三套可选客户端画像；
//! - 登录默认无头粘贴（`code=true`），不依赖宿主把插件当本机应用；
//! - 设备注册与换票放在账号锁里，并发对话不重复注册；
//! - 已有账号可按同一 installationId 重新注册切换画像，失败保留原设备快照；
//! - 409 保留原状态码与独立错误码，不在对话时才"假装 403"。

mod account;
mod api;
mod chat;
mod catalog;
mod checkin;
mod companion;
mod device;
mod login;
mod official;
mod profile;
mod sanitize;
mod usage;
mod util;
mod webview;

use agent2api_wasm_sdk::{self as sdk, json, Result, Value};

const PROVIDER: &str = "phanthy";

fn metadata() -> Value {
    let meta = json!({
        "id": PROVIDER,
        "label": "PhanthyWork",
        "order": 30,
        "capabilities": {
            "chat": true, "stateful": false, "refresh": true, "model_refresh": true,
            "usage": true, "checkin": true, "claims": false, "web_login": true,
            "sse_model_rewrite": false, "sse_strip_newline_chunks": false,
            "anonymous_default_session": false, "system_proxy_when_unset": false,
            "refresh_uses_account": true, "supports_default_model": false,
            "env_credentials": false
        },
        "login_methods": [{
            "kind": "browser",
            "button": "Phanthy 网页登录",
            "hint": "打开 code.phanthy.com 授权页，完成后把页面上的登录代码（或整条地址）粘贴回来。无需本机回调，云端网关同样可用。"
        }, {
            "kind": "sms",
            "label": "手机号验证码登录（内置窗口）",
            "hint": "桌面端在应用内置窗口打开官方登录页，完成手机号、腾讯滑块与短信验证码后自动添加账号；不跳系统浏览器。"
        }, {
            "kind": "token",
            "label": "粘贴 refresh_token / credentials.json",
            "placeholder": "refresh_token，或整个 credentials.json 内容",
            "extra_fields": []
        }],
        "account_features": { "identifier": ["id"], "long_lived": true, "usage": true, "credit_detail": true, "credit_expiry": true },
        "checkin": {
            "daily": true,
            "modes": ["checkin"],
            "description": "每日登录积分：先查账单确认今天是否已领，再以 daily:<installationId>:<serverDate> 幂等领取，并用前后账单差核对是否真正到账"
        },
        "default_models": []
    });
    sdk::error_rules::attach(
        meta,
        vec![sdk::error_rules::class("rate_limit", &[429], &["rate_limited"])],
        vec![],
    )
}

fn handle(method: &str, params: Value) -> Result<Value> {
    match method {
        "init" => Ok(json!([metadata()])),
        "ping" => Ok(json!(true)),
        "provider.info" => Ok(metadata()),
        "admin.action" if params["action"] == "auth.methods" => Ok(account::methods(
            params["payload"]["locale"].as_str().unwrap_or("zh-CN"),
        )),
        "admin.action" if params["action"] == "quota.sources" => Ok(json!([])),
        "admin.action"
            if params["action"] == "profile.list" || params["action"] == "clientProfile.list" =>
        {
            Ok(json!({
                "default": profile::DEFAULT_PROFILE,
                "profiles": profile::PROFILES.iter().map(|item| profile::summary(item.id)).collect::<Vec<_>>()
            }))
        }
        "admin.action"
            if params["action"] == "profile.switch"
                || params["action"] == "clientProfile.switch"
                || params["action"] == "account.profile.switch" =>
        {
            let requested = params["payload"]["clientProfile"]
                .as_str()
                .or_else(|| params["payload"]["profile"].as_str())
                .or_else(|| params["payload"].as_str())
                .unwrap_or("");
            api::switch_profile(requested)
        }
        "account.normalize" => account::normalize(&params),
        "account.view" => Ok(account::view(&params["secret"])),
        "account.identity" => Ok(json!(account::identity(&params["secret"])?)),
        "token.ensure" => Ok(json!(account::ensure(false)?)),
        "token.refresh" => Ok(json!(account::ensure(true)?)),
        "token.expiring" => Ok(json!(account::expiring(&params))),
        "models.list" => catalog::list(),
        "models.refresh" => catalog::refresh(),
        "usage.query" => usage::query(),
        "checkin" | "checkin.claim" => checkin::claim(),
        "checkin.info" | "checkin.status" => checkin::info(),
        "tasks.list" => Ok(json!([{
            "id": "daily-sign",
            "title": "每日签到",
            "category": "daily-sign",
            "description": "领取 code.phanthy.com 每日登录积分"
        }])),
        "tasks.categories" => Ok(json!({ "daily-sign": "checkin" })),
        "tasks.run" => checkin::claim(),
        "conversation" => {
            chat::conversation(&params)?;
            Ok(Value::Null)
        }
        "classify" => Ok(classify(
            params["status"].as_u64().unwrap_or(0) as u16,
            &params["body"],
        )),
        "is_error_response" => Ok(json!(params["status"].as_u64().unwrap_or(0) >= 400)),
        "error.policy" => Ok(json!({ "stop": false })),
        "retry.decision" => Ok(json!({ "action": "default" })),
        "retry_advice" => Ok(Value::Null),
        "cooldown_models" => Ok(json!({ "models": [] })),
        "reasoning_patch" => Ok(json!({
            "action": "skip",
            "reason": "保留 Phanthy 上游自带 thinking 配置与历史思考块"
        })),
        "images.capabilities" => Ok(json!({ "generation": false, "editing": false })),
        "login.start" => login::start(&params),
        "login.poll" => login::poll(&params),
        "login.callback" => login::callback(&params),
        "login.submit" => login::submit(&params),
        "login.cancel" => login::cancel(),
        _ => Err(sdk::Error::http(404, format!("未知方法：{method}")).with_code("method_not_found")),
    }
}

fn classify(status: u16, body: &Value) -> Value {
    let text = api::error_text(body).to_ascii_lowercase();
    let code = api::error_code(body).to_ascii_lowercase();
    let blocked = ["content_filter", "content_blocked", "content_policy_refused"]
        .iter()
        .any(|pattern| code.contains(pattern) || text.contains(pattern));
    let quota = status == 402
        || status == 429
        || [
            "insufficient",
            "quota",
            "rate limit",
            "usage limit",
            "window_limit",
            "upgrade_required",
            "premium_credits",
        ]
        .iter()
        .any(|pattern| text.contains(pattern) || code.contains(pattern));
    let (kind, mapped) = if blocked {
        ("content_blocked", 400)
    } else if quota {
        ("quota_limited", 429)
    } else if status == 401 || text.contains("invalid_token") || text.contains("unauthorized") {
        ("token_expired", 401)
    } else {
        (
            "fatal",
            match status {
                400 | 403 | 404 | 413 | 422 | 503 => status,
                _ => 502,
            },
        )
    };
    let mut class = json!({
        "kind": kind,
        "message": api::error_text(body)
    });
    if kind != "token_expired" {
        class["status"] = json!(mapped);
        class["upstream_code"] = match api::error_code(body).trim().parse::<i64>() {
            Ok(code) => json!(code),
            Err(_) => Value::Null,
        };
    }
    if kind == "quota_limited" {
        class["reset_at"] = Value::Null;
    }
    class
}

sdk::export_provider!(handle);