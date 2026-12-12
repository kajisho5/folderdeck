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
    let name = name.trim_end_matches(['\\', '/', ':']);
    let name = if name.is_empty() { "folderdeck" } else { name };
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
    let partial = output.with_file_name(format!(
        ".{}.folderdeck-tmp",
        output.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    ));
    let result = build_inner(analysis, settings, cancel, &mut progress, &partial, &tmp_dir);
    let _ = std::fs::remove_dir_all(&tmp_dir);
    match result {
        Ok(Some((slides, skipped, notes))) => {
            std::fs::rename(&partial, &output).map_err(|e| {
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

type Built = (usize, Vec<Skipped>, Vec<String>);

fn build_inner(
    analysis: &Analysis,
    s: &Settings,
    cancel: &AtomicBool,
    progress: &mut impl FnMut(Progress),
    partial: &Path,
    tmp_dir: &Path,
) -> Result<Option<Built>, String> {
    let io = |e: std::io::Error| format!("書き込めませんでした（{e}）");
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
                                Quality::Original => convert::encode_png(&img, None)?,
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
                        let poster = match crate::video::poster_png(path, tmp_dir) {
                            Ok(png) => prepared_from_png(png),
                            Err(reason) => Err(reason),
                        };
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
                        w.add_video_slide(path, &poster, &name).map_err(io)?;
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
    if slides == 0 {
        return Err("貼れるものが1つもありませんでした".into());
    }
    w.finish(&scan::display_name(&analysis.plan.root)).map_err(io)?;
    Ok(Some((slides, skipped, notes)))
}

fn prepared_from_png(png: Vec<u8>) -> Result<Prepared, String> {
    let (w, h) = image::ImageReader::with_format(std::io::Cursor::new(&png), image::ImageFormat::Png)
        .into_dimensions()
        .map_err(|e| format!("表紙のコマを読めませんでした（{e}）"))?;
    Ok(Prepared { bytes: png, ext: "png", width: w, height: h, exif_orientation: 1 })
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
