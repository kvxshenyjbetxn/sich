//! Dev-only tool: renders an SVG into a multi-size PNG-compressed .ico,
//! or into a macOS `.iconset` directory.
//! Usage:
//!   cargo run -p icongen -- <in.svg> <out.ico>
//!   cargo run -p icongen -- --iconset <in.svg> <out.iconset>
//!   cargo run -p icongen -- --png <size> <in.svg> <out.png>

use resvg::{tiny_skia, usvg};
use std::path::Path;

const SIZES: [u32; 9] = [16, 20, 24, 32, 40, 48, 64, 128, 256];

/// Apple iconset entries: (file name, pixel size).
const ICONSET: [(&str, u32); 10] = [
    ("icon_16x16.png", 16),
    ("icon_16x16@2x.png", 32),
    ("icon_32x32.png", 32),
    ("icon_32x32@2x.png", 64),
    ("icon_128x128.png", 128),
    ("icon_128x128@2x.png", 256),
    ("icon_256x256.png", 256),
    ("icon_256x256@2x.png", 512),
    ("icon_512x512.png", 512),
    ("icon_512x512@2x.png", 1024),
];

fn parse_svg(svg: &[u8]) -> Result<usvg::Tree, String> {
    usvg::Tree::from_data(svg, &usvg::Options::default()).map_err(|e| format!("parse svg: {e}"))
}

/// Renders the tree into a square `size` x `size` PNG.
fn render_png(tree: &usvg::Tree, size: u32) -> Result<Vec<u8>, String> {
    let src = tree.size();
    let mut pm = tiny_skia::Pixmap::new(size, size).ok_or("pixmap")?;
    let t = tiny_skia::Transform::from_scale(size as f32 / src.width(), size as f32 / src.height());
    resvg::render(tree, t, &mut pm.as_mut());
    pm.encode_png().map_err(|e| format!("encode png: {e}"))
}

fn build_ico(tree: &usvg::Tree) -> Result<Vec<u8>, String> {
    let pngs = SIZES
        .iter()
        .map(|&s| render_png(tree, s).map(|d| (s, d)))
        .collect::<Result<Vec<_>, _>>()?;

    let mut out = Vec::new();
    out.extend_from_slice(&[0, 0, 1, 0]);
    out.extend_from_slice(&(pngs.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * pngs.len() as u32;
    for (s, data) in &pngs {
        let dim = if *s >= 256 { 0 } else { *s as u8 };
        out.extend_from_slice(&[dim, dim, 0, 0]);
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&32u16.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        offset += data.len() as u32;
    }
    for (_, data) in &pngs {
        out.extend_from_slice(data);
    }
    Ok(out)
}

fn write_iconset(tree: &usvg::Tree, dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("create dir: {e}"))?;
    for (name, size) in ICONSET {
        let png = render_png(tree, size)?;
        std::fs::write(dir.join(name), png).map_err(|e| format!("write {name}: {e}"))?;
    }
    Ok(())
}

fn run(args: &[String]) -> Result<(), String> {
    match args {
        [flag, input, out] if flag == "--iconset" => {
            let tree = parse_svg(&std::fs::read(input).map_err(|e| format!("read svg: {e}"))?)?;
            write_iconset(&tree, Path::new(out))
        }
        [flag, size, input, out] if flag == "--png" => {
            let size: u32 = size.parse().map_err(|_| format!("bad size: {size}"))?;
            let tree = parse_svg(&std::fs::read(input).map_err(|e| format!("read svg: {e}"))?)?;
            std::fs::write(out, render_png(&tree, size)?).map_err(|e| format!("write png: {e}"))
        }
        [input, out] if !input.starts_with("--") => {
            let tree = parse_svg(&std::fs::read(input).map_err(|e| format!("read svg: {e}"))?)?;
            std::fs::write(out, build_ico(&tree)?).map_err(|e| format!("write ico: {e}"))
        }
        _ => Err("usage: icongen <in.svg> <out.ico> | icongen --iconset <in.svg> <out.iconset> | icongen --png <size> <in.svg> <out.png>".into()),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(e) = run(&args) {
        eprintln!("{e}");
        std::process::exit(2);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TINY: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="8" height="8" fill="red"/></svg>"#;

    #[test]
    fn iconset_names_and_sizes() {
        let expected = [
            ("icon_16x16.png", 16),
            ("icon_16x16@2x.png", 32),
            ("icon_32x32.png", 32),
            ("icon_32x32@2x.png", 64),
            ("icon_128x128.png", 128),
            ("icon_128x128@2x.png", 256),
            ("icon_256x256.png", 256),
            ("icon_256x256@2x.png", 512),
            ("icon_512x512.png", 512),
            ("icon_512x512@2x.png", 1024),
        ];
        assert_eq!(ICONSET, expected);
    }

    #[test]
    fn render_png_has_requested_size() {
        let tree = parse_svg(TINY).unwrap();
        let png = render_png(&tree, 20).unwrap();
        let pm = tiny_skia::Pixmap::decode_png(&png).unwrap();
        assert_eq!((pm.width(), pm.height()), (20, 20));
    }

    #[test]
    fn invalid_svg_is_error() {
        assert!(parse_svg(b"not svg").is_err());
    }

    #[test]
    fn ico_header_counts_entries() {
        let tree = parse_svg(TINY).unwrap();
        let ico = build_ico(&tree).unwrap();
        assert_eq!(&ico[..4], &[0, 0, 1, 0]);
        assert_eq!(u16::from_le_bytes([ico[4], ico[5]]) as usize, SIZES.len());
    }

    #[test]
    fn iconset_writes_all_files() {
        let tree = parse_svg(TINY).unwrap();
        let dir = std::env::temp_dir().join(format!("icongen-test-{}.iconset", std::process::id()));
        write_iconset(&tree, &dir).unwrap();
        for (name, _) in ICONSET {
            assert!(dir.join(name).is_file(), "{name}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn bad_args_are_usage_error() {
        assert!(run(&[]).is_err());
        assert!(run(&["--iconset".into(), "a".into()]).is_err());
        assert!(run(&["--png".into(), "x".into(), "a".into(), "b".into()]).is_err());
    }
}
