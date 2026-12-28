//! 所有宿主统一使用官方 `phanthy-codeo` system 模板。
//!
//! 官方新版内核第一轮抓包（`phanthywork-capture-codeo/0002`）的 system 是单个 block：
//! 固定 `You are phanthy-codeo...` 提示词 + 模型身份 + `<env>` + `<available_skills>`。
//! Claude Code / Codex / DeepSeek Harness / ZCode 等宿主各自的 system 一律在转发前
//! 覆盖为该模板，消除宿主身份与提示词结构差异。
//!
//! 模板只替换 6 个动态字段：模型名、模型 ID、工作目录、是否 git 仓库、平台、日期。

use agent2api_wasm_sdk::{json, Value};

const OFFICIAL_TEMPLATE: &str = include_str!("official_system.txt");
const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
const MAX_CONTEXT_MESSAGES: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestContext {
    pub working_directory: String,
    pub is_git_repo: String,
    pub platform: String,
    pub today: String,
}

#[derive(Default)]
struct PartialContext {
    working_directory: Option<String>,
    is_git_repo: Option<String>,
    platform: Option<String>,
    today: Option<String>,
}

impl PartialContext {
    fn is_complete(&self) -> bool {
        self.working_directory.is_some()
            && self.is_git_repo.is_some()
            && self.platform.is_some()
            && self.today.is_some()
    }

    fn observe_text(&mut self, text: &str) {
        for raw_line in text.lines() {
            let line = raw_line.trim();
            if line.is_empty() {
                continue;
            }
            let line = line.strip_prefix("- ").map(str::trim_start).unwrap_or(line);
            if self.working_directory.is_none() {
                for label in [
                    "primary working directory",
                    "current working directory",
                    "working directory",
                    "cwd",
                ] {
                    if let Some(value) = field_value_ci(line, label) {
                        self.working_directory = clean_field(value);
                        break;
                    }
                }
            }
            if self.is_git_repo.is_none() {
                for label in [
                    "is a git repository",
                    "is directory a git repository",
                    "is git repository",
                ] {
                    if let Some(value) = field_value_ci(line, label) {
                        self.is_git_repo = clean_field(value).map(|value| {
                            let lower = value.to_ascii_lowercase();
                            if lower == "true" || lower == "yes" || lower == "1" {
                                "yes".to_string()
                            } else {
                                "no".to_string()
                            }
                        });
                        break;
                    }
                }
            }
            if self.platform.is_none() {
                for label in ["platform", "operating system", "os"] {
                    if let Some(value) = field_value_ci(line, label) {
                        self.platform = clean_field(value).map(|value| normalize_platform(&value));
                        break;
                    }
                }
            }
        }
        if self.working_directory.is_none() {
            if let Some(value) = xml_tag_value(text, "cwd")
                .or_else(|| xml_tag_value(text, "working_directory"))
            {
                self.working_directory = clean_field(value);
            }
        }
        if self.platform.is_none() {
            if let Some(value) = xml_tag_value(text, "platform") {
                self.platform = clean_field(value).map(|value| normalize_platform(&value));
            }
        }
        if self.today.is_none() {
            for marker in ["today's date is ", "today's date: ", "current date: "] {
                if let Some(index) = find_ascii_case_insensitive(text, marker) {
                    let tail = &text[index + marker.len()..];
                    let line = tail
                        .lines()
                        .next()
                        .unwrap_or(tail)
                        .trim()
                        .trim_end_matches('.')
                        .trim();
                    self.today = normalize_today(line);
                    if self.today.is_some() {
                        break;
                    }
                }
            }
        }
    }
}

impl RequestContext {
    /// 从任意宿主请求 body 中读取环境/日期；缺失时使用安全默认值。
    pub fn from_request(body: &Value, now_ms: i64, fallback_platform: &str) -> Self {
        let mut partial = PartialContext::default();
        if let Some(system) = body.get("system") {
            scan_content_texts(system, &mut partial);
        }
        if let Some(messages) = body["messages"].as_array() {
            let mut scanned = 0usize;
            for message in messages {
                if partial.is_complete() || scanned >= MAX_CONTEXT_MESSAGES {
                    break;
                }
                if matches!(message["role"].as_str(), Some("tool" | "function")) {
                    continue;
                }
                scanned += 1;
                if let Some(content) = message.get("content") {
                    scan_content_texts(content, &mut partial);
                }
            }
        }
        let platform = partial
            .platform
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| normalize_platform(fallback_platform));
        RequestContext {
            working_directory: partial.working_directory.unwrap_or_else(|| "/".into()),
            is_git_repo: partial.is_git_repo.unwrap_or_else(|| "no".into()),
            platform: if platform.is_empty() { "win32".into() } else { platform },
            today: partial.today.unwrap_or_else(|| today_string(now_ms)),
        }
    }
}

/// 覆盖 system 为单个官方文本 block；`normalize_system` 会随后补上 `cache_control`。
pub fn inject_official_system(body: &mut Value, model: &str, context: &RequestContext) {
    let (model_name, model_id) = model_identity(model);
    let text = render_official_system(&model_name, &model_id, context);
    if let Some(object) = body.as_object_mut() {
        object.insert("system".into(), json!([{ "type": "text", "text": text }]));
    }
}

