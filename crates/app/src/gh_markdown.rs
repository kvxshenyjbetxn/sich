//! GitHub flavoured markdown sugar for the markdown renderer: `#123` / `owner/repo#123` /
//! `@user` references, commit SHAs, the HTML tags GitHub accepts (`<img>`, `<details>`, `<br>`, ...)
//! and bare attachment URLs are turned into plain markdown that `TextView` understands.
//!
//! `prepare` is pure and never touches code (fenced, indented, inline), existing links or URLs.
//! `view` is the single entry point for every caller (PR description and comments, later issues).

use std::sync::OnceLock;

use gpui_kit::component::text::TextView;
use gpui_kit::{ElementId, SharedString};
use regex::{Captures, Regex};
use sich_git::forge::RemoteRepo;

use crate::gh_images;

/// Where relative references (`#123`, `@user`) point.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GhLinkCtx {
    /// `https://github.com` or the GitHub Enterprise origin, without a trailing slash.
    pub web_base: String,
    pub owner: String,
    pub repo: String,
}

impl GhLinkCtx {
    pub fn from_remote(remote: &RemoteRepo) -> Self {
        Self { web_base: format!("https://{}", remote.host), owner: remote.owner.clone(), repo: remote.name.clone() }
    }

    fn base(&self) -> &str {
        self.web_base.trim_end_matches('/')
    }

    fn host(&self) -> &str {
        let base = self.base();
        base.split_once("://").map_or(base, |(_, host)| host)
    }

    fn issue_url(&self, owner: &str, repo: &str, number: &str) -> String {
        format!("{}/{owner}/{repo}/issues/{number}", self.base())
    }
}

/// Markdown view of `text` with GitHub sugar resolved and remote images loaded through the
/// local image cache. `body_html` is GitHub's rendered HTML of the same text (when known): its
/// signed image URLs make private-repo images loadable. Links open in the browser (the renderer's
/// default); images are scaled down to the width of the view by the renderer.
pub fn view(id: impl Into<ElementId>, text: &str, ctx: &GhLinkCtx, body_html: Option<&str>) -> TextView {
    if let Some(html) = body_html {
        gh_images::register_from_html(html);
    }
    TextView::markdown(id, SharedString::from(prepare(text, ctx)))
        .image_source(gh_images::resolve)
        .selectable(true)
}

/// Removes `<!-- ... -->` blocks (bots put machine data there) and trims the result. An unclosed
/// comment hides the rest of the text.
pub fn strip_html_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("<!--") {
        out.push_str(&rest[..start]);
        match rest[start + 4..].find("-->") {
            Some(end) => rest = &rest[start + 4 + end + 3..],
            None => {
                rest = "";
                break;
            }
        }
    }
    out.push_str(rest);
    out.trim().to_owned()
}

/// Everything described in the module docs. Input may use CRLF.
pub fn prepare(text: &str, ctx: &GhLinkCtx) -> String {
    let text = text.replace("\r\n", "\n").replace('\r', "\n").replace(['\u{E000}', '\u{E001}'], "");
    let text = strip_html_comments(&text);
    let mut out = String::with_capacity(text.len() + 64);
    for (index, (is_code, chunk)) in split_segments(&text).into_iter().enumerate() {
        if index > 0 {
            out.push('\n');
        }
        if is_code {
            out.push_str(&chunk);
        } else {
            out.push_str(&transform_text(&chunk, ctx));
        }
    }
    out.trim().to_owned()
}

// ---- code detection --------------------------------------------------------------------------

/// Splits into `(is_code, text)` chunks of consecutive lines: fenced and indented code vs the rest.
fn split_segments(text: &str) -> Vec<(bool, String)> {
    let mut result: Vec<(bool, Vec<&str>)> = Vec::new();
    let mut fence: Option<(char, usize)> = None;
    let mut prev_blank = true;
    let mut prev_indented_code = false;
    let mut list_context = false;
    for line in text.split('\n') {
        let blank = line.trim().is_empty();
        let code = if let Some((ch, len)) = fence {
            if is_fence_close(line, ch, len) {
                fence = None;
            }
            true
        } else if let Some(open) = fence_open(line) {
            fence = Some(open);
            true
        } else {
            let indented = line.starts_with("    ") || line.starts_with('\t');
            if !blank && !indented {
                if is_list_marker(line) {
                    list_context = true;
                } else if prev_blank {
                    list_context = false;
                }
            }
            indented && !blank && (prev_blank || prev_indented_code) && !list_context
        };
        prev_indented_code = code && fence.is_none() && !is_fence_line(line);
        prev_blank = blank;
        match result.last_mut() {
            Some((kind, lines)) if *kind == code => lines.push(line),
            _ => result.push((code, vec![line])),
        }
    }
    result.into_iter().map(|(code, lines)| (code, lines.join("\n"))).collect()
}

