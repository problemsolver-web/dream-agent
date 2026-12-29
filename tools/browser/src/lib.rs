//! `dream-browser` — Layer 5 browser automation (System 8, Phase 4).
//!
//! Two drivers, chosen at runtime and never faked:
//!
//! * **HTTP-DOM driver** (always available): fetches a page with
//!   `dream-http`, parses the DOM (title, links, forms, element
//!   presence), fills form fields in the page model and submits
//!   forms over HTTP. Real structured automation for pages that do
//!   not need JavaScript.
//! * **Chromium driver** (when a `chromium` / `google-chrome` binary
//!   is installed): headless Chromium via its CLI — `--dump-dom` for
//!   the rendered DOM (JavaScript executed) and `--screenshot` for a
//!   real PNG screenshot.
//!
//! What is **not** here (STUB, labelled everywhere): clicking and
//! typing inside a Chromium-rendered page. That needs the Chrome
//! DevTools Protocol (a WebSocket client), which is a Phase 4
//! follow-up, not this release. `click`/`type` on the Chromium
//! driver fail with a clear message instead of pretending to work.
//! Likewise there is no Playwright dependency: Playwright is not
//! installed in the dev VM, so the driver layer is built on tools
//! that actually exist here.
//!
//! Safety: every browser action is a Layer 5 tool and goes through
//! the Layer 6 permission engine (`Category::Browser`) in
//! `dream-tools` before any of this code runs. Credentials for login
//! workflows come only from environment variables named by the
//! caller; they are never logged, never written to the action
//! history, and never appear in output.

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command as StdCommand;
use std::sync::{Mutex, OnceLock};

/// Find an executable on `PATH`. `None` when it is not installed.
pub fn which(cmd: &str) -> Option<PathBuf> {
    let path = std::env::var("PATH").unwrap_or_default();
    for dir in path.split(':') {
        if dir.is_empty() {
            continue;
        }
        let candidate = PathBuf::from(dir).join(cmd);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Locate a Chromium/Chrome binary, if one is installed.
pub fn detect_chromium() -> Option<PathBuf> {
    for name in [
        "chromium",
        "chromium-browser",
        "google-chrome",
        "google-chrome-stable",
    ] {
        if let Some(p) = which(name) {
            return Some(p);
        }
    }
    None
}

/// Which driver served a tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DriverKind {
    HttpDom,
    Chromium,
}

impl DriverKind {
    pub fn as_str(self) -> &'static str {
        match self {
            DriverKind::HttpDom => "http-dom",
            DriverKind::Chromium => "chromium",
        }
    }
}

/// One parsed HTML tag: name, attributes and the text that follows
/// it up to the next `<`.
#[derive(Debug, Clone)]
pub struct Tag {
    pub name: String,
    pub attrs: Vec<(String, String)>,
    /// Text content immediately after this tag (for links/buttons).
    pub text: String,
}

impl Tag {
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn has_class(&self, class: &str) -> bool {
        self.attr("class")
            .map(|c| c.split_whitespace().any(|t| t == class))
            .unwrap_or(false)
    }
}

/// Scan raw HTML into tags. Deliberately small: no external HTML
/// parser is available in this workspace, and the pages we automate
/// (forms, links, headings) do not need a full parser.
pub fn parse_tags(html: &str) -> Vec<Tag> {
    let mut tags = Vec::new();
    let bytes = html.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        // Skip comments, doctype, closing tags, processing instructions.
        if i + 1 < bytes.len()
            && (bytes[i + 1] == b'!' || bytes[i + 1] == b'/' || bytes[i + 1] == b'?')
        {
            i += 1;
            continue;
        }
        let start = i;
        let mut j = i + 1;
        let mut in_quote: Option<u8> = None;
        while j < bytes.len() {
            match (bytes[j], in_quote) {
                (b'"', None) => in_quote = Some(b'"'),
                (b'\'', None) => in_quote = Some(b'\''),
                (b'"', Some(b'"')) | (b'\'', Some(b'\'')) => in_quote = None,
                (b'>', None) => break,
                _ => {}
            }
            j += 1;
        }
        if j >= bytes.len() {
            break;
        }
        let raw = &html[start + 1..j];
        let mut parts = raw
            .trim_end_matches('/')
            .trim()
            .splitn(2, |c: char| c.is_whitespace());
        let name = parts.next().unwrap_or("").to_ascii_lowercase();
        let attr_text = parts.next().unwrap_or("");
        let attrs = parse_attrs(attr_text);
        // Text right after the tag, up to the next '<'.
        let mut text = String::new();
        let mut k = j + 1;
        while k < bytes.len() && bytes[k] != b'<' {
            text.push(bytes[k] as char);
            k += 1;
        }
        if !name.is_empty() {
            tags.push(Tag {
                name,
                attrs,
                text: text.trim().to_string(),
            });
        }
        i = j + 1;
    }
    tags
}

fn parse_attrs(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i] as char).is_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let name_start = i;
        while i < bytes.len()
            && !(bytes[i] as char).is_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'/'
        {
            i += 1;
        }
        let name = text[name_start..i].to_ascii_lowercase();
        while i < bytes.len() && (bytes[i] as char).is_whitespace() {
            i += 1;
        }
        let mut value = String::new();
        if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && (bytes[i] as char).is_whitespace() {
                i += 1;
            }
            if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let q = bytes[i];
                i += 1;
                let v_start = i;
                while i < bytes.len() && bytes[i] != q {
                    i += 1;
                }
                value = text[v_start..i].to_string();
                if i < bytes.len() {
                    i += 1;
                }
            } else {
                let v_start = i;
                while i < bytes.len() && !(bytes[i] as char).is_whitespace() && bytes[i] != b'>' {
                    i += 1;
                }
                value = text[v_start..i].to_string();
            }
        }
        if !name.is_empty() {
            out.push((name, value));
        }
    }
    out
}

/// A parsed CSS-ish selector: `tag`, `#id`, `.class`, `tag#id`,
/// `tag.class`, `[name="x"]`, `tag[attr="x"]`. Anything else is
/// rejected rather than silently mis-matched.
#[derive(Debug, Clone, Default)]
pub struct Selector {
    pub tag: Option<String>,
    pub id: Option<String>,
    pub class: Option<String>,
    pub attr: Option<(String, String)>,
}

