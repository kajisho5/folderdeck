//! PDF を1ページずつ画像にする（アプリに同梱した pdfium を使う）。

use std::path::{Path, PathBuf};

use image::DynamicImage;
use pdfium_render::prelude::*;

pub struct PdfRenderer {
    pdfium: Pdfium,
}

/// pdfium の置き場所：exe と同じフォルダ。開発中は FOLDERDECK_PDFIUM_DIR でも指定できる。
fn library_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    // 開発中だけ、環境変数で pdfium の場所を指定できる
    #[cfg(debug_assertions)]
    if let Some(d) = std::env::var_os("FOLDERDECK_PDFIUM_DIR") {
        dirs.push(PathBuf::from(d));
    }
    if let Some(d) = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)) {
        dirs.push(d);
    }
    dirs
}

static PDFIUM: std::sync::OnceLock<Result<PdfRenderer, String>> = std::sync::OnceLock::new();

impl PdfRenderer {
    /// pdfium は1つのアプリで1回しか読み込めないので、最初に読み込んだものを使い回す。
    pub fn load() -> Result<&'static PdfRenderer, String> {
        PDFIUM.get_or_init(Self::bind).as_ref().map_err(Clone::clone)
    }

    fn bind() -> Result<PdfRenderer, String> {
        let mut last_err = String::from("pdfium が見つかりません");
        for dir in library_dirs() {
            let lib = Pdfium::pdfium_platform_library_name_at_path(&dir);
            if !lib.exists() {
                continue;
            }
            match Pdfium::bind_to_library(&lib) {
                Ok(bindings) => return Ok(PdfRenderer { pdfium: Pdfium::new(bindings) }),
                Err(e) => last_err = format!("pdfium を読み込めませんでした（{e}）"),
            }
        }
        Err(last_err)
    }

    pub fn page_count(&self, path: &Path) -> Result<usize, String> {
        let doc = self.open(path)?;
        Ok(doc.pages().len() as usize)
    }

    fn open(&self, path: &Path) -> Result<PdfDocument<'_>, String> {
        self.pdfium.load_pdf_from_file(path, None).map_err(|e| match e {
            PdfiumError::PdfiumLibraryInternalError(PdfiumInternalError::PasswordError) => {
                "パスワード付きのPDFは開けません".to_string()
            }
            _ => "PDFを開けませんでした（壊れているか、対応していない形式です）".to_string(),
        })
    }

    /// 各ページを、長辺が long_edge ピクセルになる大きさで画像にして、1ページずつ渡す。
    pub fn render_pages(
        &self,
        path: &Path,
        long_edge: u32,
        mut each: impl FnMut(usize, DynamicImage) -> Result<(), String>,
    ) -> Result<(), String> {
        let doc = self.open(path)?;
        for (i, page) in doc.pages().iter().enumerate() {
            let longest = page.width().value.max(page.height().value).max(1.0);
            let config = PdfRenderConfig::new()
                .scale_page_by_factor(long_edge as f32 / longest)
                .render_form_data(true);
            let bitmap = page
                .render_with_config(&config)
                .map_err(|e| format!("{}ページ目を画像にできませんでした（{e}）", i + 1))?;
            let img = bitmap
                .as_image()
                .map_err(|e| format!("{}ページ目を画像にできませんでした（{e}）", i + 1))?;
            each(i, img)?;
        }
        Ok(())
    }
}
