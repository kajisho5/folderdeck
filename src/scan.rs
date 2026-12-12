//! フォルダを読んで、スライドにする順番の一覧（計画）を作る。

use std::cmp::Ordering;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::settings::SortOrder;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    /// JPG / PNG / GIF / BMP：元の画質ならそのまま貼れる形式
    Direct,
    /// WebP / TIFF：パワポで扱いにくいので画像として読み直す
    Decode,
    /// HEIC / HEIF
    Heic,
    Pdf,
    Video,
}

#[derive(Debug, Clone)]
pub enum Entry {
    /// 1枚目の表紙（選んだフォルダの名前）
    Title(String),
    /// サブフォルダの前の区切り（例：「01_会場写真 › 搬入」）
    Section(String),
    File { path: PathBuf, kind: MediaKind },
}

#[derive(Debug, Clone)]
pub struct Skipped {
    pub path: PathBuf,
    pub reason: String,
}

#[derive(Debug, Clone, Default)]
pub struct Counts {
    pub images: usize,
    pub videos: usize,
    pub pdfs: usize,
    pub folders: usize,
}

#[derive(Debug, Clone)]
pub struct Plan {
    pub root: PathBuf,
    pub entries: Vec<Entry>,
    pub skipped: Vec<Skipped>,
    pub counts: Counts,
}

pub fn classify(path: &Path) -> Option<MediaKind> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "jpg" | "jpeg" | "jpe" | "png" | "gif" | "bmp" => MediaKind::Direct,
        "webp" | "tif" | "tiff" => MediaKind::Decode,
        "heic" | "heif" | "hif" => MediaKind::Heic,
        "pdf" => MediaKind::Pdf,
        "mp4" | "mov" | "m4v" => MediaKind::Video,
        _ => return None,
    })
}

/// OS やアプリが勝手に作る、利用者が意識していないファイル。一覧にも出さない。
fn is_noise(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    name.starts_with('.')
        || name.starts_with("~$")
        || lower == "thumbs.db"
        || lower == "desktop.ini"
        || lower == "ehthumbs.db"
}

/// 隠し属性・システム属性のもの（ドライブ直下の「$RECYCLE.BIN」「System Volume Information」など）
#[cfg(windows)]
fn is_hidden_or_system(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const HIDDEN: u32 = 0x2;
    const SYSTEM: u32 = 0x4;
    meta.file_attributes() & (HIDDEN | SYSTEM) != 0
}

#[cfg(not(windows))]
fn is_hidden_or_system(_meta: &fs::Metadata) -> bool {
    false
}

/// 全角の英数字（「写真１０」の「１０」など）を半角にそろえる
fn half_width(c: char) -> char {
    match c {
        '０'..='９' | 'Ａ'..='Ｚ' | 'ａ'..='ｚ' => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
        _ => c,
    }
}

/// 「1, 2, 10」の順になる比べ方。数字の並びは数として、それ以外は大文字小文字を区別せずに比べる。
/// 全角の数字・英字も半角と同じに扱う。
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let mut ai = a.chars().map(half_width).peekable();
    let mut bi = b.chars().map(half_width).peekable();
    loop {
        match (ai.peek().copied(), bi.peek().copied()) {
            (None, None) => return a.cmp(b),
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(ca), Some(cb)) => {
                if ca.is_ascii_digit() && cb.is_ascii_digit() {
                    let na: String = std::iter::from_fn(|| ai.next_if(|c| c.is_ascii_digit())).collect();
                    let nb: String = std::iter::from_fn(|| bi.next_if(|c| c.is_ascii_digit())).collect();
                    let ta = na.trim_start_matches('0');
                    let tb = nb.trim_start_matches('0');
                    let ord = ta.len().cmp(&tb.len()).then_with(|| ta.cmp(tb));
                    if ord != Ordering::Equal {
                        return ord;
                    }
                } else {
                    let la = ca.to_lowercase().collect::<String>();
                    let lb = cb.to_lowercase().collect::<String>();
                    let ord = la.cmp(&lb);
                    if ord != Ordering::Equal {
                        return ord;
                    }
                    ai.next();
                    bi.next();
                }
            }
        }
    }
}

struct Node {
    path: PathBuf,
    name: String,
    modified: SystemTime,
}

fn sort_nodes(nodes: &mut [Node], order: SortOrder) {
    match order {
        SortOrder::Name => nodes.sort_by(|a, b| natural_cmp(&a.name, &b.name)),
        SortOrder::Modified => nodes.sort_by(|a, b| {
            a.modified.cmp(&b.modified).then_with(|| natural_cmp(&a.name, &b.name))
        }),
    }
}

pub fn display_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

