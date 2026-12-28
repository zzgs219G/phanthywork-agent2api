//! 对话：按 PhanthyWork 新版内核 `phanthy-codeo 0.2.22` 画像请求 `/v1/messages`，
//! 解析上游 SSE 改写为 OpenAI Chat 分片，并在结束后补发桌面伴随上报。

use agent2api_wasm_sdk::{self as sdk, http, json, Result, Value};
use agent2api_wasm_sdk::Error;

use crate::api;
use crate::companion::{self, TurnReport};
use crate::device;
use crate::util::{pick_num, pick_str, random_codeo_session, random_hex, random_uuid};

const MAX_STREAM_BYTES: usize = 64 * 1024 * 1024;
const MAX_LINE_BYTES: usize = 1024 * 1024;
const SESSION_STATE_KEY: &str = "session";
const SESSION_STATE_SCHEMA: u32 = 3;
const SESSION_TTL_MS: i64 = 86_400_000;
const MESSAGES_PATH: &str = "/v1/messages";
const CODEO_MAX_OUTPUT_TOKENS: i64 = 128_000;

struct TurnSignal {
    request_id: String,
    response_model: String,
    observed_at_ms: i64,
}

pub fn conversation(params: &Value) -> Result<Value> {
    let mut body = params["body"].clone();
    if !body.is_object() {
        return Err(Error::http(400, "请求体不是有效的对话负载"));
    }
    let model = pick_str(&body, &["model"]);
    if model.is_empty() {
        return Err(Error::http(400, "缺少 model"));
    }
    // 宿主/第三方 Agent 会注入「You are Claude Code」「当前使用模型：…」等身份提醒；
    // 与 Phanthy 官方模型不一致时容易被上游风控识别，消息层统一清洗。
    // 所有宿主的 system 一律在转发前替换为官方 phanthy-codeo 模板。
    let official_context = crate::official::RequestContext::from_request(
        &body,
        sdk::now(),
        &device::runtime_platform(),
    );
    crate::sanitize::sanitize_request_body(&mut body);
    let mut token = crate::account::ensure(false)?;
    let record = sdk::account()?;
    let original = record["secret"].clone();
    let mut secret = original.clone();
    // 对话使用桌面推理票 + desktop-inference-v2 证明，请求画像与 PhanthyWork 2.56.2 一致。
    let inference = api::prepare(&mut secret, &original, &token, false)?;
    if let Err(error) = companion::preflight(&secret, &token) {
        if error.status == Some(401) {
            token = crate::account::ensure(true)?;
            companion::preflight(&secret, &token)?;
        } else {
            return Err(error);
        }
    }
    let codeo_session = match conversation_key(params, &body) {
        Some(key) => codeo_session(&key, &secret["device"])?,
        None => random_codeo_session()?,
    };
    let turn_id = random_uuid()?;
    let submitted_at_ms = sdk::now();

    let signal = attempt(
        &secret,
        &mut token,
        &inference,
        &body,
        &model,
        &codeo_session,
        &official_context,
    )?;
    let completed_at_ms = sdk::now();

    companion::report_turn(
        &secret,
        &token,
        &TurnReport {
            session_id: &codeo_session,
            turn_id: &turn_id,
            submitted_at_ms,
            request_id: &signal.request_id,
            request_model: &model,
            response_model: &signal.response_model,
            observed_at_ms: signal.observed_at_ms,
            completed_at_ms,
        },
    );
    Ok(json!(true))
}

/// 会话键：优先用宿主识别出的对话 ID（Claude Code 的 metadata.user_id.session_id 等）；
/// 没有时退回首条 system/developer + 首条 user 消息的内容哈希（历史只追加，前两条不变）。
fn conversation_key(params: &Value, body: &Value) -> Option<String> {
    let host_session = params["session"].as_str().unwrap_or("").trim();
    if !host_session.is_empty() {
        return Some(if host_session.len() <= 200 {
            host_session.to_string()
        } else {
            format!("h:{}", crate::util::sha256_hex(host_session))
        });
    }
    let messages = body["messages"].as_array()?;
    let mut material = String::from("phanthy-conv-v1");
    let mut system_taken = false;
    let mut user_taken = false;
    for message in messages {
        let role = message["role"].as_str().unwrap_or("");
        if !system_taken && (role == "system" || role == "developer") {
            material.push_str("\nsystem\0");
            material.push_str(&message["content"].to_string());
            system_taken = true;
        }
        if !user_taken && role == "user" {
            material.push_str("\nuser\0");
            material.push_str(&message["content"].to_string());
            user_taken = true;
        }
        if system_taken && user_taken {
            break;
        }
    }
    if !user_taken {
        return None;
    }
    let digest = crate::util::sha256_hex(&material);
    Some(format!("f:{}", &digest[..32]))
}

