//! 動画の表紙（最初のほうの1コマ）を、アプリに同梱した ffmpeg で取り出す。

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub fn ffmpeg_path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("FOLDERDECK_FFMPEG") {
        return Some(PathBuf::from(p));
    }
    let name = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };
    let p = std::env::current_exe().ok()?.parent()?.join(name);
    p.exists().then_some(p)
}

/// 表紙の PNG を返す。ffmpeg が回転情報も反映するので、縦動画は縦の絵になる。
pub fn poster_png(video: &Path, work_dir: &Path) -> Result<Vec<u8>, String> {
    let ffmpeg = ffmpeg_path().ok_or("ffmpeg が見つかりません")?;
    let out = work_dir.join("poster.png");
    // 1秒目のコマ（始まりが黒い動画が多いため）。短い動画で取れなければ最初のコマ。
    for seek in ["1", "0"] {
        let _ = std::fs::remove_file(&out);
        let mut cmd = Command::new(&ffmpeg);
        cmd.args(["-hide_banner", "-loglevel", "error", "-nostdin", "-y", "-ss", seek, "-i"])
            .arg(video)
            .args(["-frames:v", "1", "-update", "1"])
            .arg(&out)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let output = cmd.output().map_err(|e| format!("ffmpeg を動かせませんでした（{e}）"))?;
        if let Ok(bytes) = std::fs::read(&out) {
            if !bytes.is_empty() {
                let _ = std::fs::remove_file(&out);
                return Ok(bytes);
            }
        }
        if seek == "0" {
            let msg = String::from_utf8_lossy(&output.stderr);
            let first = msg.lines().next().unwrap_or("理由不明");
            return Err(format!("表紙のコマを取り出せませんでした（{first}）"));
        }
    }
    unreachable!()
}

pub fn content_type(path: &Path) -> (&'static str, &'static str) {
    match path.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).as_deref() {
        Some("mov") => ("mov", "video/quicktime"),
        Some("m4v") => ("m4v", "video/x-m4v"),
        _ => ("mp4", "video/mp4"),
    }
}