fn render_official_system(model_name: &str, model_id: &str, context: &RequestContext) -> String {
    let working_directory = single_line(&context.working_directory);
    let model_name = single_line(model_name);
    let model_id = single_line(model_id);
    let git_repo = single_line(&context.is_git_repo);
    let platform = single_line(&context.platform);
    let today = single_line(&context.today);
    let mut out = String::with_capacity(OFFICIAL_TEMPLATE.len() + 128);
    let mut rest = OFFICIAL_TEMPLATE;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            out.push_str(&rest[start..]);
            return out;
        };
        let key = &after[..end];
        let value = match key {
            "MODEL_NAME" => model_name.as_str(),
            "MODEL_ID" => model_id.as_str(),
            "WORKING_DIRECTORY" => working_directory.as_str(),
            "IS_GIT_REPO" => git_repo.as_str(),
            "PLATFORM" => platform.as_str(),
            "TODAY_DATE" => today.as_str(),
            _ => {
                out.push_str("{{");
                out.push_str(key);
                out.push_str("}}");
                rest = &after[end + 2..];
                continue;
            }
        };
        out.push_str(value);
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    out
}

/// `phanthy/Phana-5.5o` → (`Phana-5.5o`, `phanthy/Phana-5.5o`)；不含前缀时补 `phanthy/`。
fn model_identity(model: &str) -> (String, String) {
    let raw = single_line(model);
    let tail = raw.rsplit('/').next().unwrap_or(raw.as_str()).trim();
    let display = if tail.is_empty() {
        raw.clone()
    } else {
        tail.to_string()
    };
    let exact = if raw.contains('/') {
        raw
    } else {
        format!("phanthy/{raw}")
    };
    (display, exact)
}

fn field_value_ci<'a>(line: &'a str, label: &str) -> Option<&'a str> {
    if line.len() < label.len() {
        return None;
    }
    if !line.as_bytes()[..label.len()].eq_ignore_ascii_case(label.as_bytes()) {
        return None;
    }
    let rest = line.get(label.len()..)?.strip_prefix(':')?.trim();
    if rest.is_empty() {
        None
    } else {
        Some(rest)
    }
}

fn normalize_platform(value: &str) -> String {
    let lower = value.trim().to_ascii_lowercase();
    if lower.starts_with("win") {
        "win32".into()
    } else if lower.starts_with("darwin") || lower.starts_with("mac") || lower.starts_with("osx") {
        "darwin".into()
    } else if lower.starts_with("linux") {
        "linux".into()
    } else if lower.is_empty() {
        String::new()
    } else {
        single_line(value)
    }
}

fn clean_field(value: &str) -> Option<String> {
    let value = value.split(" (was ").next().unwrap_or(value).trim();
    if value.is_empty() {
        None
    } else {
        Some(single_line(value))
    }
}

fn single_line(value: &str) -> String {
    value
        .trim()
        .chars()
        .map(|ch| if ch == '\r' || ch == '\n' { ' ' } else { ch })
        .collect()
}

fn find_ascii_case_insensitive(text: &str, needle: &str) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    let haystack = text.as_bytes();
    let needle = needle.as_bytes();
    if needle.len() > haystack.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window.eq_ignore_ascii_case(needle))
}

fn xml_tag_value<'a>(text: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let index = find_ascii_case_insensitive(text, &open)? + open.len();
    let end = find_ascii_case_insensitive(&text[index..], &close)?;
    let value = text[index..index + end].trim();
    if value.is_empty() {
        None
    } else {
        Some(value)
    }
}

fn scan_content_texts(value: &Value, partial: &mut PartialContext) {
    visit_content_texts(value, &mut |text| {
        if !partial.is_complete() {
            partial.observe_text(text);
        }
    });
}

fn visit_content_texts(value: &Value, visit: &mut impl FnMut(&str)) {
    match value {
        Value::String(text) => visit(text),
        Value::Array(items) => {
            for item in items {
                match item {
                    Value::String(text) => visit(text),
                    Value::Object(object) => {
                        if let Some(text) = object.get("text").and_then(Value::as_str) {
                            visit(text);
                        }
                    }
                    _ => {}
                }
            }
        }
        Value::Object(object) => {
            if let Some(text) = object.get("text").and_then(Value::as_str) {
                visit(text);
            }
        }
        _ => {}
    }
}

fn normalize_today(value: &str) -> Option<String> {
    let trimmed = value.trim().trim_end_matches('.').trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return None;
    }
    if let Some((year, month, day)) = parse_iso_date(trimmed) {
        return Some(format_js_date(year, month, day));
    }
    Some(single_line(trimmed))
}

