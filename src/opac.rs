use std::collections::HashMap;
use std::env;
use std::fs;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use regex::Regex;
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore};

use crate::clc;

const DEFAULT_DELAY_MS: u64 = 3000;
const REQUEST_TIMEOUT_SECS: u64 = 20;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpacSource {
    pub id: String,
    pub name: String,
    pub url: String,
    #[serde(default = "default_delay_ms")]
    pub delay_ms: u64,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

fn default_delay_ms() -> u64 {
    configured_delay_ms()
}

fn default_enabled() -> bool {
    true
}

fn configured_delay_ms() -> u64 {
    env::var("OPAC_MIN_INTERVAL_MS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(DEFAULT_DELAY_MS)
}

#[derive(Debug, Clone)]
pub struct OpacHit {
    pub code: String,
    pub label: String,
}

pub fn default_sources() -> Vec<OpacSource> {
    let delay = configured_delay_ms();
    let source = |id: &str, name: &str, url: &str| OpacSource {
        id: id.to_string(),
        name: name.to_string(),
        url: url.to_string(),
        delay_ms: delay,
        enabled: true,
    };
    vec![
        source(
            "nlc",
            "中国国家图书馆 OPAC",
            "https://opac.nlc.cn/F?func=find-b&find_code=ISBN&request={isbn}",
        ),
        source(
            "tsinghua",
            "清华大学图书馆 OPAC",
            "https://opac.lib.tsinghua.edu.cn/F?func=find-b&find_code=ISBN&request={isbn}",
        ),
        source(
            "pku",
            "北京大学图书馆 OPAC",
            "https://opac.lib.pku.edu.cn/F?func=find-b&find_code=ISBN&request={isbn}",
        ),
        source(
            "shlib",
            "上海图书馆 OPAC",
            "https://opac.library.sh.cn/F?func=find-b&find_code=ISBN&request={isbn}",
        ),
        source(
            "zju",
            "浙江大学图书馆 OPAC",
            "https://opac.zju.edu.cn/F?func=find-b&find_code=ISBN&request={isbn}",
        ),
        source(
            "calis",
            "CALIS 联合目录",
            "http://opac.calis.edu.cn/F?func=find-b&find_code=ISBN&request={isbn}",
        ),
    ]
}

pub fn load_sources() -> Vec<OpacSource> {
    let path = env::var("OPAC_SOURCES_FILE")
        .ok()
        .filter(|value| !value.is_empty());
    if let Some(path) = path {
        match fs::read_to_string(&path) {
            Ok(text) => match serde_json::from_str::<Vec<OpacSource>>(&text) {
                Ok(sources) => {
                    let sources: Vec<OpacSource> = sources
                        .into_iter()
                        .filter(|source| source.enabled)
                        .filter(|source| source.url.contains("{isbn}"))
                        .collect();
                    if !sources.is_empty() {
                        tracing::info!(file = %path, count = sources.len(), "已加载 OPAC 源");
                        return sources;
                    }
                    tracing::warn!(file = %path, "OPAC 源配置为空或缺少 {{isbn}} 占位符，使用内置源");
                }
                Err(error) => {
                    tracing::warn!(file = %path, %error, "OPAC 源配置解析失败，使用内置源")
                }
            },
            Err(error) => tracing::warn!(file = %path, %error, "OPAC 源配置读取失败，使用内置源"),
        }
    }
    default_sources()
        .into_iter()
        .filter(|source| source.enabled)
        .collect()
}

struct SourceLimiter {
    delay: Duration,
    semaphore: Arc<Semaphore>,
    last_start: Mutex<Instant>,
}

impl SourceLimiter {
    fn new(delay_ms: u64) -> Self {
        let delay = Duration::from_millis(delay_ms.max(200));
        Self {
            delay,
            semaphore: Arc::new(Semaphore::new(1)),
            last_start: Mutex::new(
                Instant::now()
                    .checked_sub(delay)
                    .unwrap_or_else(Instant::now),
            ),
        }
    }

    async fn acquire(&self) -> OwnedSemaphorePermit {
        let permit = self
            .semaphore
            .clone()
            .acquire_owned()
            .await
            .expect("OPAC 限速信号量已关闭");
        let mut last_start = self.last_start.lock().await;
        let elapsed = last_start.elapsed();
        let jitter = self.delay.mul_f64(rand::random::<f64>() * 0.25);
        let wait = self.delay + jitter;
        if elapsed < wait {
            tokio::time::sleep(wait - elapsed).await;
        }
        *last_start = Instant::now();
        permit
    }
}

pub struct OpacClient {
    http: reqwest::Client,
    limiters: HashMap<String, Arc<SourceLimiter>>,
}

impl OpacClient {
    pub fn new(sources: &[OpacSource]) -> Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(REQUEST_TIMEOUT_SECS))
            .redirect(reqwest::redirect::Policy::limited(5))
            .user_agent(
                "Mozilla/5.0 (compatible; LLibrary/0.1; +https://github.com/GGflyJean/LLibrary)",
            )
            .build()
            .context("创建 OPAC HTTP 客户端失败")?;
        let limiters = sources
            .iter()
            .map(|source| {
                (
                    source.id.clone(),
                    Arc::new(SourceLimiter::new(source.delay_ms)),
                )
            })
            .collect();
        Ok(Self { http, limiters })
    }

    pub async fn lookup(&self, source: &OpacSource, isbn: &str) -> Result<Option<OpacHit>> {
        let encoded = url_encode(isbn);
        let url = source.url.replace("{isbn}", &encoded);
        let page = self.fetch(source, &url).await?;
        if let Some(hit) = parse_clc_page(&page) {
            return Ok(Some(hit));
        }
        if let Some(detail) = find_detail_url(&page, &url) {
            if detail != url {
                let detail_page = self.fetch(source, &detail).await?;
                if let Some(hit) = parse_clc_page(&detail_page) {
                    return Ok(Some(hit));
                }
            }
        }
        if let Some(frame) = find_frame_url(&page, &url) {
            if frame != url {
                let frame_page = self.fetch(source, &frame).await?;
                if let Some(hit) = parse_clc_page(&frame_page) {
                    return Ok(Some(hit));
                }
                if let Some(detail) = find_detail_url(&frame_page, &frame) {
                    if detail != frame && detail != url {
                        let detail_page = self.fetch(source, &detail).await?;
                        if let Some(hit) = parse_clc_page(&detail_page) {
                            return Ok(Some(hit));
                        }
                    }
                }
            }
        }
        Ok(None)
    }

    async fn fetch(&self, source: &OpacSource, url: &str) -> Result<String> {
        let limiter = self
            .limiters
            .get(&source.id)
            .with_context(|| format!("OPAC 源 {} 未初始化限速器", source.id))?;
        let _permit = limiter.acquire().await;
        let response = self
            .http
            .get(url)
            .header(
                reqwest::header::ACCEPT,
                "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
            )
            .header(reqwest::header::ACCEPT_LANGUAGE, "zh-CN,zh;q=0.9,en;q=0.6")
            .send()
            .await
            .with_context(|| format!("请求 {} 失败", source.name))?;
        let status = response.status();
        if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            bail!("{} 返回 HTTP 429（被限流）", source.name);
        }
        if status == reqwest::StatusCode::FORBIDDEN {
            bail!("{} 返回 HTTP 403（拒绝访问）", source.name);
        }
        if !status.is_success() {
            bail!("{} 返回 HTTP {}", source.name, status);
        }
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_string();
        let bytes = response
            .bytes()
            .await
            .with_context(|| format!("读取 {} 响应失败", source.name))?;
        let text = decode_body(&bytes, &content_type);
        if looks_blocked(&text) {
            bail!("{} 返回验证码/反爬页面", source.name);
        }
        Ok(text)
    }
}