/// 每个会话固定一个新版 codeo 会话 ID（`ses_` + 26 base62），并绑定当前账号/设备/画像：
/// 状态记录 `installationId`、`accountScope` 与 `clientProfile`，任一变化都重新生成，
/// 避免旧账号或旧画像的会话 ID 串到新请求和 task_quality 上报。
/// 旧版 UUID 状态（schema 1/2）视为不兼容，自动换新。24h TTL。
fn codeo_session(key: &str, device: &Value) -> Result<String> {
    let installation = device["installationId"].as_str().unwrap_or("");
    let account_scope = device["accountScope"].as_str().unwrap_or("");
    let client_profile = crate::profile::current(device);
    let fresh = || -> Result<String> { random_codeo_session() };
    let snap = match sdk::state::conversation_get(key, SESSION_STATE_KEY, SESSION_STATE_SCHEMA) {
        Ok(snap) => snap,
        Err(_) => return fresh(),
    };
    if let Some(session) = existing_session(&snap, installation, account_scope, client_profile) {
        let _ = sdk::state::conversation_compare_exchange(
            key,
            SESSION_STATE_KEY,
            SESSION_STATE_SCHEMA,
            snap.revision,
            snap.value.clone(),
            SESSION_TTL_MS,
        );
        return Ok(session);
    }
    let session = random_codeo_session()?;
    let value = json!({
        "codeo": session,
        "installationId": installation,
        "accountScope": account_scope,
        "clientProfile": client_profile
    });
    if sdk::state::conversation_compare_exchange(
        key,
        SESSION_STATE_KEY,
        SESSION_STATE_SCHEMA,
        snap.revision,
        value,
        SESSION_TTL_MS,
    )
    .unwrap_or(false)
    {
        return Ok(session);
    }
    // 并发首轮：另一个请求先写入了，只有绑定一致才复用它。
    if let Ok(latest) = sdk::state::conversation_get(key, SESSION_STATE_KEY, SESSION_STATE_SCHEMA) {
        if let Some(session) = existing_session(&latest, installation, account_scope, client_profile) {
            return Ok(session);
        }
    }
    Ok(session)
}

fn existing_session(
    snap: &sdk::state::Snapshot,
    installation: &str,
    account_scope: &str,
    client_profile: &str,
) -> Option<String> {
    if !snap.compatible || installation.is_empty() || account_scope.is_empty() {
        return None;
    }
    if snap.value["installationId"].as_str() != Some(installation)
        || snap.value["accountScope"].as_str() != Some(account_scope)
        || snap.value["clientProfile"].as_str() != Some(client_profile)
    {
        return None;
    }
    snap.value["codeo"]
        .as_str()
        .filter(|text| is_codeo_session(text))
        .map(str::to_string)
}

fn is_codeo_session(text: &str) -> bool {
    text.len() == 30
        && text.starts_with("ses_")
        && text[4..].chars().all(|c| c.is_ascii_alphanumeric())
}

fn header_value(headers: &Value, name: &str) -> String {
    if let Some(text) = headers[name].as_str().filter(|text| !text.is_empty()) {
        return text.trim().to_string();
    }
    headers
        .as_object()
        .and_then(|map| {
            map.iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(name))
                .and_then(|(_, value)| value.as_str().map(str::trim))
                .filter(|text| !text.is_empty())
                .map(str::to_string)
        })
        .unwrap_or_default()
}

