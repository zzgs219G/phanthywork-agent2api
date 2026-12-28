//! 小工具：编码、哈希、随机数、时间与 JSON 取值。

use agent2api_wasm_sdk::{self as sdk, json, Error, Result, Value};
use base64::Engine;
use sha2::{Digest, Sha256};

pub fn b64url(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

pub fn b64std_decode(text: &str) -> Result<Vec<u8>> {
    base64::engine::general_purpose::STANDARD
        .decode(text.as_bytes())
        .map_err(|_| Error::new("宿主随机数编码无效"))
}

pub fn sha256_b64url(value: &str) -> String {
    b64url(&Sha256::digest(value.as_bytes()))
}

pub fn sha256_hex(value: &str) -> String {
    hex(&Sha256::digest(value.as_bytes()))
}

pub fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// 宿主 CSPRNG：`random.bytes` 返回 STANDARD base64。
pub fn random_bytes(length: usize) -> Result<Vec<u8>> {
    let value = sdk::host("random.bytes", json!({ "length": length }))?;
    let text = value
        .as_str()
        .ok_or_else(|| Error::new("宿主随机数回应无效"))?;
    b64std_decode(text)
}

pub fn random_b64url(length: usize) -> Result<String> {
    Ok(b64url(&random_bytes(length)?))
}

pub fn random_hex(length: usize) -> Result<String> {
    Ok(hex(&random_bytes(length)?))
}

/// RFC 4122 v4 UUID，和 PCL 里 `randomUUID()` 的形态一致。
pub fn random_uuid() -> Result<String> {
    let mut bytes = random_bytes(16)?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let raw = hex(&bytes);
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &raw[0..8],
        &raw[8..12],
        &raw[12..16],
        &raw[16..20],
        &raw[20..32]
    ))
}

/// 新版内核 `phanthy-codeo` 的会话 ID：`ses_` + 26 个 base62 字符（与 codeo 生成的形态一致）。
pub fn random_codeo_session() -> Result<String> {
    const ALPHABET: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    let bytes = random_bytes(26)?;
    let mut out = String::with_capacity(30);
    out.push_str("ses_");
    for byte in bytes {
        out.push(ALPHABET[(byte as usize) % ALPHABET.len()] as char);
    }
    Ok(out)
}

/// 毫秒时间戳 → ISO 8601（UTC，秒级），不依赖 chrono 的 clock 特性。
pub fn iso8601(ms: i64) -> String {
    let seconds = ms.div_euclid(1000);
    let days = seconds.div_euclid(86_400);
    let rest = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3600,
        (rest % 3600) / 60,
        rest % 60
    )
}

/// 毫秒时间戳 → ISO 8601（UTC，带毫秒），与桌面 task_quality 的 `at` 字段一致。
pub fn iso8601_ms(ms: i64) -> String {
    let secs = iso8601(ms);
    format!("{}.{:03}Z", &secs[..19], ms.rem_euclid(1000))
}

/// Howard Hinnant 的 civil_from_days。
pub(crate) fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m as u32, d as u32)
}

pub fn form_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