fn url_encode(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

fn decode_body(bytes: &[u8], content_type: &str) -> String {
    if let Some(label) = charset_from_content_type(content_type) {
        if let Some(encoding) = encoding_rs::Encoding::for_label(label.as_bytes()) {
            let (text, _, _) = encoding.decode(bytes);
            return text.into_owned();
        }
    }
    if let Some(label) = sniff_html_charset(bytes) {
        if let Some(encoding) = encoding_rs::Encoding::for_label(label.as_bytes()) {
            let (text, _, _) = encoding.decode(bytes);
            return text.into_owned();
        }
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_string();
    }
    let (text, _, _) = encoding_rs::GB18030.decode(bytes);
    text.into_owned()
}

fn charset_from_content_type(content_type: &str) -> Option<&str> {
    content_type.split(';').find_map(|part| {
        let part = part.trim();
        part.strip_prefix("charset=")
            .or_else(|| part.strip_prefix("Charset="))
            .map(|value| value.trim_matches(['"', '\'']))
    })
}

fn sniff_html_charset(bytes: &[u8]) -> Option<String> {
    let head = &bytes[..bytes.len().min(2048)];
    let text = String::from_utf8_lossy(head).to_ascii_lowercase();
    let index = text.find("charset")?;
    let rest = text[index + "charset".len()..].trim_start();
    let rest = rest.strip_prefix('=')?.trim_start();
    let quote = rest.chars().next()?;
    if quote == '"' || quote == '\'' {
        let rest = &rest[quote.len_utf8()..];
        let end = rest.find(quote)?;
        Some(rest[..end].to_string())
    } else {
        let end = rest
            .find(|character: char| {
                character.is_whitespace() || matches!(character, ';' | '"' | '\'' | '>')
            })
            .unwrap_or(rest.len());
        Some(rest[..end].to_string())
    }
}

fn looks_blocked(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        "captcha",
        "cf-chl",
        "just a moment",
        "验证码",
        "人机验证",
        "安全验证",
        "访问过于频繁",
        "请求过于频繁",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}

pub fn parse_clc_page(html: &str) -> Option<OpacHit> {
    let text = html_to_text(html);
    for pattern in clc_patterns() {
        for captures in pattern.captures_iter(&text) {
            let Some(raw_code) = captures.name("code") else {
                continue;
            };
            let Some(code) = clc::normalize_code(raw_code.as_str()) else {
                continue;
            };
            let label = captures
                .name("label")
                .map(|value| clean_label(value.as_str()))
                .unwrap_or_default();
            return Some(OpacHit { code, label });
        }
    }
    None
}

fn clean_label(value: &str) -> String {
    let value = value.trim().trim_matches(|character: char| {
        matches!(character, ':' | '：' | ',' | '，' | ';' | '；' | '|' | '\t')
    });
    if value.chars().count() > 40 {
        value.chars().take(40).collect()
    } else {
        value.to_string()
    }
}

fn clc_patterns() -> &'static [Regex] {
    static PATTERNS: OnceLock<Vec<Regex>> = OnceLock::new();
    PATTERNS.get_or_init(|| {
        vec![
            Regex::new(
                r"(?i)(?:中图法?分类号?|中图分类号?|分类号|CLC|Chinese\s+Library\s+Classification)\s*[:：=\-\(\)（）]*\s*(?P<code>[A-Za-z]{1,2}\s*\d{1,4}(?:(?:\.|-)\s*\d+)?)(?:\s*(?P<label>[\p{Han}]{1,20}))?",
            )
            .expect("CLC 分类号正则"),
            Regex::new(
                r"(?i)\b(?:686|690)\b(?:\$[A-Za-z]|[^A-Za-z]){0,20}(?P<code>[A-Za-z]{1,2}\s*\d{1,4}(?:(?:\.|-)\s*\d+)?)(?:\s*(?P<label>[\p{Han}]{1,20}))?",
            )
            .expect("MARC 686/690 正则"),
        ]
    })
}