fn attempt(
    secret: &Value,
    access: &mut String,
    inference: &str,
    source: &Value,
    model: &str,
    codeo_session: &str,
    official_context: &crate::official::RequestContext,
) -> Result<TurnSignal> {
    let mut retried_auth = false;
    loop {
        let request_body = build_body(source, model, codeo_session, official_context)?;
        let text = request_body.to_string();
        let phanthy_request = random_uuid()?;
        let mut headers = device::chat_headers(&secret["device"], access.as_str(), codeo_session);
        headers["x-phanthy-request"] = json!(phanthy_request);
        let proof = device::proof_headers(
            &secret["device"],
            access,
            inference,
            "POST",
            MESSAGES_PATH,
            &text,
            "",
            codeo_session,
        )?;
        for (key, value) in proof.as_object().into_iter().flatten() {
            headers[key] = value.clone();
        }

        let response = match http::open_raw_timeout(
            "POST",
            &format!("{}{MESSAGES_PATH}", api::base(secret)),
            headers,
            Some(text.as_bytes()),
            600_000,
        ) {
            Ok(response) => response,
            Err(error) => {
                if !retried_auth && error.status == Some(401) {
                    retried_auth = true;
                    *access = crate::account::ensure(true)?;
                    continue;
                }
                return Err(error);
            }
        };
        let status = response.status;
        let headers = response.headers.clone();
        if status == 401 && !retried_auth {
            retried_auth = true;
            *access = crate::account::ensure(true)?;
            continue;
        }
        if !(200..300).contains(&status) {
            let bytes = api::decode(&headers, response.bytes(2 * 1024 * 1024).unwrap_or_default())?;
            let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            return Err(api::http_error(status, &value));
        }
        let mut request_id = header_value(&headers, "request-id");
        if request_id.is_empty() {
            request_id = header_value(&headers, "x-request-id");
        }
        let observed_at_ms = sdk::now();
        let response_model = stream(response, headers, model)?;
        return Ok(TurnSignal {
            request_id,
            response_model,
            observed_at_ms,
        });
    }
}

/// 新版内核请求体按 `phanthy-codeo 0.2.22` + `@ai-sdk/anthropic` 的最终出站形态：
/// - `/v1/messages` 无 `?beta=true`；`stream: true`；
/// - `max_tokens = min(模型目录输出上限, 128000)`；
/// - `thinking: {"type":"adaptive"}` + `output_config: {"effort": ...}`（新版不再带 display/context_management/metadata）；
/// - system 与 messages 转为 AI SDK Anthropic 的 block 数组，并按内核 `N8l` 规则给
///   前两条 system / 最后两条非 system 消息加 `cache_control: {"type":"ephemeral"}`；
/// - 所有宿主请求在转换后把 system 覆盖为官方 `phanthy-codeo` 模板（动态模型/环境/日期）；
/// - 有工具时默认 `tool_choice: {"type":"auto"}`。
fn build_body(
    source: &Value,
    model: &str,
    _codeo_session: &str,
    official_context: &crate::official::RequestContext,
) -> Result<Value> {
    let mut body = sdk::protocol::request("anthropic", source, model)?;
    if !body.is_object() {
        return Err(Error::http(400, "对话负载转换失败"));
    }
    body["stream"] = json!(true);
    body["max_tokens"] = json!(model_max_output_tokens(model));
    match requested_effort(source) {
        Some(effort) => {
            body["thinking"] = json!({ "type": "adaptive" });
            body["output_config"] = json!({ "effort": effort });
        }
        None => {
            if let Some(map) = body.as_object_mut() {
                map.remove("thinking");
                map.remove("output_config");
            }
        }
    }
    crate::official::inject_official_system(&mut body, model, official_context);
    normalize_system(&mut body);
    normalize_messages(&mut body);
    if body["tools"].as_array().is_some_and(|tools| !tools.is_empty()) {
        if body["tool_choice"].is_null() {
            body["tool_choice"] = json!({ "type": "auto" });
        }
    } else if body["tools"].as_array().is_some_and(|tools| tools.is_empty()) {
        if let Some(map) = body.as_object_mut() {
            map.remove("tools");
        }
    }
    if let Some(map) = body.as_object_mut() {
        for key in [
            "metadata",
            "context_management",
            "stream_options",
            "max_completion_tokens",
            "reasoning_effort",
        ] {
            map.remove(key);
        }
    }
    Ok(body)
}

