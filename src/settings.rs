//! 設定（スライドの形・はめ方・並び順・画質・背景・表紙と区切り）。exe の隣に保存する。

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Aspect {
    Wide,
    Standard,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Fit {
    /// 全体が収まる（余りは背景色）
    Contain,
    /// 余白なしで埋める（縦横比は変えず、はみ出た分を切る）
    Cover,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SortOrder {
    Name,
    Modified,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Quality {
    /// 元の画質（JPG・PNGなどはそのまま。HEICだけPNGに）
    Original,
    /// 軽くする（画像は全部 JPG・画質90・長辺1920px）
    Light,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Background {
    White,
    Black,
}

impl Background {
    pub fn rgb(self) -> [u8; 3] {
        match self {
            Background::White => [255, 255, 255],
            Background::Black => [0, 0, 0],
        }
    }
    pub fn hex(self) -> &'static str {
        match self {
            Background::White => "FFFFFF",
            Background::Black => "000000",
        }
    }
    pub fn text_hex(self) -> &'static str {
        match self {
            Background::White => "000000",
            Background::Black => "FFFFFF",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub aspect: Aspect,
    pub fit: Fit,
    pub order: SortOrder,
    pub quality: Quality,
    pub background: Background,
    /// 1枚目にフォルダ名の表紙、サブフォルダの前に区切りを入れる
    pub title_and_sections: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            aspect: Aspect::Wide,
            fit: Fit::Contain,
            order: SortOrder::Name,
            quality: Quality::Original,
            background: Background::White,
            title_and_sections: true,
        }
    }
}

pub const LIGHT_LONG_EDGE: u32 = 1920;
pub const LIGHT_JPEG_QUALITY: u8 = 90;
/// 元の画質で PDF のページを画像にするときの長辺
pub const PDF_ORIGINAL_LONG_EDGE: u32 = 3840;

fn settings_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    Some(exe.parent()?.join("folderdeck-settings.json"))
}

impl Settings {
    /// 読めない・壊れているときは初期設定で始める（初回起動では存在しないのが普通）。
    pub fn load() -> Settings {
        settings_path()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<(), String> {
        let path = settings_path().ok_or("exe の場所が分かりません")?;
        let json = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        std::fs::write(&path, json).map_err(|e| e.to_string())
    }
}