fn html_to_text(html: &str) -> String {
    let text = script_style_regex().replace_all(html, " ");
    let text = tag_regex().replace_all(&text, " ");
    let text = decode_entities(&text);
    whitespace_regex().replace_all(&text, " ").into_owned()
}

fn script_style_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?is)<(script|style)\b[^>]*>.*?</\s*(?:script|style)\s*>")
            .expect("script/style 正则")
    })
}

fn tag_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?s)<[^>]+>").expect("HTML 标签正则"))
}

fn whitespace_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\s+").expect("空白正则"))
}

fn decode_entities(value: &str) -> String {
    let value = value
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'");
    numeric_entity_regex()
        .replace_all(&value, |captures: &regex::Captures<'_>| {
            let raw = captures.get(1).map(|value| value.as_str()).unwrap_or("");
            let code = if let Some(hex) = raw.strip_prefix("#x").or_else(|| raw.strip_prefix("#X"))
            {
                u32::from_str_radix(hex, 16).ok()
            } else if let Some(decimal) = raw.strip_prefix('#') {
                decimal.parse().ok()
            } else {
                None
            };
            code.and_then(char::from_u32)
                .map(|character| character.to_string())
                .unwrap_or_default()
        })
        .into_owned()
}

fn numeric_entity_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"&(#x?[0-9A-Fa-f]+);").expect("HTML 实体正则"))
}