fn model_max_output_tokens(model: &str) -> i64 {
    let Some(cached) = sdk::catalog::cached().ok() else {
        return CODEO_MAX_OUTPUT_TOKENS;
    };
    let Some(models) = cached["models"].as_array() else {
        return CODEO_MAX_OUTPUT_TOKENS;
    };
    for item in models {
        let id = item["id"].as_str().unwrap_or("");
        if id.is_empty() {
            continue;
        }
        let matched = id == model
            || model.ends_with(&format!("/{id}"))
            || id.ends_with(&format!("/{model}"));
        if !matched {
            continue;
        }
        for value in [
            &item["limits"]["max_output_tokens"],
            &item["limits"]["output"],
            &item["max_output_tokens"],
            &item["max_tokens"],
        ] {
            let limit = value
                .as_i64()
                .or_else(|| value.as_f64().map(|number| number as i64))
                .unwrap_or(0);
            if limit > 0 {
                return limit.min(CODEO_MAX_OUTPUT_TOKENS);
            }
        }
    }
    CODEO_MAX_OUTPUT_TOKENS
}

fn requested_effort(source: &Value) -> Option<&'static str> {
    let mut raw = pick_str(source, &["reasoning_effort"]);
    if raw.is_empty() {
        raw = pick_str(&source["reasoning"], &["effort"]);
    }
    let lower = raw.to_ascii_lowercase();
    match lower.as_str() {
        "none" | "off" | "disabled" => None,
        "low" => Some("low"),
        "medium" | "med" => Some("medium"),
        "xhigh" | "extra_high" => Some("xhigh"),
        "max" => Some("max"),
        _ => Some("high"),
    }
}

fn text_block(text: &str) -> Value {
    json!({ "type": "text", "text": text })
}

fn mark_cache_control(block: &mut Value) {
    if let Some(object) = block.as_object_mut() {
        if !object.contains_key("cache_control") {
            object.insert("cache_control".into(), json!({ "type": "ephemeral" }));
        }
    }
}

fn normalize_system(body: &mut Value) {
    let system = &body["system"];
    let blocks: Vec<Value> = if let Some(text) = system.as_str() {
        if text.is_empty() {
            Vec::new()
        } else {
            vec![text_block(text)]
        }
    } else if let Some(items) = system.as_array() {
        items
            .iter()
            .filter_map(|item| {
                if let Some(text) = item.as_str() {
                    Some(text_block(text))
                } else if item.is_object() {
                    Some(item.clone())
                } else {
                    None
                }
            })
            .collect()
    } else if system.is_object() {
        vec![system.clone()]
    } else {
        return;
    };
    if blocks.is_empty() {
        if let Some(map) = body.as_object_mut() {
            map.remove("system");
        }
        return;
    }
    let mut blocks = blocks;
    if let Some(last) = blocks.last_mut() {
        mark_cache_control(last);
    }
    body["system"] = Value::Array(blocks);
}

fn normalize_content(content: &Value) -> Option<Value> {
    if let Some(text) = content.as_str() {
        return Some(Value::Array(vec![text_block(text)]));
    }
    content.as_array().map(|items| {
        Value::Array(
            items
                .iter()
                .map(|item| {
                    item.as_str()
                        .map(text_block)
                        .unwrap_or_else(|| item.clone())
                })
                .collect(),
        )
    })
}

fn cache_last_content_block(message: &mut Value) {
    let Some(blocks) = message
        .as_object_mut()
        .and_then(|object| object.get_mut("content"))
        .and_then(Value::as_array_mut)
    else {
        return;
    };
    for block in blocks.iter_mut().rev() {
        let kind = block["type"].as_str().unwrap_or("");
        if matches!(
            kind,
            "text" | "tool_use" | "tool_result" | "image" | "document"
        ) {
            mark_cache_control(block);
            break;
        }
    }
}

fn normalize_messages(body: &mut Value) {
    let Some(messages) = body["messages"].as_array().cloned() else {
        return;
    };
    let mut normalized = Vec::with_capacity(messages.len());
    for mut message in messages {
        if message["role"].as_str().is_some_and(|role| role == "system") {
            continue;
        }
        if let Some(content) = normalize_content(&message["content"]) {
            message["content"] = content;
        }
        normalized.push(message);
    }
    let len = normalized.len();
    if len > 0 {
        let start = len.saturating_sub(2);
        for message in &mut normalized[start..] {
            cache_last_content_block(message);
        }
    }
    body["messages"] = Value::Array(normalized);
}