/// フォルダを読む。ファイルを先に、そのあとサブフォルダを（区切りスライド付きで）並べる。
pub fn scan(root: &Path, order: SortOrder) -> std::io::Result<Plan> {
    let mut plan = Plan {
        root: root.to_path_buf(),
        entries: vec![Entry::Title(display_name(root))],
        skipped: Vec::new(),
        counts: Counts::default(),
    };
    walk(root, &[], order, &mut plan)?;
    Ok(plan)
}

fn walk(dir: &Path, trail: &[String], order: SortOrder, plan: &mut Plan) -> std::io::Result<()> {
    let mut files = Vec::new();
    let mut dirs = Vec::new();
    for item in fs::read_dir(dir)? {
        let item = item?;
        let name = item.file_name().to_string_lossy().into_owned();
        if is_noise(&name) {
            continue;
        }
        let meta = match item.metadata() {
            Ok(m) => m,
            Err(e) => {
                plan.skipped.push(Skipped { path: item.path(), reason: format!("読めませんでした（{e}）") });
                continue;
            }
        };
        if is_hidden_or_system(&meta) {
            continue;
        }
        if meta.file_type().is_symlink() {
            plan.skipped.push(Skipped { path: item.path(), reason: "リンク（ジャンクション・シンボリックリンク）の先は読みません".into() });
            continue;
        }
        let node = Node {
            path: item.path(),
            name,
            modified: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
        };
        if meta.is_dir() {
            dirs.push(node);
        } else if meta.is_file() {
            files.push(node);
        }
    }
    sort_nodes(&mut files, order);
    sort_nodes(&mut dirs, order);

    let supported: Vec<(Node, Option<MediaKind>)> = files.into_iter().map(|f| {
        let k = classify(&f.path);
        (f, k)
    }).collect();
    // 貼れるファイルが直下にあるサブフォルダだけ、その前に区切りを入れる
    if !trail.is_empty() && supported.iter().any(|(_, k)| k.is_some()) {
        plan.entries.push(Entry::Section(trail.join(" › ")));
        plan.counts.folders += 1;
    }
    for (f, kind) in supported {
        match kind {
            Some(kind) => {
                match kind {
                    MediaKind::Pdf => plan.counts.pdfs += 1,
                    MediaKind::Video => plan.counts.videos += 1,
                    _ => plan.counts.images += 1,
                }
                plan.entries.push(Entry::File { path: f.path, kind });
            }
            None => plan.skipped.push(Skipped { path: f.path, reason: "対応していない形式".into() }),
        }
    }

    for d in dirs {
        let mut sub_trail = trail.to_vec();
        sub_trail.push(d.name.clone());
        if let Err(e) = walk(&d.path, &sub_trail, order, plan) {
            plan.skipped.push(Skipped { path: d.path.clone(), reason: format!("フォルダを読めませんでした（{e}）") });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn natural_order() {
        let mut v = vec!["10.jpg", "2.jpg", "1.jpg", "IMG_0010.jpg", "img_0009.jpg", "a01", "a1"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(v, vec!["1.jpg", "2.jpg", "10.jpg", "a01", "a1", "img_0009.jpg", "IMG_0010.jpg"]);
        let mut z = vec!["写真１０", "写真2", "写真１", "写真Ｂ", "写真a"];
        z.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(z, vec!["写真１", "写真2", "写真１０", "写真a", "写真Ｂ"]);
    }

    #[test]
    fn walk_order_and_sections() {
        let dir = std::env::temp_dir().join(format!("fd-scan-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("02_映像/中")).unwrap();
        fs::create_dir_all(dir.join("01_写真")).unwrap();
        fs::create_dir_all(dir.join("03_空")).unwrap();
        for p in ["10.jpg", "2.png", "メモ.txt", "Thumbs.db", "01_写真/a.heic", "02_映像/中/v.mp4", "03_空/x.docx"] {
            fs::write(dir.join(p), b"x").unwrap();
        }
        let plan = scan(&dir, SortOrder::Name).unwrap();
        let labels: Vec<String> = plan
            .entries
            .iter()
            .map(|e| match e {
                Entry::Title(t) => format!("T:{t}"),
                Entry::Section(s) => format!("S:{s}"),
                Entry::File { path, .. } => format!("F:{}", display_name(path)),
            })
            .collect();
        let name = display_name(&dir);
        assert_eq!(
            labels,
            vec![
                format!("T:{name}"),
                "F:2.png".into(),
                "F:10.jpg".into(),
                "S:01_写真".into(),
                "F:a.heic".into(),
                "S:02_映像 › 中".into(),
                "F:v.mp4".into(),
            ]
        );
        assert_eq!(plan.counts.folders, 2);
        let skipped: Vec<String> = plan.skipped.iter().map(|s| display_name(&s.path)).collect();
        assert_eq!(skipped, vec!["メモ.txt", "x.docx"]);
        fs::remove_dir_all(&dir).unwrap();
    }
}