pub fn parse_selector(s: &str) -> Result<Selector> {
    let s = s.trim();
    if s.is_empty() {
        return Err(anyhow!("empty selector"));
    }
    let mut sel = Selector::default();
    let mut rest = s;
    if let Some(idx) = rest.find('[') {
        let attr_part = &rest[idx..];
        if !attr_part.ends_with(']') {
            return Err(anyhow!("malformed selector '{}': unclosed [", s));
        }
        let inner = &attr_part[1..attr_part.len() - 1];
        let (k, v) = inner
            .split_once('=')
            .ok_or_else(|| anyhow!("malformed selector '{}': attribute needs =", s))?;
        sel.attr = Some((
            k.trim().to_ascii_lowercase(),
            v.trim().trim_matches(|c| c == '"' || c == '\'').to_string(),
        ));
        rest = &rest[..idx];
    }
    if let Some(idx) = rest.find('#') {
        sel.id = Some(rest[idx + 1..].to_string());
        rest = &rest[..idx];
    }
    if let Some(idx) = rest.find('.') {
        sel.class = Some(rest[idx + 1..].to_string());
        rest = &rest[..idx];
    }
    if !rest.is_empty() {
        sel.tag = Some(rest.to_ascii_lowercase());
    }
    if sel.tag.is_none() && sel.id.is_none() && sel.class.is_none() && sel.attr.is_none() {
        return Err(anyhow!("malformed selector '{}'", s));
    }
    Ok(sel)
}

impl Selector {
    pub fn matches(&self, tag: &Tag) -> bool {
        if let Some(t) = &self.tag {
            if tag.name != *t {
                return false;
            }
        }
        if let Some(id) = &self.id {
            if tag.attr("id") != Some(id.as_str()) {
                return false;
            }
        }
        if let Some(class) = &self.class {
            if !tag.has_class(class) {
                return false;
            }
        }
        if let Some((k, v)) = &self.attr {
            if tag.attr(k) != Some(v.as_str()) {
                return false;
            }
        }
        true
    }
}

/// True when any element in `html` matches `selector`.
pub fn element_present(html: &str, selector: &str) -> Result<bool> {
    let sel = parse_selector(selector)?;
    Ok(parse_tags(html).iter().any(|t| sel.matches(t)))
}

pub fn parse_title(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let start = lower.find("<title>")? + "<title>".len();
    let end = lower[start..].find("</title>")? + start;
    let title = html[start..end].trim().to_string();
    if title.is_empty() {
        None
    } else {
        Some(title)
    }
}

/// Plain text of a page: tags stripped, whitespace collapsed.
pub fn extract_text(html: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                out.push(' ');
            }
            _ => {
                if !in_tag {
                    out.push(c);
                }
            }
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Links on a page: (href, link text).
pub fn parse_links(html: &str) -> Vec<(String, String)> {
    parse_tags(html)
        .iter()
        .filter(|t| t.name == "a")
        .filter_map(|t| t.attr("href").map(|h| (h.to_string(), t.text.clone())))
        .collect()
}

/// One form field.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Field {
    pub name: String,
    pub input_type: String,
    pub value: String,
}

/// One form on a page.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Form {
    pub action: String,
    pub method: String,
    pub fields: Vec<Field>,
}

/// Parse all `<form>` blocks. Field values come from `value`
/// attributes; values typed by the agent live in the tab's
/// `filled` map and override these at submit time.
pub fn parse_forms(html: &str) -> Vec<Form> {
    let tags = parse_tags(html);
    let mut forms = Vec::new();
    let mut current: Option<Form> = None;
    for tag in &tags {
        match tag.name.as_str() {
            "form" => {
                if let Some(f) = current.take() {
                    forms.push(f);
                }
                current = Some(Form {
                    action: tag.attr("action").unwrap_or("").to_string(),
                    method: tag.attr("method").unwrap_or("get").to_ascii_lowercase(),
                    fields: Vec::new(),
                });
            }
            "input" | "textarea" | "select" => {
                if let Some(f) = current.as_mut() {
                    if let Some(name) = tag.attr("name") {
                        f.fields.push(Field {
                            name: name.to_string(),
                            input_type: tag
                                .attr("type")
                                .unwrap_or(if tag.name == "textarea" {
                                    "textarea"
                                } else {
                                    "text"
                                })
                                .to_string(),
                            value: tag.attr("value").unwrap_or("").to_string(),
                        });
                    }
                }
            }
            _ => {}
        }
    }
    if let Some(f) = current.take() {
        forms.push(f);
    }
    forms
}

/// Validate a URL the browser may navigate to: http/https only
/// (never `file://`, `javascript:`, or a leading-dash string that
/// Chromium would parse as a switch), and never a cloud-metadata /
/// link-local endpoint. Localhost stays allowed — testing a local
/// dev server is this tool's job — but metadata services are not a
/// dev server.
pub fn validate_browser_url(url: &str) -> Result<()> {
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
        .ok_or_else(|| anyhow!("browser only opens http:// and https:// URLs, refusing: {url}"))?;
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(anyhow!("malformed URL: {url}"));
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let hostport = authority.split('@').next_back().unwrap_or("");
    let host = if let Some(r) = hostport.strip_prefix('[') {
        r.split(']').next().unwrap_or("")
    } else {
        hostport.split(':').next().unwrap_or(hostport)
    }
    .to_ascii_lowercase();
    if host.is_empty() {
        return Err(anyhow!("URL has no host: {url}"));
    }
    let metadata = host == "metadata.google.internal"
        || host == "169.254.169.254"
        || host == "100.100.100.200"
        || host == "fd00:ec2::254"
        || host.starts_with("169.254.")
        || host.starts_with("fe80:");
    if metadata {
        return Err(anyhow!(
            "refusing to open link-local/metadata address: {host}"
        ));
    }
    Ok(())
}

/// Resolve a relative link against a base URL (minimal, no URL crate).
pub fn resolve_url(base: &str, rel: &str) -> String {
    if let Some(rest) = rel.strip_prefix("//") {
        let scheme = base.split("://").next().unwrap_or("https");
        return format!("{scheme}://{rest}");
    }
    if rel.contains("://") || rel.starts_with("javascript:") || rel.starts_with("data:") {
        // Absolute/other-scheme: returned as-is; validate_browser_url
        // refuses anything that is not http/https at navigation time.
        return rel.to_string();
    }
    if rel.starts_with('/') {
        if let Some(scheme_end) = base.find("://") {
            let rest = &base[scheme_end + 3..];
            let host_end = rest.find('/').unwrap_or(rest.len());
            return format!("{}{}", &base[..scheme_end + 3 + host_end], rel);
        }
        return rel.to_string();
    }
    let base_dir = match base.rfind('/') {
        Some(idx) if idx > 8 => &base[..idx + 1],
        _ => base,
    };
    format!("{}{}", base_dir, rel)
}

fn url_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

/// One entry in the browser action history. `detail` never contains
/// credentials — login actions record only the field names.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActionRecord {
    pub ts_unix: u64,
    pub action: String,
    pub target: String,
    pub success: bool,
    pub detail: String,
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// One browser tab.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Tab {
    pub id: String,
    pub url: String,
    pub title: Option<String>,
    pub driver: DriverKind,
    /// Values typed into form fields (field name -> value). Values
    /// are kept in memory only and never written to history.
    #[serde(default, skip_serializing)]
    pub filled: HashMap<String, String>,
    /// Raw HTML of the current page (not serialised: can be large).
    #[serde(skip)]
    pub html: String,
}