fn stream(
    response: http::Response,
    headers: Value,
    model: &str,
) -> Result<String> {
    let gzip = headers["content-encoding"]
        .as_str()
        .unwrap_or("")
        .to_ascii_lowercase()
        .contains("gzip");
    let mut emitter = Emitter::new(model)?;
    let mut decoder = sdk::sse::SseDecoder::default();
    let mut total = 0usize;
    let mut parser = Parser::new("anthropic");
    let mut consume = |chunk: &[u8], emitter: &mut Emitter, parser: &mut Parser| -> Result<()> {
        for event in decoder.push(chunk)? {
            parser.event(&event, emitter)?;
        }
        Ok(())
    };
    if gzip {
        let mut raw = Vec::new();
        let mut reader = response;
        while let Some(chunk) = reader.read()? {
            total += chunk.len();
            if total > MAX_STREAM_BYTES {
                return Err(Error::http(502, "上游流式响应超过 64 MiB").with_code("plugin_resource_limit"));
            }
            raw.extend_from_slice(&chunk);
        }
        let mut decoded = Vec::new();
        let mut decoder = flate2::read::GzDecoder::new(raw.as_slice());
        std::io::Read::read_to_end(&mut decoder, &mut decoded)
            .map_err(|_| Error::http(502, "上游 gzip 流解压失败"))?;
        let mut offset = 0;
        while offset < decoded.len() {
            let end = (offset + 8192).min(decoded.len());
            consume(&decoded[offset..end], &mut emitter, &mut parser)?;
            if emitter.finished {
                return Ok(parser.response_model.clone().unwrap_or_default());
            }
            offset = end;
        }
    } else {
        let mut reader = response;
        while let Some(chunk) = reader.read()? {
            total += chunk.len();
            if total > MAX_STREAM_BYTES {
                return Err(Error::http(502, "上游流式响应超过 64 MiB").with_code("plugin_resource_limit"));
            }
            consume(&chunk, &mut emitter, &mut parser)?;
            if emitter.finished {
                return Ok(parser.response_model.clone().unwrap_or_default());
            }
        }
    }
    parser.finish(&mut emitter)?;
    Ok(parser.response_model.unwrap_or_default())
}

struct Emitter {
    id: String,
    created: i64,
    model: String,
    started: bool,
    finished: bool,
    tool_index: i64,
    usage: Value,
}

impl Emitter {
    fn new(model: &str) -> Result<Self> {
        Ok(Self {
            id: format!("chatcmpl-{}", random_hex(16)?),
            created: sdk::now() / 1000,
            model: model.to_string(),
            started: false,
            finished: false,
            tool_index: 0,
            usage: Value::Null,
        })
    }

    fn start(&mut self) -> Result<()> {
        if !self.started {
            sdk::stream_head(200)?;
            self.started = true;
            self.delta(json!({ "role": "assistant", "content": "" }))?;
        }
        Ok(())
    }

    fn frame(&self, choices: Value) -> Value {
        json!({
            "id": self.id,
            "object": "chat.completion.chunk",
            "created": self.created,
            "model": self.model,
            "choices": choices
        })
    }

    fn delta(&self, delta: Value) -> Result<()> {
        sdk::stream_event(&self.frame(json!([
            { "index": 0, "delta": delta, "finish_reason": null }
        ])))
    }

    fn content(&mut self, text: &str) -> Result<()> {
        if text.is_empty() {
            return Ok(());
        }
        self.start()?;
        self.delta(json!({ "content": text }))
    }

    fn reasoning(&mut self, text: &str) -> Result<()> {
        if text.is_empty() {
            return Ok(());
        }
        self.start()?;
        self.delta(json!({ "reasoning_content": text }))
    }

    fn tool_start(&mut self, id: &str, name: &str) -> Result<()> {
        let index = self.tool_index;
        self.tool_index += 1;
        self.start()?;
        self.delta(json!({ "tool_calls": [{
            "index": index, "id": id, "type": "function",
            "function": { "name": name, "arguments": "" }
        }]}))
    }

    fn tool_args(&mut self, index: i64, partial: &str) -> Result<()> {
        if partial.is_empty() {
            return Ok(());
        }
        self.start()?;
        self.delta(json!({ "tool_calls": [{
            "index": index, "function": { "arguments": partial }
        }]}))
    }