pub fn find_detail_url(html: &str, base: &str) -> Option<String> {
    let base = url::Url::parse(base).ok()?;
    for captures in detail_href_regex().captures_iter(html) {
        let Some(href) = captures.get(1) else {
            continue;
        };
        let href = href.as_str().trim();
        if href.is_empty() || href.starts_with('#') || href.starts_with("javascript:") {
            continue;
        }
        let Ok(url) = base.join(href) else {
            continue;
        };
        if url.host_str() != base.host_str() {
            continue;
        }
        return Some(url.to_string());
    }
    None
}

pub fn find_frame_url(html: &str, base: &str) -> Option<String> {
    let base = url::Url::parse(base).ok()?;
    for captures in frame_href_regex().captures_iter(html) {
        let Some(href) = captures.get(1) else {
            continue;
        };
        let href = href.as_str().trim();
        if href.is_empty() || href.starts_with('#') || href.starts_with("javascript:") {
            continue;
        }
        let Ok(url) = base.join(href) else {
            continue;
        };
        if url.host_str() != base.host_str() {
            continue;
        }
        return Some(url.to_string());
    }
    None
}

fn frame_href_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?is)<(?:frame|iframe)\b[^>]*\bsrc\s*=\s*["']([^"']+)["']"#)
            .expect("frame 链接正则")
    })
}

fn detail_href_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r#"(?is)href\s*=\s*["']([^"']*(?:func=full-set-set|func=full|full-record)[^"']*)["']"#,
        )
        .expect("详情链接正则")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_labeled_clc_from_table() {
        let hit = parse_clc_page("<table><tr><td>中图法分类号</td><td>I247.5</td></tr></table>")
            .expect("clc");
        assert_eq!(hit.code, "I247.5");
    }

    #[test]
    fn parses_marc_686_and_label() {
        let hit = parse_clc_page("<p>686 I247.5 长篇小说</p>").expect("clc");
        assert_eq!(hit.code, "I247.5");
        assert!(hit.label.starts_with("长篇小说"));
    }

    #[test]
    fn parses_marc_subfield_and_spaced_code() {
        let hit = parse_clc_page("<p>686 ##$aI 247.5 长篇小说</p>").expect("clc");
        assert_eq!(hit.code, "I247.5");
    }

    #[test]
    fn ignores_isbn_pages_without_classification() {
        assert!(parse_clc_page("<p>ISBN 978-7-5598-3817-9</p>").is_none());
    }

    #[test]
    fn resolves_relative_detail_link() {
        let html = r#"<a href="F?func=full-set-set&set_number=1">详细</a>"#;
        let url = find_detail_url(
            html,
            "https://opac.nlc.cn/F?func=find-b&find_code=ISBN&request=1",
        )
        .expect("detail");
        assert!(url.starts_with("https://opac.nlc.cn/F?func=full-set-set"));
    }

    #[test]
    fn resolves_frame_link() {
        let html = r#"<frameset><frame src="/F/abc"></frameset>"#;
        let url = find_frame_url(html, "https://opac.nlc.cn/F?func=find-b").expect("frame");
        assert_eq!(url, "https://opac.nlc.cn/F/abc");
    }

    #[test]
    fn default_sources_have_placeholder_and_unique_ids() {
        let sources = default_sources();
        assert!(sources.len() >= 3);
        let mut ids = std::collections::HashSet::new();
        for source in sources {
            assert!(source.url.contains("{isbn}"));
            assert!(ids.insert(source.id));
        }
    }

    #[test]
    fn decodes_gbk_page() {
        let (bytes, _, _) = encoding_rs::GB18030.encode("中图法分类号：K825.6");
        let text = decode_body(&bytes, "text/html; charset=gbk");
        assert!(text.contains("K825.6"));
    }
}