/// A multi-tab browser session. Tabs survive across CLI invocations
/// through `save`/`load` (URLs + titles; pages are re-fetched on
/// next use, so a saved tab is never trusted as current).
#[derive(Debug, Default)]
pub struct BrowserSession {
    pub tabs: Vec<Tab>,
    pub current: usize,
    pub downloads_dir: PathBuf,
    pub history: Vec<ActionRecord>,
    /// Workspace root local files are confined to (set when a local
    /// page is opened through the confined path).
    pub local_root: Option<PathBuf>,
    /// Force a driver instead of auto-detecting (tests, embeddings).
    pub driver_override: Option<DriverKind>,
}

impl BrowserSession {
    pub fn new(downloads_dir: PathBuf) -> Self {
        Self {
            tabs: Vec::new(),
            current: 0,
            downloads_dir,
            history: Vec::new(),
            local_root: None,
            driver_override: None,
        }
    }

    pub fn with_driver(downloads_dir: PathBuf, driver: DriverKind) -> Self {
        Self {
            driver_override: Some(driver),
            ..Self::new(downloads_dir)
        }
    }

    pub fn preferred_driver() -> DriverKind {
        // Explicit override (CI, embeddings): DREAM_BROWSER_DRIVER=
        // http-dom|chromium. Auto-detection otherwise prefers
        // Chromium where present — whose click/type are stubs, so
        // environments that need DOM interaction must opt out.
        match std::env::var("DREAM_BROWSER_DRIVER").ok().as_deref() {
            Some("http-dom") => return DriverKind::HttpDom,
            Some("chromium") => return DriverKind::Chromium,
            _ => {}
        }
        if detect_chromium().is_some() {
            DriverKind::Chromium
        } else {
            DriverKind::HttpDom
        }
    }

    fn record(&mut self, action: &str, target: &str, success: bool, detail: &str) {
        // Never persist query strings: they routinely carry tokens.
        let target = if target.contains("://") {
            target.split(['?', '#']).next().unwrap_or(target)
        } else {
            target
        };
        self.history.push(ActionRecord {
            ts_unix: now_unix(),
            action: action.to_string(),
            target: target.to_string(),
            success,
            detail: detail.to_string(),
        });
    }

    pub fn current_tab(&self) -> Option<&Tab> {
        self.tabs.get(self.current)
    }

    /// Fetch a URL's HTML with the given driver. http/https only —
    /// local files go through `verify_local_page`, which confines
    /// them to the workspace first.
    pub fn fetch(url: &str, driver: DriverKind) -> Result<(String, DriverKind)> {
        validate_browser_url(url)?;
        match driver {
            DriverKind::HttpDom => {
                let body = dream_http::get_string(url, "dream-agent/1.0.1 (browser)")
                    .with_context(|| format!("fetching {}", url))?;
                Ok((body, DriverKind::HttpDom))
            }
            DriverKind::Chromium => {
                let bin = detect_chromium().ok_or_else(|| {
                    anyhow!("chromium driver requested but no chromium binary is installed")
                })?;
                let out = StdCommand::new(&bin)
                    .args([
                        "--headless=new",
                        "--disable-gpu",
                        "--no-sandbox",
                        "--virtual-time-budget=8000",
                        "--dump-dom",
                        url,
                    ])
                    .output()
                    .with_context(|| "running headless chromium")?;
                if !out.status.success() {
                    return Err(anyhow!(
                        "chromium --dump-dom failed for {}: {}",
                        url,
                        String::from_utf8_lossy(&out.stderr).trim()
                    ));
                }
                Ok((
                    String::from_utf8_lossy(&out.stdout).to_string(),
                    DriverKind::Chromium,
                ))
            }
        }
    }

    /// Open a URL in a new tab (or reuse the current empty one).
    /// Driver: Chromium when installed (rendered DOM), else HTTP-DOM.
    pub fn open(&mut self, url: &str) -> Result<&Tab> {
        let driver = self.driver_override.unwrap_or_else(Self::preferred_driver);
        let (html, used) = Self::fetch(url, driver)?;
        let title = parse_title(&html);
        let tab = Tab {
            id: format!("tab-{}", self.tabs.len() + 1),
            url: url.to_string(),
            title,
            driver: used,
            filled: HashMap::new(),
            html,
        };
        let detail = format!("driver={} title={:?}", used.as_str(), tab.title);
        self.tabs.push(tab);
        self.current = self.tabs.len() - 1;
        self.record("open", url, true, &detail);
        Ok(&self.tabs[self.current])
    }

    /// Re-fetch the current tab with a different driver (used by
    /// the recovery path in `dream-tools`: a Chromium STUB failure
    /// retries with the HTTP-DOM driver, and vice versa).
    pub fn refetch_with(&mut self, driver: DriverKind) -> Result<()> {
        if self.tabs.is_empty() {
            return Err(anyhow!("no tabs open"));
        }
        let url = self.tabs[self.current].url.clone();
        let (html, used) = Self::fetch(&url, driver)?;
        let tab = &mut self.tabs[self.current];
        tab.html = html;
        tab.title = parse_title(&tab.html);
        tab.driver = used;
        tab.filled.clear();
        Ok(())
    }

    /// Re-fetch the current tab (used after loading a saved session).
    pub fn refresh_current(&mut self) -> Result<()> {
        if self.tabs.is_empty() {
            return Err(anyhow!("no tabs open"));
        }
        let url = self.tabs[self.current].url.clone();
        let driver = self.tabs[self.current].driver;
        let (html, used) = Self::fetch(&url, driver)?;
        let tab = &mut self.tabs[self.current];
        tab.html = html;
        tab.title = parse_title(&tab.html);
        tab.driver = used;
        tab.filled.clear();
        Ok(())
    }