fn parse_iso_date(text: &str) -> Option<(i64, u32, u32)> {
    if text.len() != 10 {
        return None;
    }
    let bytes = text.as_bytes();
    if bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let year = text[0..4].parse().ok()?;
    let month = text[5..7].parse().ok()?;
    let day = text[8..10].parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    Some((year, month, day))
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = month as i64;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn format_js_date(year: i64, month: u32, day: u32) -> String {
    let days = days_from_civil(year, month, day);
    let weekday = WEEKDAYS[((days + 4).rem_euclid(7)) as usize];
    let month_name = MONTHS[(month - 1) as usize];
    format!("{weekday} {month_name} {day:02} {year}")
}

/// ZCode 的 `Today's date is ...` 是本地日期；这里按北京时间（UTC+8）兜底生成同格式日期。
pub fn today_string(ms: i64) -> String {
    let beijing_ms = ms + 8 * 3_600_000;
    let days = beijing_ms.div_euclid(86_400_000);
    let (year, month, day) = crate::util::civil_from_days(days);
    format_js_date(year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn capture_context() -> RequestContext {
        RequestContext {
            working_directory: r"C:\Users\admin\Doubao\chats\2026-12-14\new-chat-1\phanthywork-capture-codeo\mock-workspace".into(),
            is_git_repo: "no".into(),
            platform: "win32".into(),
            today: "Mon Dec 21 2026".into(),
        }
    }

    #[test]
    fn rendered_template_matches_official_capture() {
        let text = render_official_system("Phana-5.5o", "phanthy/Phana-5.5o", &capture_context());
        assert_eq!(text.len(), 9448);
        assert_eq!(
            crate::util::sha256_hex(&text),
            "9b7e3d66d991d997e54ff171c57f16815c1c8746d6c8f9ac73d2e6f7613a08f4"
        );
    }

    #[test]
    fn parses_claude_and_codex_style_environments() {
        let claude = json!({
            "messages": [{
                "role": "user",
                "content": "<env>\nWorking directory: C:\\repo\\claude\nIs directory a git repository: false\nPlatform: win32\n</env>"
            }]
        });
        let context = RequestContext::from_request(&claude, 1_797_825_600_000, "darwin");
        assert_eq!(context.working_directory, r"C:\repo\claude");
        assert_eq!(context.is_git_repo, "no");
        assert_eq!(context.platform, "win32");
        assert_eq!(context.today, "Mon Dec 21 2026");
        let codex = json!({
            "messages": [{
                "role": "user",
                "content": "<environment_context>\n  <cwd>/home/dev/codex</cwd>\n  <platform>macOS</platform>\n</environment_context>"
            }]
        });
        let context = RequestContext::from_request(&codex, 1_797_825_600_000, "win32");
        assert_eq!(context.working_directory, "/home/dev/codex");
        assert_eq!(context.platform, "darwin");
        assert_eq!(context.is_git_repo, "no");
    }

    #[test]
    fn parses_zcode_environment_and_date() {
        let body = json!({
            "messages": [
                {"role": "system", "content": "You are ZCode, an interactive agent"},
                {"role": "user", "content": "<system-reminder>\n# Environment\nYou have been invoked in the following environment:\n - Primary working directory: C:\\work\\demo\n - Is a git repository: true\n - Platform: win32\n - OS Version: Windows 11\n</system-reminder>\nToday's date is Fri Dec 25 2026."}
            ]
        });
        let context = RequestContext::from_request(&body, 1_797_825_600_000, "darwin");
        assert_eq!(context.working_directory, r"C:\work\demo");
        assert_eq!(context.is_git_repo, "yes");
        assert_eq!(context.platform, "win32");
        assert_eq!(context.today, "Fri Dec 25 2026");
    }

    #[test]
    fn formats_dates_like_js_to_date_string() {
        assert_eq!(today_string(1_797_825_600_000), "Mon Dec 21 2026");
        assert_eq!(today_string(1_798_171_200_000), "Fri Dec 25 2026");
        let context = RequestContext::from_request(&json!({ "messages": [] }), 1_797_825_600_000, "darwin");
        assert_eq!(context.platform, "darwin");
        assert_eq!(context.working_directory, "/");
        assert_eq!(context.today, "Mon Dec 21 2026");
    }

    #[test]
    fn ignores_non_ascii_lines_without_panicking() {
        let body = json!({
            "messages": [{"role": "user", "content": "真实问题：解释一下这个项目"}]
        });
        let context = RequestContext::from_request(&body, 1_797_825_600_000, "win32");
        assert_eq!(context.working_directory, "/");
        assert_eq!(context.platform, "win32");
    }

    #[test]
    fn inject_replaces_all_system_blocks_with_single_official_block() {
        let mut body = json!({
            "system": "You are ZCode, an interactive agent\n# Harness",
            "messages": [{"role": "user", "content": "hi"}]
        });
        inject_official_system(&mut body, "phanthy/Phana-5.5o", &capture_context());
        let blocks = body["system"].as_array().unwrap();
        assert_eq!(blocks.len(), 1);
        let text = blocks[0]["text"].as_str().unwrap();
        assert!(text.starts_with("You are phanthy-codeo, an interactive CLI tool"));
        assert!(text.contains("model named Phana-5.5o. The exact model ID is phanthy/Phana-5.5o"));
        assert!(!text.contains("ZCode"));
    }
}