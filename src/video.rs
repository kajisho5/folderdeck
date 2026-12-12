//! 動画の表紙（最初のほうの1コマ）を、アプリに同梱した ffmpeg で取り出す。

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// 1本の動画の表紙を取り出すのにかける時間の上限（壊れた動画や遅いネットワークで止まらないように）
const POSTER_TIMEOUT: Duration = Duration::from_secs(60);

pub fn ffmpeg_path() -> Option<PathBuf> {
    // 開発中だけ、環境変数で ffmpeg の場所を指定できる
    #[cfg(debug_assertions)]
    if let Some(p) = std::env::var_os("FOLDERDECK_FFMPEG") {
        return Some(PathBuf::from(p));
    }
    let name = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };
    let p = std::env::current_exe().ok()?.parent()?.join(name);
    p.exists().then_some(p)
}

/// 表紙の PNG を返す。ffmpeg が回転情報も反映するので、縦動画は縦の絵になる。
/// 画素が正方形でない動画も、見た目の縦横比に直す。cancel が立ったら ffmpeg を止める。
pub fn poster_png(video: &Path, work_dir: &Path, cancel: &AtomicBool) -> Result<Vec<u8>, String> {
    let ffmpeg = ffmpeg_path().ok_or("ffmpeg が見つかりません")?;
    let out = work_dir.join("poster.png");
    let log = work_dir.join("ffmpeg.log");
    // 1秒目のコマ（始まりが黒い動画が多いため）。短い動画で取れなければ最初のコマ。
    for seek in ["1", "0"] {
        let _ = std::fs::remove_file(&out);
        let log_file = std::fs::File::create(&log).map_err(|e| format!("作業用のファイルを作れませんでした（{e}）"))?;
        let mut cmd = Command::new(&ffmpeg);
        cmd.args(["-hide_banner", "-loglevel", "error", "-nostdin", "-y", "-ss", seek, "-i"])
            .arg(video)
            .args(["-frames:v", "1", "-update", "1", "-vf", "scale=iw*sar:ih,setsar=1,format=rgb24"])
            .arg(&out)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(log_file));
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = cmd.spawn().map_err(|e| format!("ffmpeg を動かせませんでした（{e}）"))?;
        let started = Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) => {}
                Err(e) => return Err(format!("ffmpeg の終わりを待てませんでした（{e}）")),
            }
            if cancel.load(Ordering::Relaxed) {
                let _ = child.kill();
                let _ = child.wait();
                return Err("やめました".into());
            }
            if started.elapsed() > POSTER_TIMEOUT {
                let _ = child.kill();
                let _ = child.wait();
                return Err("表紙のコマを取り出すのに時間がかかりすぎました".into());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        if let Ok(bytes) = std::fs::read(&out) {
            if !bytes.is_empty() {
                let _ = std::fs::remove_file(&out);
                return Ok(bytes);
            }
        }
        if seek == "0" {
            let msg = std::fs::read_to_string(&log).unwrap_or_default();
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