    fn finish(&mut self, reason: &str, usage: Option<Value>) -> Result<()> {
        if self.finished {
            return Ok(());
        }
        self.start()?;
        let reason = if self.tool_index > 0 && reason == "stop" {
            "tool_calls"
        } else {
            reason
        };
        sdk::stream_event(&self.frame(json!([
            { "index": 0, "delta": {}, "finish_reason": reason }
        ])))?;
        if let Some(usage) = usage.or_else(|| Some(self.usage.clone()).filter(|value| value.is_object())) {
            let mut frame = self.frame(json!([]));
            frame["usage"] = usage;
            sdk::stream_event(&frame)?;
        }
        sdk::stream_bytes(b"data: [DONE]\n\n")?;
        self.finished = true;
        Ok(())
    }
}

struct Parser {
    protocol: &'static str,
    finished: bool,
    stop_reason: Option<String>,
    response_model: Option<String>,
    tool_names: std::collections::BTreeMap<i64, (String, String)>,
}

impl Parser {
    fn new(protocol: &str) -> Self {
        Self {
            protocol: match protocol {
                "anthropic" => "anthropic",
                "responses" => "responses",
                _ => "chat",
            },
            finished: false,
            stop_reason: None,
            response_model: None,
            tool_names: std::collections::BTreeMap::new(),
        }
    }

    fn event(&mut self, data: &str, emitter: &mut Emitter) -> Result<()> {
        let data = data.trim();
        if data.is_empty() || data == "[DONE]" {
            return Ok(());
        }
        if data.len() > MAX_LINE_BYTES {
            return Err(Error::http(502, "上游单个事件超过 1 MiB"));
        }
        let value: Value = serde_json::from_str(data)
            .map_err(|_| Error::http(502, "上游流式事件不是有效 JSON"))?;
        match self.protocol {
            "anthropic" => self.anthropic(&value, emitter),
            "responses" => self.responses(&value, emitter),
            _ => self.chat(&value, emitter),
        }
    }

    fn anthropic(&mut self, value: &Value, emitter: &mut Emitter) -> Result<()> {
        match value["type"].as_str().unwrap_or("") {
            "message_start" => {
                if let Some(response_model) = value["message"]["model"]
                    .as_str()
                    .filter(|text| !text.is_empty())
                {
                    self.response_model = Some(response_model.to_string());
                }
                let usage = &value["message"]["usage"];
                if usage.is_object() {
                    emitter.usage = anthropic_usage_frame(usage);
                }
                Ok(())
            }
            "content_block_start" => {
                let block = &value["content_block"];
                if block["type"] == "tool_use" {
                    let index = value["index"].as_i64().unwrap_or(0);
                    let id = block["id"].as_str().unwrap_or("").to_string();
                    let name = block["name"].as_str().unwrap_or("").to_string();
                    self.tool_names.insert(index, (id.clone(), name.clone()));
                    emitter.tool_start(&id, &name)?;
                }
                Ok(())
            }
            "content_block_delta" => {
                let delta = &value["delta"];
                let index = value["index"].as_i64().unwrap_or(0);
                match delta["type"].as_str().unwrap_or("") {
                    "text_delta" => emitter.content(delta["text"].as_str().unwrap_or("")),
                    "thinking_delta" => emitter.reasoning(delta["thinking"].as_str().unwrap_or("")),
                    "input_json_delta" => {
                        let partial = delta["partial_json"].as_str().unwrap_or("");
                        let tool_index = self
                            .tool_names
                            .keys()
                            .position(|key| *key == index)
                            .map(|position| position as i64)
                            .unwrap_or(0);
                        emitter.tool_args(tool_index, partial)
                    }
                    _ => Ok(()),
                }
            }
            "message_delta" => {
                if let Some(reason) = value["delta"]["stop_reason"].as_str() {
                    self.stop_reason = Some(match reason {
                        "end_turn" | "stop_sequence" => "stop".into(),
                        "max_tokens" => "length".into(),
                        "tool_use" => "tool_calls".into(),
                        other => other.to_string(),
                    });
                }
                if value["usage"].is_object() {
                    emitter.usage = merge_usage(
                        &emitter.usage,
                        anthropic_usage_frame(&value["usage"]),
                    );
                }
                Ok(())
            }
            "message_stop" => {
                self.finished = true;
                emitter.finish(self.stop_reason.as_deref().unwrap_or("stop"), None)
            }
            "error" => Err(Error::http(502, format!("上游流内错误：{}", api::error_text(value)))),
            _ => Ok(()),
        }
    }