    /// Click an element. HTTP-DOM driver: follows links and submits
    /// forms. Chromium driver: STUB — headless-CLI Chromium cannot
    /// click; that needs the Chrome DevTools Protocol (not in this
    /// release). Fails honestly instead of pretending.
    pub fn click(&mut self, selector: &str) -> Result<String> {
        if self.tabs.is_empty() {
            return Err(anyhow!("no tabs open — `dream browser open <url>` first"));
        }
        let driver = self.tabs[self.current].driver;
        if driver == DriverKind::Chromium {
            self.record("click", selector, false, "STUB: chromium click needs CDP");
            return Err(anyhow!(
                "click is a STUB on the chromium driver: headless-CLI Chromium cannot click elements (needs Chrome DevTools Protocol, not implemented in Phase 4). Use a page whose links/forms work with the http-dom driver, or navigate directly with `dream browser open <url>`."
            ));
        }
        let html = self.tabs[self.current].html.clone();
        let url = self.tabs[self.current].url.clone();
        let sel = parse_selector(selector)?;
        let tags = parse_tags(&html);
        // Link click: first matching <a href>.
        if let Some(a) = tags
            .iter()
            .find(|t| t.name == "a" && sel.matches(t) && t.attr("href").is_some())
        {
            let href = a.attr("href").unwrap().to_string();
            let target = resolve_url(&url, &href);
            self.record("click", selector, true, &format!("link -> {}", target));
            if let Some(path) = target.strip_prefix("file://") {
                // Local-page navigation stays inside the confined root.
                let root = self.local_root.clone().ok_or_else(|| {
                    anyhow!("refusing to follow a file:// link without a confined workspace root")
                })?;
                let canon = Path::new(path)
                    .canonicalize()
                    .with_context(|| format!("link target {path} does not exist"))?;
                if !canon.starts_with(&root) {
                    return Err(anyhow!(
                        "refusing to follow link outside the workspace: {target}"
                    ));
                }
                self.open_local_file(&canon, &root)?;
            } else {
                self.open(&target)?;
            }
            return Ok(format!("clicked link -> {}", target));
        }
        // Submit button: find a form whose submit element matches.
        let forms = parse_forms(&html);
        for (idx, form) in forms.iter().enumerate() {
            let has_submit = tags.iter().any(|t| {
                (t.name == "button" || (t.name == "input" && t.attr("type") == Some("submit")))
                    && sel.matches(t)
            });
            if has_submit {
                let out = self.submit_form(idx, form)?;
                self.record("click", selector, true, "form submitted");
                return Ok(out);
            }
        }
        self.record(
            "click",
            selector,
            false,
            "no matching link or submit button",
        );
        Err(anyhow!(
            "no clickable link or submit button matches '{}' on {}",
            selector,
            url
        ))
    }

    /// Type text into a form field (HTTP-DOM driver: stored in the
    /// tab's form model until the form is submitted).
    pub fn type_text(&mut self, selector: &str, text: &str) -> Result<String> {
        if self.tabs.is_empty() {
            return Err(anyhow!("no tabs open — `dream browser open <url>` first"));
        }
        let driver = self.tabs[self.current].driver;
        if driver == DriverKind::Chromium {
            self.record("type", selector, false, "STUB: chromium typing needs CDP");
            return Err(anyhow!(
                "type is a STUB on the chromium driver: headless-CLI Chromium cannot type into fields (needs Chrome DevTools Protocol, not implemented in Phase 4)."
            ));
        }
        let html = self.tabs[self.current].html.clone();
        let sel = parse_selector(selector)?;
        let tags = parse_tags(&html);
        let field = tags.iter().find(|t| {
            (t.name == "input" || t.name == "textarea" || t.name == "select")
                && sel.matches(t)
                && t.attr("name").is_some()
        });
        let Some(field) = field else {
            self.record("type", selector, false, "no matching field");
            return Err(anyhow!(
                "no input/textarea/select field matches '{}' on this page",
                selector
            ));
        };
        let name = field.attr("name").unwrap().to_string();
        self.tabs[self.current]
            .filled
            .insert(name.clone(), text.to_string());
        self.record("type", selector, true, &format!("field '{}' filled", name));
        Ok(format!("typed into field '{}'", name))
    }

    /// Submit form `idx` of the current page, using typed values
    /// (which override the form's default values).
    fn submit_form(&mut self, idx: usize, form: &Form) -> Result<String> {
        let url = self.tabs[self.current].url.clone();
        let filled = self.tabs[self.current].filled.clone();
        let target = resolve_url(
            &url,
            if form.action.is_empty() {
                &url
            } else {
                &form.action
            },
        );
        validate_browser_url(&target)?;
        if form.method != "post" && form.fields.iter().any(|f| f.input_type == "password") {
            return Err(anyhow!(
                "refusing to submit a password field via GET (it would leak into the URL/history)"
            ));
        }
        let mut pairs: Vec<(String, String)> = Vec::new();
        for f in &form.fields {
            if f.input_type == "submit" {
                continue;
            }
            let value = filled
                .get(&f.name)
                .cloned()
                .unwrap_or_else(|| f.value.clone());
            pairs.push((f.name.clone(), value));
        }
        let body = if form.method == "post" {
            let agent = dream_http::agent_for(&target, 15);
            let refs: Vec<(&str, &str)> = pairs
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            let mut resp = agent
                .post(&target)
                .send_form(refs)
                .map_err(|e| anyhow!("form POST to {} failed: {}", target, e))?;
            let status = resp.status().as_u16();
            if status >= 400 {
                return Err(anyhow!("form POST to {} returned HTTP {}", target, status));
            }
            resp.body_mut()
                .read_to_string()
                .map_err(|e| anyhow!("reading form response failed: {}", e))?
        } else {
            let query = pairs
                .iter()
                .map(|(k, v)| format!("{}={}", url_encode(k), url_encode(v)))
                .collect::<Vec<_>>()
                .join("&");
            let get_url = if query.is_empty() {
                target.clone()
            } else if target.contains('?') {
                format!("{}&{}", target, query)
            } else {
                format!("{}?{}", target, query)
            };
            dream_http::get_string(&get_url, "dream-agent/1.0.1 (browser)")
                .with_context(|| format!("form GET to {}", target))?
        };
        let title = parse_title(&body);
        // Typed values (incl. passwords) do not outlive submission.
        self.tabs[self.current].filled.clear();
        let tab = Tab {
            id: format!("tab-{}", self.tabs.len() + 1),
            url: target.clone(),
            title,
            driver: DriverKind::HttpDom,
            filled: HashMap::new(),
            html: body,
        };
        self.tabs.push(tab);
        self.current = self.tabs.len() - 1;
        Ok(format!("form {} submitted -> {}", idx, target))
    }

