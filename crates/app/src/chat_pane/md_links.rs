//! Rewrite only GFM text and inline code, preserving the original markdown byte for byte
//! between matches. Use the same parser as TextView for fences, nesting and autolinks.
use std::collections::HashMap;
use std::fmt::Write as _;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui_kit::SharedString;
use markdown::{ParseOptions, mdast::Node};

use crate::{
    links,
    path_links::{self, PathKind},
};

const PREFIX: &str = "sich-path:";
type Resolution = Option<(PathBuf, PathKind)>;
type Resolver<'a> = dyn FnMut(&str) -> Resolution + 'a;

fn path_href(path: &Path) -> Option<String> {
    let mut href = PREFIX.to_owned();
    for b in path.to_str()?.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~/:".contains(&b) {
            href.push(b as char);
        } else {
            write!(href, "%{b:02X}").unwrap();
        }
    }
    Some(href)
}

pub fn decode_path_href(href: &str) -> Option<PathBuf> {
    let mut bytes = href.strip_prefix(PREFIX)?.bytes();
    let mut path = Vec::new();
    while let Some(b) = bytes.next() {
        path.push(if b == b'%' {
            let hi = (bytes.next()? as char).to_digit(16)?;
            let lo = (bytes.next()? as char).to_digit(16)?;
            (hi * 16 + lo) as u8
        } else {
            b
        });
    }
    if path.is_empty() || path.contains(&0) {
        return None;
    }
    Some(String::from_utf8(path).ok()?.into())
}

fn code_href(content: &str, resolve: &mut Resolver<'_>) -> Option<String> {
    let text = content.trim();
    if text.is_empty() {
        return None;
    }
    let urls = links::extract_urls(text);
    if !urls.is_empty() {
        if let [(range, url)] = urls.as_slice()
            && *range == (0..text.len())
            && links::is_allowed(url)
        {
            return Some(format!("<{url}>"));
        }
        return None;
    }
    // A literal backtick in a multi-tick span is part of the filename,
    // but the terminal scanner would split the path at that character.
    if text.contains('`') {
        return path_href(&resolve(text)?.0);
    }
    // Quoted terminal paths allow spaces. A partial candidate (e.g. a command
    // mentioning a path) must never turn the entire code span into that link.
    let quoted = format!("\"{text}\"");
    let paths = path_links::extract_paths(&quoted);
    let raw = match paths.as_slice() {
        [p] if p.range == (1..text.len() + 1) => &p.raw,
        [] => text, // a bare file name
        _ => return None,
    };
    path_href(&resolve(raw)?.0)
}

fn visit(
    node: &Node,
    md: &str,
    resolve: &mut Resolver<'_>,
    wrap: &mut impl FnMut(Range<usize>, String),
) {
    match node {
        Node::Link(_) | Node::LinkReference(_) | Node::Image(_) | Node::ImageReference(_) => {}
        Node::InlineCode(code) => {
            if let Some(pos) = node.position()
                && let Some(href) = code_href(&code.value, resolve)
            {
                wrap(pos.start.offset..pos.end.offset, href);
            }
        }
        Node::Text(_) => {
            let Some(pos) = node.position() else { return };
            let start = pos.start.offset;
            let source = &md[start..pos.end.offset];
            for p in path_links::extract_paths(source) {
                let range = start + p.range.start..start + p.range.end;
                let label = &md[range.clone()];
                if !path_links::strict_start(&p.raw)
                    || label.contains(['*', '[', ']'])
                    || label.ends_with(['_', '\\'])
                    || md[..range.start].ends_with(['[', '!', '*', '_'])
                    || md[range.end..].starts_with([']', '*', '_'])
                {
                    continue;
                }
                if let Some((path, _)) = resolve(&p.raw)
                    && let Some(href) = path_href(&path)
                {
                    wrap(range, href);
                }
            }
        }
        _ => {
            if let Some(children) = node.children() {
                for child in children {
                    visit(child, md, resolve, wrap);
                }
            }
        }
    }
}

