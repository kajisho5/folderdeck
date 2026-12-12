//! フォルダを数える（analyze）→ パワポを作る（build）の2段階。どちらも画面とは別の流れで動かす。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::convert::{self, Prepared};
use crate::pdf::PdfRenderer;
use crate::pptx::PptxWriter;
use crate::scan::{self, Entry, MediaKind, Plan, Skipped};
use crate::settings::{PDF_ORIGINAL_LONG_EDGE, LIGHT_LONG_EDGE, Quality, Settings};

#[derive(Debug, Clone)]
pub struct Analysis {
    pub plan: Plan,
    pub pdf_pages: HashMap<PathBuf, usize>,
    pub pdf_page_total: usize,
    /// PDF が読めない理由（pdfium が無いなど）。全部の PDF に共通
    pub pdf_problem: Option<String>,
}

impl Analysis {
    /// 作られるスライドの枚数
    pub fn slide_count(&self, with_title_and_sections: bool) -> usize {
        self.plan
            .entries
            .iter()
            .map(|e| match e {
                Entry::Title(_) | Entry::Section(_) => usize::from(with_title_and_sections),
                Entry::File { path, kind: MediaKind::Pdf } => self.pdf_pages.get(path).copied().unwrap_or(0),
                Entry::File { .. } => 1,
            })
            .sum()
    }

    /// 表紙・区切りを除いた、中身のスライドの枚数（0 ならパワポを作らない）
    pub fn content_count(&self) -> usize {
        self.slide_count(false)
    }
}

pub fn analyze(root: &Path, settings: &Settings) -> Result<Analysis, String> {
    let mut plan = scan::scan(root, settings.order).map_err(|e| format!("フォルダを読めませんでした（{e}）"))?;
    let mut pdf_pages = HashMap::new();
    let mut pdf_problem = None;
    let pdfs: Vec<PathBuf> = plan
        .entries
        .iter()
        .filter_map(|e| match e {
            Entry::File { path, kind: MediaKind::Pdf } => Some(path.clone()),
            _ => None,
        })
        .collect();
    if !pdfs.is_empty() {
        match PdfRenderer::load() {
            Ok(r) => {
                for p in &pdfs {
                    match r.page_count(p) {
                        Ok(n) => {
                            pdf_pages.insert(p.clone(), n);
                        }
                        Err(reason) => plan.skipped.push(Skipped { path: p.clone(), reason }),
                    }
                }
            }
            Err(e) => {
                for p in &pdfs {
                    plan.skipped.push(Skipped { path: p.clone(), reason: e.clone() });
                }
                pdf_problem = Some(e);
            }
        }
        // 開けなかった PDF は計画から外す
        plan.entries.retain(|e| match e {
            Entry::File { path, kind: MediaKind::Pdf } => pdf_pages.contains_key(path),
            _ => true,
        });
        plan.counts.pdfs = pdf_pages.len();
    }
    let pdf_page_total = pdf_pages.values().sum();
    Ok(Analysis { plan, pdf_pages, pdf_page_total, pdf_problem })
}

pub enum Progress {
    Step { done: usize, total: usize, label: String },
}

#[derive(Debug, Clone)]
pub struct Summary {
    pub output: PathBuf,
    pub slides: usize,
    pub bytes: u64,
    pub skipped: Vec<Skipped>,
    /// 作れたが気をつけてほしいこと（表紙のコマが取れなかった動画など）
    pub notes: Vec<String>,
}

/// 保存先：選んだフォルダと同じ場所に「フォルダ名.pptx」。同名があれば「(2)」「(3)」…
pub fn output_path(root: &Path) -> PathBuf {
    let name = scan::display_name(root);
    // ドライブ直下（D:\）や共有の直下（\\server\share）は、最後の名前の部分だけを使う
    let name = name.rsplit(['\\', '/', ':']).find(|p| !p.is_empty()).unwrap_or("folderdeck");
    let dir = root.parent().map(Path::to_path_buf).unwrap_or_else(|| root.to_path_buf());
    let first = dir.join(format!("{name}.pptx"));
    if !first.exists() {
        return first;
    }
    (2..)
        .map(|n| dir.join(format!("{name} ({n}).pptx")))
        .find(|p| !p.exists())
        .expect("空いている名前は必ず見つかる")
}