    /// Log in: open `url`, fill the username/password fields with
    /// values read from the named environment variables, submit the
    /// form. Values are never logged or recorded.
    pub fn login(
        &mut self,
        url: &str,
        user_field: &str,
        pass_field: &str,
        user_env: &str,
        pass_env: &str,
    ) -> Result<String> {
        // The env-var names are caller-controlled: without an
        // allowlist, `pass_env=OPENAI_API_KEY` + an attacker login
        // form exfiltrates the provider key. Only login-shaped names
        // are accepted, and passwords only go to https or localhost.
        let name_ok = |n: &str| {
            !n.is_empty()
                && n.chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        };
        let user_up = user_env.to_ascii_uppercase();
        let pass_up = pass_env.to_ascii_uppercase();
        if !name_ok(user_env)
            || !name_ok(pass_env)
            || !(user_up.contains("USER") || user_up.contains("LOGIN") || user_up.contains("EMAIL"))
            || !pass_up.contains("PASS")
            || ["API_KEY", "TOKEN", "SECRET", "PRIVATE"]
                .iter()
                .any(|s| pass_up.contains(s) || user_up.contains(s))
        {
            return Err(anyhow!(
                "login: env var names must be login-shaped (e.g. SITE_USERNAME / SITE_PASSWORD); refusing {} / {}",
                user_env,
                pass_env
            ));
        }
        validate_browser_url(url)?;
        let host = url
            .split("://")
            .nth(1)
            .unwrap_or("")
            .split(['/', ':', '?'])
            .next()
            .unwrap_or("");
        if url.starts_with("http://") && !matches!(host, "localhost" | "127.0.0.1" | "[::1]") {
            return Err(anyhow!(
                "login: refusing to send a password over plain http to {host} (https or localhost only)"
            ));
        }
        let username = std::env::var(user_env)
            .map_err(|_| anyhow!("login: environment variable {} is not set", user_env))?;
        let password = std::env::var(pass_env)
            .map_err(|_| anyhow!("login: environment variable {} is not set", pass_env))?;
        self.open(url)?;
        let html = self.tabs[self.current].html.clone();
        let forms = parse_forms(&html);
        let Some((idx, _)) = forms
            .iter()
            .enumerate()
            .find(|(_, f)| f.fields.iter().any(|fld| fld.name == pass_field))
        else {
            self.record("login", url, false, "no password field found");
            return Err(anyhow!(
                "login: no form with a '{}' password field on {}",
                pass_field,
                url
            ));
        };
        self.tabs[self.current]
            .filled
            .insert(user_field.to_string(), username);
        self.tabs[self.current]
            .filled
            .insert(pass_field.to_string(), password);
        let form = forms[idx].clone();
        let out = self.submit_form(idx, &form)?;
        // The password value lives only in the (now replaced) tab's
        // filled map; the history entry records field names only.
        self.record(
            "login",
            url,
            true,
            &format!(
                "fields '{}' + '{}' submitted (values redacted)",
                user_field, pass_field
            ),
        );
        Ok(out)
    }

    /// Take a screenshot of the current tab. Real only with the
    /// Chromium driver; the HTTP-DOM driver has no renderer.
    pub fn screenshot(&mut self, out: &Path) -> Result<PathBuf> {
        if self.tabs.is_empty() {
            return Err(anyhow!("no tabs open — `dream browser open <url>` first"));
        }
        let (url, driver) = {
            let tab = &self.tabs[self.current];
            (tab.url.clone(), tab.driver)
        };
        if driver != DriverKind::Chromium {
            self.record("screenshot", &url, false, "no renderer on http-dom driver");
            return Err(anyhow!(
                "screenshot needs a real browser: no chromium binary is installed in this environment (http-dom driver has no renderer). Install chromium to enable screenshots."
            ));
        }
        let bin = detect_chromium().ok_or_else(|| anyhow!("chromium binary disappeared"))?;
        if let Some(parent) = out.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let run = StdCommand::new(&bin)
            .args([
                "--headless=new",
                "--disable-gpu",
                "--no-sandbox",
                "--hide-scrollbars",
                "--window-size=1280,800",
                "--virtual-time-budget=8000",
                &format!("--screenshot={}", out.display()),
                &url,
            ])
            .output()
            .with_context(|| "running headless chromium --screenshot")?;
        if !run.status.success() || !out.exists() {
            self.record("screenshot", &url, false, "chromium screenshot failed");
            return Err(anyhow!(
                "chromium screenshot failed: {}",
                String::from_utf8_lossy(&run.stderr).trim()
            ));
        }
        self.record(
            "screenshot",
            &url,
            true,
            &format!("saved {}", out.display()),
        );
        Ok(out.to_path_buf())
    }

    /// Open a workspace-confined local file. The caller must have
    /// canonicalised `path` and verified it is under `root`; link
    /// navigation from the page stays under the same root.
    pub fn open_local_file(&mut self, path: &Path, root: &Path) -> Result<&Tab> {
        let url = format!("file://{}", path.display());
        let want_chromium =
            self.driver_override.unwrap_or_else(Self::preferred_driver) == DriverKind::Chromium;
        let (html, driver) = match if want_chromium {
            detect_chromium()
        } else {
            None
        } {
            Some(bin) => {
                let out = StdCommand::new(&bin)
                    .args([
                        "--headless=new",
                        "--disable-gpu",
                        "--no-sandbox",
                        "--virtual-time-budget=8000",
                        "--dump-dom",
                        &url,
                    ])
                    .output()
                    .with_context(|| "running headless chromium")?;
                if out.status.success() {
                    (
                        String::from_utf8_lossy(&out.stdout).to_string(),
                        DriverKind::Chromium,
                    )
                } else {
                    (
                        std::fs::read_to_string(path)
                            .with_context(|| format!("reading local file {}", path.display()))?,
                        DriverKind::HttpDom,
                    )
                }
            }
            None => (
                std::fs::read_to_string(path)
                    .with_context(|| format!("reading local file {}", path.display()))?,
                DriverKind::HttpDom,
            ),
        };
        let title = parse_title(&html);
        self.local_root = Some(root.to_path_buf());
        self.tabs.push(Tab {
            id: format!("tab-{}", self.tabs.len() + 1),
            url: url.clone(),
            title,
            driver,
            filled: HashMap::new(),
            html,
        });
        self.current = self.tabs.len() - 1;
        self.record("open", &url, true, "local file (workspace-confined)");
        Ok(&self.tabs[self.current])
    }

    pub fn test_local_file(
        &mut self,
        path: &Path,
        root: &Path,
        expects: &[String],
    ) -> Result<WebsiteTest> {
        self.open_local_file(path, root)?;
        let url = format!("file://{}", path.display());
        self.test_current(&url, expects)
    }

    /// Website test: navigate, check the page loads, has a title,
    /// and contains each expected element. Returns a report; never
    /// invents a pass.
    pub fn test_url(&mut self, url: &str, expects: &[String]) -> Result<WebsiteTest> {
        self.open(url)?;
        self.test_current(url, expects)
    }

    fn test_current(&mut self, url: &str, expects: &[String]) -> Result<WebsiteTest> {
        let (title, driver, html) = {
            let tab = self.current_tab().expect("tab just opened");
            (tab.title.clone(), tab.driver, tab.html.clone())
        };
        let mut checks: Vec<(String, bool)> = Vec::new();
        checks.push(("page loads".to_string(), true));
        checks.push(("title present".to_string(), title.is_some()));
        for sel in expects {
            let present = element_present(&html, sel).unwrap_or(false);
            checks.push((format!("element '{}' present", sel), present));
        }
        let passed = checks.iter().all(|(_, ok)| *ok);
        self.record(
            "test",
            url,
            passed,
            &format!(
                "{} of {} checks passed",
                checks.iter().filter(|(_, ok)| *ok).count(),
                checks.len()
            ),
        );
        Ok(WebsiteTest {
            url: url.to_string(),
            title,
            driver,
            checks,
            passed,
        })
    }