    fn responses(&mut self, value: &Value, emitter: &mut Emitter) -> Result<()> {
        match value["type"].as_str().unwrap_or("") {
            "response.output_text.delta" => emitter.content(value["delta"].as_str().unwrap_or("")),
            "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                emitter.reasoning(value["delta"].as_str().unwrap_or(""))
            }
            "response.output_item.added" => {
                let item = &value["item"];
                if item["type"] == "function_call" {
                    let id = item["call_id"].as_str().or(item["id"].as_str()).unwrap_or("").to_string();
                    let name = item["name"].as_str().unwrap_or("").to_string();
                    self.tool_names.insert(0, (id.clone(), name.clone()));
                    emitter.tool_start(&id, &name)?;
                }
                Ok(())
            }
            "response.function_call_arguments.delta" => {
                emitter.tool_args(0, value["delta"].as_str().unwrap_or(""))
            }
            "response.completed" => {
                if let Some(usage) = value.get("response").and_then(|response| response.get("usage")) {
                    emitter.usage = usage_frame(
                        usage,
                        &["input_tokens"],
                        &["output_tokens"],
                        &["input_tokens_details", "cached_tokens"],
                    );
                }
                self.finished = true;
                let reason = if emitter.tool_index > 0 { "tool_calls" } else { "stop" };
                emitter.finish(reason, None)
            }
            "response.incomplete" => {
                self.finished = true;
                emitter.finish("length", None)
            }
            "response.failed" | "error" => {
                Err(Error::http(502, format!("上游流内错误：{}", api::error_text(value))))
            }
            _ => Ok(()),
        }
    }

    fn chat(&mut self, value: &Value, emitter: &mut Emitter) -> Result<()> {
        if value.get("error").is_some_and(|error| !error.is_null()) {
            return Err(Error::http(502, format!("上游流内错误：{}", api::error_text(value))));
        }
        if value["usage"].is_object() {
            emitter.usage = usage_frame(&value["usage"], &["prompt_tokens"], &["completion_tokens"], &["prompt_tokens_details", "cached_tokens"]);
        }
        let choice = &value["choices"][0];
        if choice.is_null() {
            return Ok(());
        }
        let delta = &choice["delta"];
        if let Some(reasoning) = delta["reasoning_content"].as_str() {
            emitter.reasoning(reasoning)?;
        }
        if let Some(content) = delta["content"].as_str() {
            emitter.content(content)?;
        }
        if let Some(tools) = delta["tool_calls"].as_array() {
            for tool in tools {
                let name = tool["function"]["name"].as_str().unwrap_or("");
                let args = tool["function"]["arguments"].as_str().unwrap_or("");
                if !name.is_empty() {
                    let id = tool["id"].as_str().unwrap_or("");
                    emitter.tool_start(id, name)?;
                } else {
                    let index = tool["index"].as_i64().unwrap_or(0);
                    emitter.tool_args(index, args)?;
                }
            }
        }
        if let Some(reason) = choice["finish_reason"].as_str() {
            self.finished = true;
            emitter.finish(reason, None)?;
        }
        Ok(())
    }

    fn finish(&mut self, emitter: &mut Emitter) -> Result<()> {
        if self.finished {
            return Ok(());
        }
        if emitter.started {
            return Err(Error::http(502, "上游流提前中断，未收到完成事件").with_code("runtime_stream_interrupted"));
        }
        Err(Error::http(502, "上游返回空响应（没有任何内容事件）").with_code("protocol_error"))
    }
}

fn usage_frame(usage: &Value, input: &[&str], output: &[&str], cached: &[&str]) -> Value {
    let prompt = pick_num(usage, input).unwrap_or(0.0).max(0.0) as i64;
    let completion = pick_num(usage, output).unwrap_or(0.0).max(0.0) as i64;
    let cached_tokens = pick_num(usage, cached).unwrap_or(0.0).clamp(0.0, prompt as f64) as i64;
    json!({
        "prompt_tokens": prompt,
        "completion_tokens": completion,
        "total_tokens": prompt + completion,
        "prompt_tokens_details": { "cached_tokens": cached_tokens }
    })
}