pub fn build(
    analysis: &Analysis,
    settings: &Settings,
    cancel: &AtomicBool,
    mut progress: impl FnMut(Progress),
) -> Result<Option<Summary>, String> {
    let output = output_path(&analysis.plan.root);
    let tmp_dir = std::env::temp_dir().join(format!("folderdeck-{}", std::process::id()));
    std::fs::create_dir_all(&tmp_dir).map_err(|e| format!("作業用フォルダを作れませんでした（{e}）"))?;
    // 2つ同時に開いて同じフォルダを作っても、作りかけのファイルがぶつからないようにする
    let partial = output.with_file_name(format!(
        ".{}.{}.folderdeck-tmp",
        output.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        std::process::id()
    ));
    let result = build_inner(analysis, settings, cancel, &mut progress, &partial, &tmp_dir);
    let _ = std::fs::remove_dir_all(&tmp_dir);
    match result {
        Ok(Some((slides, skipped, notes))) => {
            // 作っている間に同じ名前のファイルができていたら、上書きせずに次の名前にする
            let output = if output.exists() { output_path(&analysis.plan.root) } else { output };
            finish_rename(&partial, &output).map_err(|e| {
                let _ = std::fs::remove_file(&partial);
                format!("保存できませんでした（{e}）")
            })?;
            let bytes = std::fs::metadata(&output).map(|m| m.len()).unwrap_or(0);
            Ok(Some(Summary { output, slides, bytes, skipped, notes }))
        }
        Ok(None) => {
            let _ = std::fs::remove_file(&partial);
            Ok(None)
        }
        Err(e) => {
            let _ = std::fs::remove_file(&partial);
            Err(e)
        }
    }
}

/// ウイルス対策ソフトなどが閉じた直後のファイルを一時的に開いていることがあるので、少し待ってやり直す
fn finish_rename(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut last = None;
    for _ in 0..5 {
        match std::fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(e) => last = Some(e),
        }
        std::thread::sleep(std::time::Duration::from_millis(400));
    }
    Err(last.expect("1回は試している"))
}

type Built = (usize, Vec<Skipped>, Vec<String>);

fn build_inner(
    analysis: &Analysis,
    s: &Settings,
    cancel: &AtomicBool,
    progress: &mut impl FnMut(Progress),
    partial: &Path,
    tmp_dir: &Path,
) -> Result<Option<Built>, String> {
    let io = |e: std::io::Error| format!("パワポを書き込めませんでした（{e}）。保存先のフォルダに書き込めるか、空き容量があるか確かめてください");
    let mut w = PptxWriter::create(partial, s.aspect, s.fit, s.background).map_err(io)?;
    let total = analysis.slide_count(s.title_and_sections);
    let mut skipped = analysis.plan.skipped.clone();
    let mut notes = Vec::new();
    let mut done = 0usize;
    let pdf = if analysis.pdf_pages.is_empty() { None } else { Some(PdfRenderer::load()?) };
    // 区切りスライドは、そのフォルダで1枚目が実際に入ったときに入れる（全部読めなかったフォルダに区切りだけ残さない）
    let mut pending_section: Option<String> = None;

    for entry in &analysis.plan.entries {
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        match entry {
            Entry::Title(t) => {
                if !s.title_and_sections {
                    continue;
                }
                w.add_title_slide(t);
                done += 1;
                progress(Progress::Step { done, total, label: t.clone() });
            }
            Entry::Section(t) => {
                if !s.title_and_sections {
                    continue;
                }
                if pending_section.replace(t.clone()).is_some() {
                    done += 1; // 前の区切りは中身が1枚も入らなかったので入れない
                }
            }
            Entry::File { path, kind } => {
                let name = scan::display_name(path);
                progress(Progress::Step { done, total, label: relative_label(&analysis.plan.root, path) });
                match kind {
                    MediaKind::Pdf => {
                        let renderer = pdf.as_ref().expect("PDF があるときは読み込み済み");
                        let pages = analysis.pdf_pages.get(path).copied().unwrap_or(0);
                        let long = match s.quality {
                            Quality::Original => PDF_ORIGINAL_LONG_EDGE,
                            Quality::Light => LIGHT_LONG_EDGE,
                        };
                        // 入ったページ数（区切りスライドは数えない）
                        let mut made = 0usize;
                        // パワポへの書き込みの失敗は、そのPDFだけの問題ではないので全体を止める
                        let mut write_err: Option<String> = None;
                        let r = renderer.render_pages(path, long, |i, img| {
                            if cancel.load(Ordering::Relaxed) {
                                return Err(String::new());
                            }
                            let prepared = match s.quality {
                                // PDF のページは透明な部分が無いので、RGB にして軽くする
                                Quality::Original => convert::encode_png(&image::DynamicImage::ImageRgb8(img.to_rgb8()), None)?,
                                Quality::Light => convert::encode_light(img, None, s.background)?,
                            };
                            if let Some(sec) = pending_section.take() {
                                w.add_section_slide(&sec);
                                done += 1;
                            }
                            if let Err(e) = w.add_picture_slide(&prepared, &format!("{name} {}ページ", i + 1)) {
                                let msg = io(e);
                                write_err = Some(msg.clone());
                                return Err(msg);
                            }
                            made += 1;
                            done += 1;
                            progress(Progress::Step { done, total, label: format!("{name}（{}/{pages}ページ）", i + 1) });
                            Ok(())
                        });
                        if cancel.load(Ordering::Relaxed) {
                            return Ok(None);
                        }
                        if let Some(e) = write_err {
                            return Err(e);
                        }
                        if let Err(reason) = r {
                            if made == 0 {
                                skipped.push(Skipped { path: path.clone(), reason });
                            } else {
                                notes.push(format!("{name}：{reason}。{made}ページ目までは入っています"));
                            }
                            // 数えた枚数に届かなかった分だけ、全体の枚数も減らす
                            done += pages.saturating_sub(made);
                        }
                    }
                    MediaKind::Video => {
                        // 読めない動画（オフラインの OneDrive など）は、作り始める前に飛ばす
                        if let Err(e) = std::fs::File::open(path) {
                            skipped.push(Skipped { path: path.clone(), reason: format!("動画を開けませんでした（{e}）") });
                            done += 1;
                            progress(Progress::Step { done, total, label: relative_label(&analysis.plan.root, path) });
                            continue;
                        }
                        let poster = match crate::video::poster_png(path, tmp_dir, cancel) {
                            Ok(png) => poster_from_png(&png),
                            Err(reason) => Err(reason),
                        };
                        if cancel.load(Ordering::Relaxed) {
                            return Ok(None);
                        }
                        let poster = match poster {
                            Ok(p) => p,
                            Err(reason) => {
                                notes.push(format!("{name}：{reason}。表紙は無地にしました（再生はできます）"));
                                plain_poster(s)?
                            }
                        };
                        if let Some(sec) = pending_section.take() {
                            w.add_section_slide(&sec);
                            done += 1;
                        }
                        match w.add_video_slide(path, &poster, &name, &|| cancel.load(Ordering::Relaxed)) {
                            Ok(()) => {}
                            Err(_) if cancel.load(Ordering::Relaxed) => return Ok(None),
                            Err(e) => return Err(io(e)),
                        }
                        done += 1;
                    }
                    _ => match convert::prepare(path, *kind, s.quality, s.background) {
                        Ok(img) => {
                            if let Some(sec) = pending_section.take() {
                                w.add_section_slide(&sec);
                                done += 1;
                            }
                            w.add_picture_slide(&img, &name).map_err(io)?;
                            done += 1;
                        }
                        Err(reason) => {
                            skipped.push(Skipped { path: path.clone(), reason });
                            done += 1;
                        }
                    },
                }
                progress(Progress::Step { done, total, label: relative_label(&analysis.plan.root, path) });
            }
        }
    }
    if pending_section.is_some() {
        done += 1;
        progress(Progress::Step { done, total, label: String::new() });
    }
    let slides = w.slide_count();
    if w.content_count() == 0 {
        return Err("貼れるもの（画像・動画・PDF）が1つも読めませんでした".into());
    }
    w.finish(&scan::display_name(&analysis.plan.root)).map_err(io)?;
    Ok(Some((slides, skipped, notes)))
}