    /// Save the session (tab URLs + titles + current index) so a
    /// later CLI invocation can resume it. Page HTML is not saved.
    pub fn save(&self, path: &Path) -> Result<()> {
        #[derive(Serialize)]
        struct SavedTab {
            url: String,
            title: Option<String>,
            driver: DriverKind,
        }
        #[derive(Serialize)]
        struct Saved {
            tabs: Vec<SavedTab>,
            current: usize,
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let saved = Saved {
            tabs: self
                .tabs
                .iter()
                .map(|t| SavedTab {
                    url: t.url.clone(),
                    title: t.title.clone(),
                    driver: t.driver,
                })
                .collect(),
            current: self.current,
        };
        std::fs::write(path, serde_json::to_string_pretty(&saved)?)?;
        Ok(())
    }

    /// Load a saved session. Tabs are marked stale (empty HTML) and
    /// re-fetched by `refresh_current` / the next action that needs
    /// page content.
    pub fn load(path: &Path, downloads_dir: PathBuf) -> Result<Self> {
        #[derive(Deserialize)]
        struct SavedTab {
            url: String,
            title: Option<String>,
            driver: DriverKind,
        }
        #[derive(Deserialize)]
        struct Saved {
            tabs: Vec<SavedTab>,
            current: usize,
        }
        let text = std::fs::read_to_string(path)?;
        let saved: Saved = serde_json::from_str(&text)?;
        let mut session = BrowserSession::new(downloads_dir);
        for (i, t) in saved.tabs.into_iter().enumerate() {
            session.tabs.push(Tab {
                id: format!("tab-{}", i + 1),
                url: t.url,
                title: t.title,
                driver: t.driver,
                filled: HashMap::new(),
                html: String::new(),
            });
        }
        session.current = saved.current.min(session.tabs.len().saturating_sub(1));
        Ok(session)
    }

    /// Append the action history (JSONL, credentials never present)
    /// to `path`.
    pub fn save_history(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut text = String::new();
        for r in &self.history {
            text.push_str(&serde_json::to_string(r)?);
            text.push('\n');
        }
        std::fs::write(path, text)?;
        Ok(())
    }
}

/// The process-wide browser session used by the tool registry, so
/// `browser_open` / `browser_click` / `browser_type` in one agent
/// run share tabs.
pub fn global_session() -> &'static Mutex<BrowserSession> {
    static SESSION: OnceLock<Mutex<BrowserSession>> = OnceLock::new();
    SESSION.get_or_init(|| {
        Mutex::new(BrowserSession::new(
            PathBuf::from(".dream-agent").join("downloads"),
        ))
    })
}

pub fn reset_global_session() {
    let mut session = global_session().lock().expect("browser session lock");
    *session = BrowserSession::new(PathBuf::from(".dream-agent").join("downloads"));
}

/// Result of `dream browser test` / the `browser_test` tool.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebsiteTest {
    pub url: String,
    pub title: Option<String>,
    pub driver: DriverKind,
    pub checks: Vec<(String, bool)>,
    pub passed: bool,
}

impl WebsiteTest {
    pub fn summary(&self) -> String {
        let mut out = format!(
            "website test: {} (driver: {})\n  title: {}\n",
            self.url,
            self.driver.as_str(),
            self.title.as_deref().unwrap_or("(none)")
        );
        for (name, ok) in &self.checks {
            out.push_str(&format!(
                "  [{}] {}\n",
                if *ok { "ok" } else { "FAIL" },
                name
            ));
        }
        out.push_str(if self.passed {
            "result: PASS"
        } else {
            "result: FAIL"
        });
        out
    }
}

/// Report from `verify_local_page`: the visual-verification loop
/// for a page the agent built (System 3).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifyReport {
    pub file: String,
    pub url: String,
    pub title: Option<String>,
    pub checks: Vec<(String, bool)>,
    pub screenshot: Option<PathBuf>,
    pub passed: bool,
    pub report_path: PathBuf,
}

impl VerifyReport {
    pub fn summary(&self) -> String {
        let mut out = format!("verify-page: {}\n  url: {}\n", self.file, self.url);
        out.push_str(&format!(
            "  title: {}\n",
            self.title.as_deref().unwrap_or("(none)")
        ));
        for (name, ok) in &self.checks {
            out.push_str(&format!(
                "  [{}] {}\n",
                if *ok { "ok" } else { "FAIL" },
                name
            ));
        }
        if let Some(shot) = &self.screenshot {
            out.push_str(&format!("  screenshot: {}\n", shot.display()));
        } else {
            out.push_str("  screenshot: unavailable (no chromium installed)\n");
        }
        out.push_str(&format!("  report: {}\n", self.report_path.display()));
        out.push_str(if self.passed {
            "result: PASS — page renders"
        } else {
            "result: FAIL — page did not verify; fix and re-run"
        });
        out
    }

    pub fn to_markdown(&self) -> String {
        let mut md = format!("# Page verification: {}\n\n", self.file);
        md.push_str(&format!("- URL: {}\n", self.url));
        md.push_str(&format!(
            "- Title: {}\n",
            self.title.as_deref().unwrap_or("(none)")
        ));
        md.push_str(&format!(
            "- Screenshot: {}\n\n",
            self.screenshot
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "unavailable (no chromium installed)".to_string())
        ));
        md.push_str("## Checks\n\n");
        for (name, ok) in &self.checks {
            md.push_str(&format!("- [{}] {}\n", if *ok { "x" } else { " " }, name));
        }
        md.push_str(&format!(
            "\n## Result\n\n{}\n",
            if self.passed { "PASS" } else { "FAIL" }
        ));
        md
    }
}