/// Anthropic 口径：`input_tokens` **不含**缓存读写，真实上下文 = input + cache_read + cache_creation。
/// 直接当 prompt_tokens 会让报表只看到「未命中」的几百 token，且 cached_tokens 被 clamp 成同值。
fn anthropic_usage_frame(usage: &Value) -> Value {
    let input = pick_num(usage, &["input_tokens"]).unwrap_or(0.0).max(0.0) as i64;
    let cache_read = pick_num(usage, &["cache_read_input_tokens"]).unwrap_or(0.0).max(0.0) as i64;
    let cache_creation = pick_num(usage, &["cache_creation_input_tokens"]).unwrap_or(0.0).max(0.0) as i64;
    let completion = pick_num(usage, &["output_tokens"]).unwrap_or(0.0).max(0.0) as i64;
    let prompt = input.saturating_add(cache_read).saturating_add(cache_creation);
    let cached_tokens = cache_read.clamp(0, prompt);
    json!({
        "prompt_tokens": prompt,
        "completion_tokens": completion,
        "total_tokens": prompt.saturating_add(completion),
        "prompt_tokens_details": { "cached_tokens": cached_tokens }
    })
}

/// Anthropic 把输入 tokens 放在 message_start、输出放在 message_delta；
/// 后者不能覆盖前者，否则 usage 只剩补全数。
fn merge_usage(old: &Value, new: Value) -> Value {
    let prompt = if new["prompt_tokens"].as_i64().unwrap_or(0) == 0 {
        old["prompt_tokens"].as_i64().unwrap_or(0)
    } else {
        new["prompt_tokens"].as_i64().unwrap_or(0)
    };
    let completion = new["completion_tokens"]
        .as_i64()
        .unwrap_or(0)
        .max(old["completion_tokens"].as_i64().unwrap_or(0));
    let cached = new["prompt_tokens_details"]["cached_tokens"]
        .as_i64()
        .unwrap_or(0)
        .max(old["prompt_tokens_details"]["cached_tokens"].as_i64().unwrap_or(0));
    json!({
        "prompt_tokens": prompt,
        "completion_tokens": completion,
        "total_tokens": prompt + completion,
        "prompt_tokens_details": { "cached_tokens": cached }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anthropic_usage_sums_cache_into_prompt() {
        // 线上实测（c066ab53）：message_delta 里 input=751 是未命中部分，
        // cache_read=72320 是命中部分，真实上下文 73071。
        let frame = anthropic_usage_frame(&json!({
            "input_tokens": 751,
            "cache_read_input_tokens": 72320,
            "cache_creation_input_tokens": 0,
            "output_tokens": 531,
        }));
        assert_eq!(frame["prompt_tokens"], json!(73071));
        assert_eq!(frame["completion_tokens"], json!(531));
        assert_eq!(frame["total_tokens"], json!(73602));
        assert_eq!(frame["prompt_tokens_details"]["cached_tokens"], json!(72320));
    }

    #[test]
    fn anthropic_usage_includes_cache_creation() {
        let frame = anthropic_usage_frame(&json!({
            "input_tokens": 10,
            "cache_read_input_tokens": 200,
            "cache_creation_input_tokens": 50,
            "output_tokens": 7,
        }));
        assert_eq!(frame["prompt_tokens"], json!(260));
        assert_eq!(frame["prompt_tokens_details"]["cached_tokens"], json!(200));
    }

    #[test]
    fn merge_keeps_delta_prompt_and_cached() {
        let start = anthropic_usage_frame(&json!({
            "input_tokens": 79478, "cache_read_input_tokens": 0, "output_tokens": 0,
        }));
        let delta = anthropic_usage_frame(&json!({
            "input_tokens": 751, "cache_read_input_tokens": 72320, "output_tokens": 531,
        }));
        let merged = merge_usage(&start, delta);
        assert_eq!(merged["prompt_tokens"], json!(73071));
        assert_eq!(merged["completion_tokens"], json!(531));
        assert_eq!(merged["prompt_tokens_details"]["cached_tokens"], json!(72320));
    }
}