/// 動画の表紙は、元の画質の設定でも長辺1920pxの JPG にする（4K・HDR の動画で表紙だけが数十MBにならないように）
fn poster_from_png(png: &[u8]) -> Result<Prepared, String> {
    let img = image::load_from_memory_with_format(png, image::ImageFormat::Png)
        .map_err(|_| "表紙のコマを読めませんでした".to_string())?;
    let img = convert::shrink_to(img, LIGHT_LONG_EDGE);
    convert::encode_jpeg(&img.to_rgb8(), None)
}

fn plain_poster(s: &Settings) -> Result<Prepared, String> {
    let [r, g, b] = s.background.rgb();
    // 背景と同じ色だと場所が分からないので、少しだけ明るさを変える
    let shade = |c: u8| if c > 127 { c - 24 } else { c + 24 };
    let img = image::RgbImage::from_pixel(160, 90, image::Rgb([shade(r), shade(g), shade(b)]));
    convert::encode_png(&image::DynamicImage::ImageRgb8(img), None)
}

pub fn relative_label(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .map(|p| p.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>().join(" › "))
        .unwrap_or_else(|_| scan::display_name(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_title_only_deck_when_nothing_can_be_pasted() {
        let dir = std::env::temp_dir().join(format!("fd-job-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let root = dir.join("資料");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("メモ.txt"), b"x").unwrap();
        // 拡張子は画像でも中身が壊れているもの
        std::fs::write(root.join("壊れ.jpg"), b"not a jpeg").unwrap();
        let s = Settings::default();
        let a = analyze(&root, &s).unwrap();
        assert_eq!(a.slide_count(true), 2); // 表紙 + 壊れ.jpg
        assert_eq!(a.content_count(), 1);
        let cancel = AtomicBool::new(false);
        let e = build(&a, &s, &cancel, |_| {}).unwrap_err();
        assert!(e.contains("1つも読めません"), "{e}");
        // 作りかけのファイルも、パワポも残らない
        let left: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(left, vec![std::ffi::OsString::from("資料")]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn output_name_for_roots() {
        let p = output_path(Path::new("/tmp/fd-なし-フォルダ"));
        assert_eq!(scan::display_name(&p), "fd-なし-フォルダ.pptx");
    }
}