fn is_fence_line(line: &str) -> bool {
    fence_open(line).is_some()
}

fn leading_spaces(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

fn fence_open(line: &str) -> Option<(char, usize)> {
    if leading_spaces(line) > 3 {
        return None;
    }
    let rest = line.trim_start_matches(' ');
    let ch = rest.chars().next().filter(|c| *c == '`' || *c == '~')?;
    let len = rest.chars().take_while(|c| *c == ch).count();
    if len < 3 || (ch == '`' && rest[len..].contains('`')) {
        return None;
    }
    Some((ch, len))
}

fn is_fence_close(line: &str, ch: char, min_len: usize) -> bool {
    if leading_spaces(line) > 3 {
        return false;
    }
    let rest = line.trim_start_matches(' ');
    let len = rest.chars().take_while(|c| *c == ch).count();
    len >= min_len && rest[len..].trim().is_empty()
}

fn is_list_marker(line: &str) -> bool {
    let rest = line.trim_start_matches(' ');
    if let Some(after) = rest.strip_prefix(['-', '*', '+']) {
        return after.starts_with(' ') || after.is_empty();
    }
    let digits = rest.chars().take_while(char::is_ascii_digit).count();
    digits > 0 && digits <= 9 && rest[digits..].starts_with(['.', ')']) && rest[digits + 1..].starts_with(' ')
}

// ---- inline code protection ------------------------------------------------------------------

const PH_OPEN: char = '\u{E000}';
const PH_CLOSE: char = '\u{E001}';

/// Replaces inline code spans with placeholders so no later step can touch them.
fn protect_inline_code(text: &str) -> (String, Vec<String>) {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut spans = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != '`' {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        let n = chars[i..].iter().take_while(|c| **c == '`').count();
        let escaped = i > 0 && chars[i - 1] == '\\';
        let close = if escaped && n == 1 { None } else { find_backtick_run(&chars, i + n, n) };
        match close {
            Some(end) => {
                spans.push(chars[i..end].iter().collect::<String>());
                out.push(PH_OPEN);
                out.push_str(&(spans.len() - 1).to_string());
                out.push(PH_CLOSE);
                i = end;
            }
            None => {
                out.extend(std::iter::repeat_n('`', n));
                i += n;
            }
        }
    }
    (out, spans)
}

/// End (exclusive) of the next run of exactly `n` backticks at or after `from`.
fn find_backtick_run(chars: &[char], from: usize, n: usize) -> Option<usize> {
    let mut i = from;
    while i < chars.len() {
        if chars[i] == '`' {
            let run = chars[i..].iter().take_while(|c| **c == '`').count();
            if run == n {
                return Some(i + run);
            }
            i += run;
        } else {
            i += 1;
        }
    }
    None
}

fn restore_inline_code(text: &str, spans: &[String]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(PH_OPEN) {
        out.push_str(&rest[..start]);
        let after = &rest[start + PH_OPEN.len_utf8()..];
        match after.find(PH_CLOSE) {
            Some(end) => {
                if let Some(span) = after[..end].parse::<usize>().ok().and_then(|i| spans.get(i)) {
                    out.push_str(span);
                }
                rest = &after[end + PH_CLOSE.len_utf8()..];
            }
            None => {
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

// ---- text pipeline ---------------------------------------------------------------------------

fn transform_text(chunk: &str, ctx: &GhLinkCtx) -> String {
    let chunk = attachment_lines(chunk, ctx);
    let (protected, spans) = protect_inline_code(&chunk);
    let html = html_to_markdown(&protected);
    let linked = link_refs(&html, ctx);
    restore_inline_code(&linked, &spans)
}

/// A bare `https://github.com/user-attachments/assets/<uuid>` line is an image/video upload.
fn attachment_lines(chunk: &str, ctx: &GhLinkCtx) -> String {
    chunk
        .split('\n')
        .map(|line| match attachment_url(line.trim(), ctx) {
            Some(url) => format!("![attachment]({url})"),
            None => line.to_owned(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn attachment_url<'a>(line: &'a str, ctx: &GhLinkCtx) -> Option<&'a str> {
    let rest = line.strip_prefix("https://")?;
    let (host, path) = rest.split_once('/')?;
    if !(host.eq_ignore_ascii_case("github.com") || host.eq_ignore_ascii_case(ctx.host())) {
        return None;
    }
    let id = path.strip_prefix("user-attachments/assets/")?;
    let ok = id.len() == 36 && id.chars().all(|c| c.is_ascii_hexdigit() || c == '-');
    ok.then_some(line)
}

// ---- HTML to markdown ------------------------------------------------------------------------

macro_rules! lazy_re {
    ($name:ident, $pat:expr) => {
        fn $name() -> &'static Regex {
            static RE: OnceLock<Regex> = OnceLock::new();
            RE.get_or_init(|| Regex::new($pat).expect("valid regex"))
        }
    };
}

lazy_re!(re_img, r"(?is)<img\b([^>]*)>");
lazy_re!(re_anchor, r"(?is)<a\b([^>]*)>(.*?)</a\s*>");
lazy_re!(re_br, r"(?i)<br\s*/?>");
lazy_re!(re_summary, r"(?is)<summary\b[^>]*>(.*?)</summary\s*>");
lazy_re!(re_details, r"(?i)\s*</?details\b[^>]*>\s*");
lazy_re!(re_inline_tag, r"(?i)</?(?:sub|sup|kbd)\b[^>]*>");
lazy_re!(re_block_tag, r"(?i)\s*</?(?:p|div)\b[^>]*>\s*");
lazy_re!(re_any_tag, r"(?s)<[^>]*>");
lazy_re!(re_attr, r#"(?is)([a-zA-Z_:][-a-zA-Z0-9_:.]*)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'>]+))"#);
lazy_re!(re_blank_runs, r"\n{3,}");

/// Attribute `name` (case-insensitive) of the tag body `attrs`.
pub(crate) fn attr_value(attrs: &str, name: &str) -> Option<String> {
    re_attr().captures_iter(attrs).find_map(|c| {
        if !c[1].eq_ignore_ascii_case(name) {
            return None;
        }
        let value = c.get(2).or_else(|| c.get(3)).or_else(|| c.get(4))?.as_str();
        Some(decode_entities(value.trim_end_matches('/')))
    })
}

pub(crate) fn decode_entities(text: &str) -> String {
    text.replace("&quot;", "\"").replace("&#39;", "'").replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
}

/// Only web-ish schemes may become links or images; relative values are left alone.
fn safe_url(url: &str) -> bool {
    let url = url.trim();
    if url.is_empty() {
        return false;
    }
    match url.find([':', '/', '?', '#']) {
        Some(i) if url.as_bytes()[i] == b':' => {
            let scheme = url[..i].to_ascii_lowercase();
            matches!(scheme.as_str(), "http" | "https" | "mailto" | "data")
        }
        _ => true,
    }
}

/// Makes a URL safe inside `( ... )` of a markdown link.
fn md_dest(url: &str) -> String {
    let mut out = String::with_capacity(url.len());
    for c in url.trim().chars() {
        match c {
            ' ' => out.push_str("%20"),
            '(' => out.push_str("%28"),
            ')' => out.push_str("%29"),
            '<' => out.push_str("%3C"),
            '>' => out.push_str("%3E"),
            '\n' | '\r' | '\t' => {}
            c => out.push(c),
        }
    }
    out
}

fn md_label(text: &str) -> String {
    let flat: String = text.chars().map(|c| if c.is_whitespace() { ' ' } else { c }).collect();
    flat.replace('[', "(").replace(']', ")").trim().to_owned()
}

fn img_to_markdown(attrs: &str) -> Option<String> {
    let src = attr_value(attrs, "src")?;
    if !safe_url(&src) {
        return None;
    }
    let alt = attr_value(attrs, "alt").unwrap_or_default();
    Some(format!("![{}]({})", md_label(&alt), md_dest(&src)))
}

fn anchor_to_markdown(attrs: &str, inner: &str) -> Option<String> {
    let href = attr_value(attrs, "href")?;
    let label = inner.trim();
    if !safe_url(&href) || label.is_empty() {
        return None;
    }
    let label = label.replace('\n', " ");
    Some(format!("[{label}]({})", md_dest(&href)))
}

fn replace_br(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for m in re_br().find_iter(text) {
        out.push_str(&text[last..m.start()]);
        let line_start = text[..m.start()].rfind('\n').map_or(0, |i| i + 1);
        // A newline would break a table row.
        let in_table = text[line_start..].trim_start().starts_with('|');
        out.push_str(if in_table { " " } else { "  \n" });
        last = m.end();
    }
    out.push_str(&text[last..]);
    out
}

fn html_to_markdown(text: &str) -> String {
    if !text.contains('<') {
        return text.to_owned();
    }
    let mut s = re_img()
        .replace_all(text, |c: &Captures| img_to_markdown(&c[1]).unwrap_or_else(|| c[0].to_owned()))
        .into_owned();
    s = re_anchor()
        .replace_all(&s, |c: &Captures| anchor_to_markdown(&c[1], &c[2]).unwrap_or_else(|| c[0].to_owned()))
        .into_owned();
    s = replace_br(&s);
    s = re_summary()
        .replace_all(&s, |c: &Captures| {
            let title = md_label(&re_any_tag().replace_all(&c[1], ""));
            if title.is_empty() { "\n\n".to_owned() } else { format!("\n\n**{title}**\n\n") }
        })
        .into_owned();
    s = re_details().replace_all(&s, "\n\n").into_owned();
    s = re_inline_tag().replace_all(&s, "").into_owned();
    s = re_block_tag().replace_all(&s, "\n\n").into_owned();
    if s != text { re_blank_runs().replace_all(&s, "\n\n").into_owned() } else { s }
}

// ---- references ------------------------------------------------------------------------------

fn is_word_before(prev: Option<char>) -> bool {
    prev.is_some_and(|c| c.is_alphanumeric() || matches!(c, '_' | '\\' | '/' | '&' | '.' | '@' | '#' | '-' | '=' | '%'))
}

fn is_word_after(next: Option<char>) -> bool {
    next.is_some_and(|c| c.is_alphanumeric() || c == '_')
}

fn starts_with_at(chars: &[char], i: usize, pat: &str) -> bool {
    pat.chars().enumerate().all(|(k, p)| chars.get(i + k) == Some(&p))
}

/// End (exclusive) of a markdown link/image/reference `[..](..)` / `[..][..]` starting at `i`.
fn md_link_end(chars: &[char], i: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut j = i;
    let limit = (i + 2000).min(chars.len());
    while j < limit {
        match chars[j] {
            '\\' => j += 1,
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            _ => {}
        }
        j += 1;
    }
    if j >= limit || chars[j] != ']' {
        return None;
    }
    let (open, close) = match chars.get(j + 1)? {
        '(' => ('(', ')'),
        '[' => ('[', ']'),
        _ => return None,
    };
    let mut depth = 0usize;
    let mut k = j + 1;
    let limit = (k + 2000).min(chars.len());
    while k < limit {
        match chars[k] {
            '\\' => k += 1,
            c if c == open => depth += 1,
            c if c == close => {
                depth -= 1;
                if depth == 0 {
                    return Some(k + 1);
                }
            }
            _ => {}
        }
        k += 1;
    }
    None
}

/// End (exclusive) of an HTML tag or autolink `<...>` starting at `i` (same line).
fn tag_end(chars: &[char], i: usize) -> Option<usize> {
    let next = *chars.get(i + 1)?;
    if !(next.is_ascii_alphabetic() || next == '/' || next == '!') {
        return None;
    }
    let mut j = i + 1;
    while j < chars.len() && j < i + 2000 {
        match chars[j] {
            '>' => return Some(j + 1),
            '<' | '\n' => return None,
            _ => j += 1,
        }
    }
    None
}

lazy_re!(re_ref_def, r"^ {0,3}\[[^\]]+\]:\s*\S+");

fn link_refs(text: &str, ctx: &GhLinkCtx) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len() + 64);
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let prev = i.checked_sub(1).map(|p| chars[p]);
        if prev.is_none_or(|p| p == '\n') && c == '[' {
            let end = chars[i..].iter().position(|c| *c == '\n').map_or(chars.len(), |p| i + p);
            let line: String = chars[i..end].iter().collect();
            if re_ref_def().is_match(&line) {
                out.push_str(&line);
                i = end;
                continue;
            }
        }
        if c == '[' {
            if let Some(end) = md_link_end(&chars, i) {
                out.extend(&chars[i..end]);
                i = end;
                continue;
            }
        }
        if c == '<' {
            if let Some(end) = tag_end(&chars, i) {
                out.extend(&chars[i..end]);
                i = end;
                continue;
            }
        }
        if (c == 'h') && !prev.is_some_and(char::is_alphanumeric) && (starts_with_at(&chars, i, "http://") || starts_with_at(&chars, i, "https://")) {
            let end = chars[i..].iter().position(|c| c.is_whitespace() || *c == '<').map_or(chars.len(), |p| i + p);
            out.extend(&chars[i..end]);
            i = end;
            continue;
        }
        if !is_word_before(prev) {
            if let Some((link, end)) = try_reference(&chars, i, ctx) {
                out.push_str(&link);
                i = end;
                continue;
            }
        }
        out.push(c);
        i += 1;
    }
    out
}

fn digits_at(chars: &[char], i: usize) -> usize {
    chars[i..].iter().take_while(|c| c.is_ascii_digit()).count()
}

/// A reference starting at `i` (the previous char was already checked): `(markdown, end)`.
fn try_reference(chars: &[char], i: usize, ctx: &GhLinkCtx) -> Option<(String, usize)> {
    let c = chars[i];
    let collect = |from: usize, to: usize| -> String { chars[from..to].iter().collect() };
    match c {
        '#' => {
            let n = digits_at(chars, i + 1);
            let end = i + 1 + n;
            if n == 0 || n > 9 || is_word_after(chars.get(end).copied()) {
                return None;
            }
            let number = collect(i + 1, end);
            Some((format!("[#{number}]({})", ctx.issue_url(&ctx.owner, &ctx.repo, &number)), end))
        }
        '@' => mention(chars, i, ctx),
        c if c.is_ascii_alphanumeric() => {
            if let Some(found) = commit_sha(chars, i, ctx) {
                return Some(found);
            }
            if starts_with_at(chars, i, "GH-") {
                let n = digits_at(chars, i + 3);
                let end = i + 3 + n;
                if n == 0 || n > 9 || is_word_after(chars.get(end).copied()) {
                    return None;
                }
                let number = collect(i + 3, end);
                return Some((format!("[GH-{number}]({})", ctx.issue_url(&ctx.owner, &ctx.repo, &number)), end));
            }
            cross_repo(chars, i, ctx)
        }
        _ => None,
    }
}

fn commit_sha(chars: &[char], i: usize, ctx: &GhLinkCtx) -> Option<(String, usize)> {
    let n = chars[i..].iter().take_while(|c| c.is_ascii_hexdigit()).count();
    if n != 40 || is_word_after(chars.get(i + 40).copied()) {
        return None;
    }
    let sha: String = chars[i..i + 40].iter().collect();
    let url = format!("{}/{}/{}/commit/{sha}", ctx.base(), ctx.owner, ctx.repo);
    Some((format!("[`{}`]({url})", &sha[..7]), i + 40))
}

fn cross_repo(chars: &[char], i: usize, ctx: &GhLinkCtx) -> Option<(String, usize)> {
    let is_owner = |c: &char| c.is_ascii_alphanumeric() || *c == '-';
    let is_repo = |c: &char| c.is_ascii_alphanumeric() || matches!(*c, '-' | '_' | '.');
    let owner_len = chars[i..].iter().take_while(|c| is_owner(c)).count();
    let slash = i + owner_len;
    if owner_len == 0 || owner_len > 39 || chars.get(slash) != Some(&'/') {
        return None;
    }
    let repo_len = chars[slash + 1..].iter().take_while(|c| is_repo(c)).count();
    let hash = slash + 1 + repo_len;
    if repo_len == 0 || repo_len > 100 || chars.get(hash) != Some(&'#') {
        return None;
    }
    let n = digits_at(chars, hash + 1);
    let end = hash + 1 + n;
    if n == 0 || n > 9 || is_word_after(chars.get(end).copied()) {
        return None;
    }
    let owner: String = chars[i..slash].iter().collect();
    let repo: String = chars[slash + 1..hash].iter().collect();
    let number: String = chars[hash + 1..end].iter().collect();
    let url = ctx.issue_url(&owner, &repo, &number);
    Some((format!("[{owner}/{repo}#{number}]({url})"), end))
}

fn mention(chars: &[char], i: usize, ctx: &GhLinkCtx) -> Option<(String, usize)> {
    let name_char = |c: &char| c.is_ascii_alphanumeric() || matches!(*c, '-' | '_');
    let mut len = chars[i + 1..].iter().take_while(|c| name_char(c)).count();
    // A login ends with an alphanumeric character.
    while len > 0 && chars[i + len] == '-' {
        len -= 1;
    }
    if len == 0 || len > 39 || !chars[i + 1].is_ascii_alphanumeric() {
        return None;
    }
    let mut end = i + 1 + len;
    let user: String = chars[i + 1..end].iter().collect();
    if chars.get(end) == Some(&'/') {
        let slug_len = chars[end + 1..].iter().take_while(|c| name_char(c)).count();
        if slug_len > 0 && !is_word_after(chars.get(end + 1 + slug_len).copied()) {
            let slug: String = chars[end + 1..end + 1 + slug_len].iter().collect();
            end += 1 + slug_len;
            return Some((format!("[@{user}/{slug}]({}/orgs/{user}/teams/{slug})", ctx.base()), end));
        }
    }
    if chars.get(end) == Some(&'@') || is_word_after(chars.get(end).copied()) {
        return None;
    }
    Some((format!("[@{user}]({}/{user})", ctx.base()), end))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> GhLinkCtx {
        GhLinkCtx { web_base: "https://github.com".into(), owner: "o".into(), repo: "r".into() }
    }

    fn p(text: &str) -> String {
        prepare(text, &ctx())
    }

    #[test]
    fn ctx_from_remote() {
        let remote = RemoteRepo { host: "ghe.corp.io".into(), owner: "a".into(), name: "b".into() };
        let c = GhLinkCtx::from_remote(&remote);
        assert_eq!(c.web_base, "https://ghe.corp.io");
        assert_eq!((c.owner.as_str(), c.repo.as_str()), ("a", "b"));
        assert_eq!(c.host(), "ghe.corp.io");
    }

    #[test]
    fn strips_html_comments() {
        assert_eq!(strip_html_comments("a <!-- hidden --> b"), "a  b");
        assert_eq!(strip_html_comments("<!-- x -->\ntext\n<!-- y\nz -->"), "text");
        assert_eq!(strip_html_comments("keep <!-- unclosed"), "keep");
        assert_eq!(strip_html_comments("plain `<!-x>`"), "plain `<!-x>`");
        assert_eq!(strip_html_comments(""), "");
        assert_eq!(p("hi <!-- ```\n--> there"), "hi  there");
    }

    #[test]
    fn issue_refs() {
        assert_eq!(p("fixes #123."), "fixes [#123](https://github.com/o/r/issues/123).");
        assert_eq!(p("(#7)"), "([#7](https://github.com/o/r/issues/7))");
        assert_eq!(p("GH-45 done"), "[GH-45](https://github.com/o/r/issues/45) done");
        assert_eq!(p("see x/y#9"), "see [x/y#9](https://github.com/x/y/issues/9)");
        assert_eq!(p("#1 and #2"), "[#1](https://github.com/o/r/issues/1) and [#2](https://github.com/o/r/issues/2)");
    }

    #[test]
    fn issue_refs_use_the_ghe_base() {
        let c = GhLinkCtx { web_base: "https://ghe.corp.io/".into(), owner: "a".into(), repo: "b".into() };
        assert_eq!(prepare("#5", &c), "[#5](https://ghe.corp.io/a/b/issues/5)");
        assert_eq!(prepare("@bob", &c), "[@bob](https://ghe.corp.io/bob)");
    }

    #[test]
    fn issue_refs_false_positives_are_left_alone() {
        for text in ["&#123;", "abc#12", "# heading", "## Title 12", "#12abc", "#", "a/b#", "x#1y", "#1234567890"] {
            assert_eq!(p(text), text, "{text}");
        }
        assert_eq!(p("GH-"), "GH-");
        assert_eq!(p("XGH-5"), "XGH-5");
    }

    #[test]
    fn mentions() {
        assert_eq!(p("hi @alice!"), "hi [@alice](https://github.com/alice)!");
        assert_eq!(p("@a-b/team-x ok"), "[@a-b/team-x](https://github.com/orgs/a-b/teams/team-x) ok");
        assert_eq!(p("cc @bob_corp"), "cc [@bob_corp](https://github.com/bob_corp)");
        assert_eq!(p("@alice-"), "[@alice](https://github.com/alice)-");
    }

    #[test]
    fn mentions_skip_emails_and_junk() {
        for text in ["mail a@b.com now", "x.@bob", "@", "@-x", "a@@b"] {
            assert_eq!(p(text), text, "{text}");
        }
    }

    #[test]
    fn commit_shas() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(p(&format!("at {sha}.")), format!("at [`0123456`](https://github.com/o/r/commit/{sha})."));
        let short = "0123456789abcdef";
        assert_eq!(p(short), short);
        let long = format!("{sha}0");
        assert_eq!(p(&long), long);
    }

    #[test]
    fn code_is_never_touched() {
        let fenced = "```\n#12 @bob <img src=\"x\">\n```";
        assert_eq!(p(fenced), fenced);
        let tilde = "~~~rust\n#12\n~~~\n#13";
        assert_eq!(p(tilde), "~~~rust\n#12\n~~~\n[#13](https://github.com/o/r/issues/13)");
        let unclosed = "text\n```\n#12";
        assert_eq!(p(unclosed), unclosed);
        assert_eq!(p("use `#12` and ``a `#3` b`` ok"), "use `#12` and ``a `#3` b`` ok");
        assert_eq!(p("a `unclosed #1"), "a `unclosed [#1](https://github.com/o/r/issues/1)");
        let indented = "para\n\n    #12 @bob\n\n#13";
        assert_eq!(p(indented), "para\n\n    #12 @bob\n\n[#13](https://github.com/o/r/issues/13)");
        assert_eq!(p("<summary>Run `a <b>`</summary>"), "**Run `a <b>`**");
    }

    #[test]
    fn indented_text_in_lists_is_not_code() {
        let text = "- item\n\n    #12 continues";
        assert_eq!(p(text), "- item\n\n    [#12](https://github.com/o/r/issues/12) continues");
        assert_eq!(p("para\n    #12 lazy"), "para\n    [#12](https://github.com/o/r/issues/12) lazy");
    }

    #[test]
    fn links_and_urls_are_never_touched() {
        for text in [
            "[#12](https://x.io/1)",
            "![@bob](https://x.io/a.png)",
            "https://github.com/o/r/pull/12#issuecomment-5",
            "<https://x.io/#12>",
            "[ref]: https://x.io/#12",
            "[a](<b (1)>) text",
            "<span title=\"#12\">x</span>",
            "[text][#12]",
        ] {
            assert_eq!(p(text), text, "{text}");
        }
        assert_eq!(p("[x](u) #5"), "[x](u) [#5](https://github.com/o/r/issues/5)");
    }

    #[test]
    fn img_tags() {
        assert_eq!(p(r#"<img src="https://x.io/a.png" alt="Shot">"#), "![Shot](https://x.io/a.png)");
        assert_eq!(p(r#"<img alt='A b' width=40 src='https://x.io/a.png' />"#), "![A b](https://x.io/a.png)");
        assert_eq!(p(r#"<IMG SRC="https://x.io/a.png"/>"#), "![](https://x.io/a.png)");
        assert_eq!(p(r#"<img src=https://x.io/a.png>"#), "![](https://x.io/a.png)");
        assert_eq!(p(r#"<img src="https://x.io/a.png?a=1&amp;b=2" alt="x]y">"#), "![x)y](https://x.io/a.png?a=1&b=2)");
        assert_eq!(p("<img\n  src=\"https://x.io/a.png\"\n  alt=\"m\">"), "![m](https://x.io/a.png)");
        // No src or an unsafe one: untouched.
        assert_eq!(p(r#"<img alt="x">"#), r#"<img alt="x">"#);
        assert_eq!(p(r#"<img src="javascript:alert(1)">"#), r#"<img src="javascript:alert(1)">"#);
        assert_eq!(p(r#"<img src="https://x.io/a b(1).png">"#), "![](https://x.io/a%20b%281%29.png)");
    }

    #[test]
    fn br_tags() {
        assert_eq!(p("a<br>b<BR/>c<br />d"), "a  \nb  \nc  \nd");
        assert_eq!(p("| a<br>b | c |\n|---|---|"), "| a b | c |\n|---|---|");
    }

    #[test]
    fn details_and_summary() {
        assert_eq!(
            p("<details>\n<summary>Click me</summary>\n\nHidden #1\n\n</details>"),
            "**Click me**\n\nHidden [#1](https://github.com/o/r/issues/1)"
        );
        assert_eq!(p("<details open><summary><b>Bold</b> t</summary>body</details>"), "**Bold t**\n\nbody");
        assert_eq!(p("<details>\n<summary></summary>x</details>"), "x");
    }

    #[test]
    fn inline_wrappers_are_stripped() {
        assert_eq!(p("H<sub>2</sub>O x<sup>2</sup> <kbd>Ctrl</kbd>"), "H2O x2 Ctrl");
        assert_eq!(p("<p align=\"center\">\n  hello\n</p>"), "hello");
        assert_eq!(p("<div class=\"a\">one</div><div>two</div>"), "one\n\ntwo");
        assert_eq!(p("<p align=center>\n    <img src=\"https://x.io/a.png\">\n</p>"), "![](https://x.io/a.png)");
        assert_eq!(p("<pre>keep</pre>"), "<pre>keep</pre>");
    }

    #[test]
    fn anchors() {
        assert_eq!(p(r#"<a href="https://x.io/p?a=1&amp;b=2">Site</a>"#), "[Site](https://x.io/p?a=1&b=2)");
        assert_eq!(
            p(r#"<a href="https://x.io/full.png"><img src="https://x.io/s.png" alt="s"></a>"#),
            "[![s](https://x.io/s.png)](https://x.io/full.png)"
        );
        assert_eq!(p(r#"<a href="javascript:x()">t</a>"#), r#"<a href="javascript:x()">t</a>"#);
        assert_eq!(p(r#"<a name="top"></a>"#), r#"<a name="top"></a>"#);
        assert_eq!(p(r#"<a href='https://x.io'>#5</a>"#), "[#5](https://x.io)");
    }

    #[test]
    fn attachment_urls() {
        let id = "12345678-1234-1234-1234-123456789abc";
        let url = format!("https://github.com/user-attachments/assets/{id}");
        assert_eq!(p(&url), format!("![attachment]({url})"));
        assert_eq!(p(&format!("text\n  {url}  \nmore")), format!("text\n![attachment]({url})\nmore"));
        // Inline in a sentence, a wrong id or another host: unchanged.
        let inline = format!("see {url}");
        assert_eq!(p(&inline), inline);
        let other = format!("https://evil.io/user-attachments/assets/{id}");
        assert_eq!(p(&other), other);
        let short = "https://github.com/user-attachments/assets/abc";
        assert_eq!(p(short), short);
    }

    #[test]
    fn crlf_input() {
        assert_eq!(p("a #1\r\n\r\n```\r\n#2\r\n```\r\n<br>x"), "a [#1](https://github.com/o/r/issues/1)\n\n```\n#2\n```\n  \nx");
        assert!(!p("a\r\nb\rc").contains('\r'));
    }

    #[test]
    fn plain_text_is_unchanged_and_idempotent() {
        let text = "Plain **bold** text.\n\n- one\n- two\n\n| a | b |\n|---|---|\n| 1 | 2 |";
        assert_eq!(p(text), text);
        let rich = "see #5 by @bob <img src=\"https://x.io/a.png\">";
        assert_eq!(p(&p(rich)), p(rich));
        assert_eq!(p(""), "");
    }

    #[test]
    fn private_use_chars_in_input_do_not_confuse_the_placeholders() {
        assert_eq!(p("a \u{E000}0\u{E001} `x`"), "a 0 `x`");
    }

    #[test]
    fn attr_parsing() {
        assert_eq!(attr_value(r#" a="1" SRC='x y' b=c"#, "src").as_deref(), Some("x y"));
        assert_eq!(attr_value(r#" a="1" b=c/"#, "b").as_deref(), Some("c"));
        assert_eq!(attr_value(" a=1", "z"), None);
    }
}