/// Visual verification loop: open a local HTML file the agent
/// built, check it renders (title + expected elements), screenshot
/// it when Chromium is available, and write a report. On failure
/// the alternate driver is tried once before giving up.
pub fn verify_local_page(
    workspace_root: &Path,
    file: &str,
    expects: &[String],
    shots_dir: &Path,
) -> Result<VerifyReport> {
    let root = workspace_root
        .canonicalize()
        .unwrap_or_else(|_| workspace_root.to_path_buf());
    let candidate = root.join(file);
    // Reject `..` escapes out of the workspace.
    let mut parts: Vec<std::path::Component> = Vec::new();
    for c in candidate.components() {
        match c {
            std::path::Component::ParentDir => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    let normalized: PathBuf = parts.iter().collect();
    if !normalized.starts_with(&root) {
        return Err(anyhow!("verify-page: path escapes the workspace: {}", file));
    }
    if !normalized.exists() {
        return Err(anyhow!("verify-page: no such file: {}", file));
    }
    // Canonical confinement: a symlink inside the workspace pointing
    // outside must not be verified/screenshot as a workspace page.
    let canonical = normalized
        .canonicalize()
        .with_context(|| format!("verify-page: cannot resolve {}", file))?;
    if !canonical.starts_with(&root) {
        return Err(anyhow!(
            "verify-page: path escapes the workspace via a symlink: {}",
            file
        ));
    }
    let normalized = canonical;
    let url = format!("file://{}", normalized.display());
    let mut session = BrowserSession::new(shots_dir.to_path_buf());
    session.open_local_file(&normalized, &root)?;
    let mut test = session.test_current(&url, expects)?;
    if !test.passed {
        let other = match session.current_tab().map(|t| t.driver) {
            Some(DriverKind::Chromium) => DriverKind::HttpDom,
            _ => DriverKind::Chromium,
        };
        if other == DriverKind::Chromium && detect_chromium().is_none() {
            // No second driver to try.
        } else if let Ok(html) = std::fs::read_to_string(&normalized) {
            let title = parse_title(&html);
            let mut checks: Vec<(String, bool)> = vec![
                ("page loads".to_string(), true),
                ("title present".to_string(), title.is_some()),
            ];
            for sel in expects {
                checks.push((
                    format!("element '{}' present", sel),
                    element_present(&html, sel).unwrap_or(false),
                ));
            }
            if checks.iter().all(|(_, ok)| *ok) {
                test = WebsiteTest {
                    url: url.clone(),
                    title,
                    driver: other,
                    checks,
                    passed: true,
                };
            }
        }
    }
    std::fs::create_dir_all(shots_dir)?;
    let stem = normalized
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "page".to_string());
    let mut screenshot = None;
    if test.driver == DriverKind::Chromium {
        let shot_path = shots_dir.join(format!("verify-{}.png", stem));
        if session.screenshot(&shot_path).is_ok() {
            screenshot = Some(shot_path);
        }
    }
    let report_path = shots_dir.join(format!("verify-{}.md", stem));
    let report = VerifyReport {
        file: file.to_string(),
        url,
        title: test.title,
        checks: test.checks,
        screenshot,
        passed: test.passed,
        report_path: report_path.clone(),
    };
    std::fs::write(&report_path, report.to_markdown())?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    const PAGE: &str = r#"<!DOCTYPE html>
<html><head><title>Test Page</title></head>
<body>
<h1 id="main">Hello Dream</h1>
<p class="intro">Welcome to the test page.</p>
<a id="next" href="/page2">Next page</a>
<form action="/submit" method="post">
  <input type="text" name="username" value="">
  <input type="password" name="password" value="">
  <input type="submit" value="Log in">
</form>
</body></html>"#;

    const PAGE2: &str = r#"<!DOCTYPE html>
<html><head><title>Page Two</title></head>
<body><h1>Second page</h1><p id="done">You arrived.</p></body></html>"#;

    /// A tiny deterministic HTTP server for tests: serves PAGE at /,
    /// PAGE2 at /page2, and echoes POSTed form bodies at /submit.
    fn test_server() -> (u16, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind test server");
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            for stream in listener.incoming().take(16) {
                let mut stream = match stream {
                    Ok(s) => s,
                    Err(_) => break,
                };
                // Read headers first, then exactly Content-Length body
                // bytes (a single read may return headers only).
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let mut header_end = None;
                while header_end.is_none() {
                    let n = stream.read(&mut chunk).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buf).to_string();
                    if let Some(pos) = text.find("\r\n\r\n") {
                        header_end = Some(pos);
                    }
                }
                let Some(header_end) = header_end else {
                    continue;
                };
                let header_text = String::from_utf8_lossy(&buf[..header_end]).to_string();
                let content_length: usize = header_text
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .and_then(|v| v.trim().parse().ok())
                    })
                    .unwrap_or(0);
                let body_start = header_end + 4;
                while buf.len() < body_start + content_length {
                    let n = stream.read(&mut chunk).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                }
                let req = String::from_utf8_lossy(&buf).to_string();
                let path = req
                    .lines()
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/")
                    .to_string();
                let (status, body) = if path == "/page2" {
                    ("200 OK", PAGE2.to_string())
                } else if path.starts_with("/submit") {
                    let body_part = req.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
                    (
                        "200 OK",
                        format!(
                            "<html><head><title>Submitted</title></head><body><p id=\"echo\">{}</p></body></html>",
                            body_part
                        ),
                    )
                } else {
                    ("200 OK", PAGE.to_string())
                };
                let resp = format!(
                    "HTTP/1.1 {}\r\nContent-Length: {}\r\nContent-Type: text/html\r\nConnection: close\r\n\r\n{}",
                    status,
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        (port, handle)
    }

    #[test]
    fn parse_title_and_text() {
        assert_eq!(parse_title(PAGE).as_deref(), Some("Test Page"));
        let text = extract_text(PAGE);
        assert!(text.contains("Hello Dream"));
        assert!(text.contains("Welcome to the test page."));
        assert!(!text.contains("<h1>"));
    }

    #[test]
    fn selector_matching() {
        let tags = parse_tags(PAGE);
        assert!(element_present(PAGE, "h1").unwrap());
        assert!(element_present(PAGE, "#main").unwrap());
        assert!(element_present(PAGE, "h1#main").unwrap());
        assert!(element_present(PAGE, ".intro").unwrap());
        assert!(element_present(PAGE, "p.intro").unwrap());
        assert!(element_present(PAGE, "[name=\"username\"]").unwrap());
        assert!(element_present(PAGE, "input[name=\"password\"]").unwrap());
        assert!(!element_present(PAGE, "#missing").unwrap());
        assert!(!element_present(PAGE, "h2").unwrap());
        assert!(parse_selector("").is_err());
        assert!(parse_selector("[name").is_err());
        let _ = tags;
    }

    #[test]
    fn parse_links_and_forms() {
        let links = parse_links(PAGE);
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].0, "/page2");
        assert_eq!(links[0].1, "Next page");
        let forms = parse_forms(PAGE);
        assert_eq!(forms.len(), 1);
        assert_eq!(forms[0].action, "/submit");
        assert_eq!(forms[0].method, "post");
        assert_eq!(forms[0].fields.len(), 2); // submit input has no name
        assert!(forms[0]
            .fields
            .iter()
            .any(|f| f.name == "username" && f.input_type == "text"));
        assert!(forms[0]
            .fields
            .iter()
            .any(|f| f.name == "password" && f.input_type == "password"));
    }

    #[test]
    fn resolve_url_variants() {
        assert_eq!(
            resolve_url("https://example.com/a/b", "/c"),
            "https://example.com/c"
        );
        assert_eq!(
            resolve_url("https://example.com/a/b", "c"),
            "https://example.com/a/c"
        );
        assert_eq!(
            resolve_url("https://example.com/a/b", "https://other.com/x"),
            "https://other.com/x"
        );
    }

    #[test]
    fn open_click_and_type_over_http() {
        let (port, _h) = test_server();
        let mut s = BrowserSession::with_driver(PathBuf::from("/tmp"), DriverKind::HttpDom);
        let base = format!("http://127.0.0.1:{}/", port);
        let tab = s.open(&base).expect("open test page");
        assert_eq!(tab.driver, DriverKind::HttpDom);
        assert_eq!(tab.title.as_deref(), Some("Test Page"));
        s.type_text("#main", "ignored").unwrap_err();
        s.type_text("[name=\"username\"]", "alice")
            .expect("type username");
        s.type_text("[name=\"password\"]", "s3cret")
            .expect("type password");
        // Submit via the submit button click.
        let out = s.click("input[type=\"submit\"]").expect("submit form");
        assert!(out.contains("/submit"));
        let tab = s.current_tab().unwrap();
        assert_eq!(tab.title.as_deref(), Some("Submitted"));
        assert!(tab.html.contains("username=alice"));
        assert!(tab.html.contains("password=s3cret"));
        // History must not contain the password.
        let history = serde_json::to_string(&s.history).unwrap();
        assert!(!history.contains("s3cret"), "password leaked into history");
    }

    #[test]
    fn click_follows_links() {
        let (port, _h) = test_server();
        let mut s = BrowserSession::with_driver(PathBuf::from("/tmp"), DriverKind::HttpDom);
        let base = format!("http://127.0.0.1:{}/", port);
        s.open(&base).unwrap();
        let out = s.click("#next").expect("click link");
        assert!(out.contains("/page2"));
        assert_eq!(s.current_tab().unwrap().title.as_deref(), Some("Page Two"));
    }

    #[test]
    fn click_missing_element_fails_honestly() {
        let (port, _h) = test_server();
        let mut s = BrowserSession::with_driver(PathBuf::from("/tmp"), DriverKind::HttpDom);
        let base = format!("http://127.0.0.1:{}/", port);
        s.open(&base).unwrap();
        assert!(s.click("#nope").is_err());
    }

    #[test]
    fn website_test_pass_and_fail() {
        let (port, _h) = test_server();
        let mut s = BrowserSession::with_driver(PathBuf::from("/tmp"), DriverKind::HttpDom);
        let base = format!("http://127.0.0.1:{}/", port);
        let ok = s
            .test_url(&base, &["h1".to_string(), "#main".to_string()])
            .unwrap();
        assert!(ok.passed);
        assert_eq!(ok.checks.len(), 4);
        let mut s2 = BrowserSession::new(PathBuf::from("/tmp"));
        let bad = s2.test_url(&base, &["h2".to_string()]).unwrap();
        assert!(!bad.passed);
    }

    #[test]
    fn login_uses_env_vars_and_redacts() {
        let (port, _h) = test_server();
        std::env::set_var("DREAM_TEST_USER", "bob");
        std::env::set_var("DREAM_TEST_PASS", "hunter2");
        let mut s = BrowserSession::with_driver(PathBuf::from("/tmp"), DriverKind::HttpDom);
        let base = format!("http://127.0.0.1:{}/", port);
        let out = s
            .login(
                &base,
                "username",
                "password",
                "DREAM_TEST_USER",
                "DREAM_TEST_PASS",
            )
            .expect("login");
        assert!(out.contains("/submit"));
        let history = serde_json::to_string(&s.history).unwrap();
        assert!(!history.contains("hunter2"), "password leaked into history");
        assert!(!history.contains("bob"), "username leaked into history");
        std::env::remove_var("DREAM_TEST_USER");
        std::env::remove_var("DREAM_TEST_PASS");
    }

    #[test]
    fn login_missing_env_fails() {
        let (port, _h) = test_server();
        std::env::remove_var("DREAM_TEST_NO_USER");
        let mut s = BrowserSession::with_driver(PathBuf::from("/tmp"), DriverKind::HttpDom);
        let base = format!("http://127.0.0.1:{}/", port);
        assert!(s
            .login(
                &base,
                "username",
                "password",
                "DREAM_TEST_NO_USER",
                "DREAM_TEST_NO_PASS"
            )
            .is_err());
    }

    #[test]
    fn screenshot_without_chromium_fails_honestly() {
        let (port, _h) = test_server();
        let mut s = BrowserSession::with_driver(PathBuf::from("/tmp"), DriverKind::HttpDom);
        let base = format!("http://127.0.0.1:{}/", port);
        s.open(&base).unwrap();
        if detect_chromium().is_none() {
            let err = s
                .screenshot(&PathBuf::from("/tmp/dream-no-shot.png"))
                .unwrap_err();
            assert!(err.to_string().contains("no chromium"));
        }
    }

    #[test]
    fn verify_local_page_passes() {
        let dir = std::env::temp_dir().join(format!("dream-browser-verify-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("index.html"), PAGE).unwrap();
        let shots = dir.join("shots");
        let report = verify_local_page(&dir, "index.html", &["h1".to_string()], &shots)
            .expect("verify page");
        assert!(report.passed);
        assert_eq!(report.title.as_deref(), Some("Test Page"));
        assert!(report.report_path.exists());
        let md = std::fs::read_to_string(&report.report_path).unwrap();
        assert!(md.contains("PASS"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn verify_local_page_fails_on_missing_element() {
        let dir =
            std::env::temp_dir().join(format!("dream-browser-verify-fail-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("index.html"), PAGE).unwrap();
        let report = verify_local_page(&dir, "index.html", &["h2".to_string()], &dir.join("s"))
            .expect("verify runs");
        assert!(!report.passed);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn verify_local_page_rejects_escape() {
        let dir =
            std::env::temp_dir().join(format!("dream-browser-verify-esc-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let err = verify_local_page(&dir, "../etc/passwd", &[], &dir.join("s")).unwrap_err();
        assert!(err.to_string().contains("escapes the workspace"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn session_save_load_roundtrip() {
        let (port, _h) = test_server();
        let mut s = BrowserSession::with_driver(PathBuf::from("/tmp"), DriverKind::HttpDom);
        let base = format!("http://127.0.0.1:{}/", port);
        s.open(&base).unwrap();
        let path =
            std::env::temp_dir().join(format!("dream-browser-session-{}.json", std::process::id()));
        s.save(&path).unwrap();
        let loaded = BrowserSession::load(&path, PathBuf::from("/tmp")).unwrap();
        assert_eq!(loaded.tabs.len(), 1);
        assert_eq!(loaded.tabs[0].url, base);
        assert_eq!(loaded.tabs[0].title.as_deref(), Some("Test Page"));
        assert!(loaded.tabs[0].html.is_empty(), "saved HTML is not trusted");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn chromium_detection_returns_option() {
        // No assertion on presence: the VM may or may not have it.
        // The call must not panic and must agree with `which`.
        let d = detect_chromium();
        assert_eq!(
            d.is_some(),
            which("chromium").is_some()
                || which("chromium-browser").is_some()
                || which("google-chrome").is_some()
                || which("google-chrome-stable").is_some()
        );
    }
}