pub fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let high = (bytes[i + 1] as char).to_digit(16);
            let low = (bytes[i + 2] as char).to_digit(16);
            if let (Some(high), Some(low)) = (high, low) {
                out.push((high * 16 + low) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// 依次尝试若干字段名取字符串。
pub fn pick_str(value: &Value, keys: &[&str]) -> String {
    for key in keys {
        if let Some(text) = value[*key].as_str() {
            if !text.trim().is_empty() {
                return text.trim().to_string();
            }
        }
    }
    String::new()
}

/// 依次尝试若干字段名取数字（接受数字字符串）。
pub fn pick_num(value: &Value, keys: &[&str]) -> Option<f64> {
    for key in keys {
        if let Some(number) = value[*key].as_f64() {
            if number.is_finite() {
                return Some(number);
            }
        }
        if let Some(text) = value[*key].as_str() {
            if let Ok(number) = text.trim().parse::<f64>() {
                if number.is_finite() {
                    return Some(number);
                }
            }
        }
    }
    None
}

/// 时间字段：ISO 字符串、秒或毫秒。
pub fn pick_time(value: &Value, keys: &[&str]) -> Option<String> {
    for key in keys {
        let raw = &value[*key];
        if let Some(text) = raw.as_str() {
            let text = text.trim();
            if text.is_empty() {
                continue;
            }
            return Some(text.to_string());
        }
        if let Some(number) = raw.as_f64() {
            if !number.is_finite() || number <= 0.0 {
                continue;
            }
            let ms = if number > 1e12 { number } else { number * 1000.0 };
            return Some(iso8601(ms as i64));
        }
    }
    None
}

/// 时间字段取毫秒时间戳：支持秒/毫秒数字、RFC3339（含 Z / ±HH:MM）与 `YYYY-MM-DD HH:MM[:SS]`。
pub fn pick_ms(value: &Value, keys: &[&str]) -> Option<i64> {
    for key in keys {
        let raw = &value[*key];
        if let Some(number) = raw.as_f64() {
            if number.is_finite() && number > 0.0 {
                return Some(if number > 1e12 { number as i64 } else { (number * 1000.0) as i64 });
            }
        }
        if let Some(text) = raw.as_str() {
            if let Some(ms) = parse_time_ms(text) {
                return Some(ms);
            }
        }
    }
    None
}

/// RFC3339 / `YYYY-MM-DD HH:MM[:SS]` → 毫秒（无时区按 UTC）。
pub fn parse_time_ms(text: &str) -> Option<i64> {
    let text = text.trim();
    if text.len() < 16 {
        return None;
    }
    let bytes = text.as_bytes();
    let num = |range: std::ops::Range<usize>| -> Option<i64> {
        text.get(range)?.parse::<i64>().ok()
    };
    if bytes.get(4) != Some(&b'-') || bytes.get(7) != Some(&b'-') {
        return None;
    }
    let year = num(0..4)?;
    let month = num(5..7)?;
    let day = num(8..10)?;
    let hour = num(11..13)?;
    let minute = num(14..16)?;
    let second = if bytes.len() >= 19 && (bytes.get(16) == Some(&b':')) {
        num(17..19)?
    } else {
        0
    };
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    let mut offset_minutes = 0i64;
    let rest = &text[19..];
    if let Some(index) = rest.find(['+', '-']) {
        let zone = &rest[index..];
        let sign = if zone.starts_with('-') { -1 } else { 1 };
        let digits: String = zone[1..].chars().filter(|c| c.is_ascii_digit()).collect();
        if digits.len() >= 4 {
            let hh: i64 = digits[0..2].parse().ok()?;
            let mm: i64 = digits[2..4].parse().ok()?;
            offset_minutes = sign * (hh * 60 + mm);
        }
    }
    let days = days_from_civil(year, month, day);
    let seconds = days * 86_400 + hour * 3600 + minute * 60 + second - offset_minutes * 60;
    Some(seconds * 1000)
}

fn days_from_civil(mut year: i64, month: i64, day: i64) -> i64 {
    year -= i64::from(month <= 2);
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub fn tail(value: &str, keep: usize) -> String {
    let chars: Vec<char> = value.chars().collect();
    if chars.len() <= keep {
        return value.to_string();
    }
    chars[chars.len() - keep..].iter().collect()
}

/// 错误信息里洗掉账号凭据，避免日志泄露。
pub fn redact(mut error: Error, secrets: &[String]) -> Error {
    for secret in secrets {
        if secret.len() >= 8 {
            error.message = error.message.replace(secret.as_str(), "<redacted>");
        }
    }
    error
}

pub fn day_key(offset_minutes: i64) -> String {
    let now = sdk::now() + offset_minutes * 60_000;
    iso8601(now)[..10].to_string()
}