pub fn linkify(md: &str, resolve: &mut Resolver<'_>) -> String {
    let Ok(root) = markdown::to_mdast(md, &ParseOptions::gfm()) else {
        return md.to_owned();
    };
    let mut output = String::with_capacity(md.len());
    let mut prev = 0;
    visit(&root, md, resolve, &mut |range, href| {
        output.push_str(&md[prev..range.start]);
        write!(output, "[{}]({href})", &md[range.clone()]).unwrap();
        prev = range.end;
    });
    output.push_str(&md[prev..]);
    output
}

const TTL: Duration = Duration::from_secs(3);
const LIMIT: usize = 1024;

#[derive(Default)]
pub struct Cache {
    cwd: Option<PathBuf>,
    messages: HashMap<String, (u64, Instant, SharedString)>,
    paths: HashMap<String, (Instant, Resolution)>,
}

impl Cache {
    pub fn markdown(
        &mut self,
        key: &str,
        source: &str,
        cwd: Option<&Path>,
        now: Instant,
    ) -> SharedString {
        if self.cwd.as_deref() != cwd {
            self.cwd = cwd.map(Path::to_owned);
            self.messages.clear();
            self.paths.clear();
        }
        let mut hash = DefaultHasher::new();
        source.hash(&mut hash);
        let hash = hash.finish();
        if let Some((old, at, text)) = self.messages.get(key)
            && hash == *old
            && now.duration_since(*at) < TTL
        {
            return text.clone();
        }
        let home = std::cell::LazyCell::new(dirs::home_dir);
        let text = SharedString::from(linkify(source, &mut |raw| {
            if let Some((at, result)) = self.paths.get(raw)
                && now.duration_since(*at) < TTL
            {
                return result.clone();
            }
            let result = path_links::resolve_existing(raw, cwd, home.as_deref());
            if self.paths.len() >= LIMIT {
                self.paths.clear();
            }
            self.paths.insert(raw.to_owned(), (now, result.clone()));
            result
        }));
        if self.messages.len() >= LIMIT {
            self.messages.clear();
        }
        self.messages
            .insert(key.to_owned(), (hash, now, text.clone()));
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn existing(raw: &str) -> Resolution {
        Some((raw.into(), PathKind::File))
    }

    #[test]
    fn inline_path_preserves_label_and_drops_position() {
        assert_eq!(
            linkify(r"Збірка `D:\my files\x+1.jar:12:4`.", &mut existing),
            r"Збірка [`D:\my files\x+1.jar:12:4`](sich-path:D:%5Cmy%20files%5Cx%2B1.jar)."
        );
        assert_eq!(
            linkify("`src/lib.rs:5`", &mut |raw| {
                assert_eq!(raw, "src/lib.rs");
                existing("/repo/src/lib.rs")
            }),
            "[`src/lib.rs:5`](sich-path:/repo/src/lib.rs)"
        );
    }

    #[test]
    fn inline_urls_require_a_full_match() {
        let input = "`https://a.org/x(y)`, `www.example.com` `https://a.org/.` `see https://a.org`";
        assert_eq!(
            linkify(input, &mut |_| panic!()),
            "[`https://a.org/x(y)`](<https://a.org/x(y)>), [`www.example.com`](<https://www.example.com>) `https://a.org/.` `see https://a.org`"
        );
    }

    #[test]
    fn multi_tick_span_preserves_padding() {
        assert_eq!(
            linkify("`` a`b ``", &mut |raw| {
                assert_eq!(raw, "a`b");
                existing("/tmp/a`b")
            }),
            "[`` a`b ``](sich-path:/tmp/a%60b)"
        );
    }

    #[test]
    fn gfm_reads_generated_destinations_and_code_labels() {
        let md = linkify(r"`` /tmp/a`b `` `https://example.org/a(b)`", &mut existing);
        let root = markdown::to_mdast(&md, &ParseOptions::gfm()).unwrap();
        let paragraph = &root.children().unwrap()[0];
        let links: Vec<_> = paragraph
            .children()
            .unwrap()
            .iter()
            .filter_map(|node| {
                let Node::Link(link) = node else { return None };
                let [Node::InlineCode(code)] = link.children.as_slice() else {
                    return None;
                };
                Some((code.value.as_str(), link.url.as_str()))
            })
            .collect();
        assert_eq!(
            links,
            [
                ("/tmp/a`b", "sich-path:/tmp/a%60b"),
                ("https://example.org/a(b)", "https://example.org/a(b)")
            ]
        );
    }

    #[test]
    fn fences_and_indented_code_are_opaque() {
        let md = "````rust\n/tmp/x `/tmp/y`\n```\n````\n\n> ~~~\n> /tmp/z\n> ~~~\n\n- ```\n  /tmp/x\n  ```\n\nend\n\n    /tmp/z";
        assert_eq!(linkify(md, &mut |_| panic!()), md);
    }

    #[test]
    fn existing_links_and_images_are_opaque() {
        let md = "[`/a`](https://b) ![`/c`](/d) <https://e/a> https://f/a [`/g`][ref]\n\n[ref]: /h";
        assert_eq!(linkify(md, &mut |_| panic!()), md);
    }

    #[test]
    fn missing_files_are_unchanged() {
        let md = "/tmp/missing `src/missing.rs`";
        assert_eq!(linkify(md, &mut |_| None), md);
    }

    #[test]
    fn plain_absolute_paths() {
        assert_eq!(
            linkify(
                r"See D:\a\b.txt, /tmp/a_b.rs:4 and \\srv\share\x.",
                &mut existing
            ),
            r"See [D:\a\b.txt](sich-path:D:%5Ca%5Cb.txt), [/tmp/a_b.rs:4](sich-path:/tmp/a_b.rs) and [\\srv\share\x](sich-path:%5C%5Csrv%5Cshare%5Cx)."
        );
        assert_eq!(
            linkify("~/src", &mut |_| existing("/Users/me/src")),
            "[~/src](sich-path:/Users/me/src)"
        );
    }

    #[test]
    fn relative_prose_and_markup_are_unchanged() {
        let md = "hello README.md src/main.rs */tmp/x* _/tmp/y_ [/tmp/z] /tmp/a[b]";
        assert_eq!(linkify(md, &mut |_| panic!()), md);
    }

    #[test]
    fn path_encoding_is_lossless() {
        let path = Path::new(r"D:\a b+(я)<>%~._-");
        let href = path_href(path).unwrap();
        assert_eq!(href, "sich-path:D:%5Ca%20b%2B%28%D1%8F%29%3C%3E%25~._-");
        assert_eq!(decode_path_href(&href).as_deref(), Some(path));
        for bad in [
            "https://a",
            "sich-path:",
            "sich-path:%",
            "sich-path:%zx",
            "sich-path:%FF",
            "sich-path:%00",
        ] {
            assert_eq!(decode_path_href(bad), None);
        }
    }

    #[test]
    fn cache_tracks_changes_and_shares_misses_until_expiry() {
        let dir = tempfile::tempdir().unwrap();
        let base = Some(dir.path());
        let mut cache = Cache::default();
        let now = Instant::now();
        let md = "`a.txt`";
        assert_eq!(cache.markdown("a", md, base, now).as_ref(), md);
        std::fs::write(dir.path().join("a.txt"), "a").unwrap();
        assert_eq!(cache.markdown("b", md, base, now).as_ref(), md);
        assert!(
            cache
                .markdown("a", md, base, now + TTL)
                .contains("sich-path:")
        );
        assert_eq!(
            cache.markdown("a", "changed", base, now + TTL).as_ref(),
            "changed"
        );
        assert_eq!(cache.markdown("b", md, None, now + TTL).as_ref(), md);
    }
}
