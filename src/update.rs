//! 自動アップデート。
//!
//! 1. 起動時と、その後6時間ごとに GitHub のリリースを見て、新しいバージョンがあるか調べる
//! 2. あれば zip をダウンロードし、同じリリースの SHA256SUMS.txt と照合する（壊れていたら使わない）
//! 3. exe の隣で、今のファイルを「〜.old」に名前を変えてから新しいファイルに入れ替える
//!    （Windows は動いている exe を上書きできないが、名前の変更はできる）
//!    途中で失敗したら全部元に戻す
//! 4. 次に開いたときから新しいバージョン。「再起動」ですぐ切り替えることもできる
//! 5. 起動時に「〜.old」を片付ける

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;
use sha2::{Digest, Sha256};

pub const REPO: &str = "kajisho5/folderdeck";
pub const RELEASES_PAGE: &str = "https://github.com/kajisho5/folderdeck/releases/latest";
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");
const STAGING: &str = ".folderdeck-update";

#[derive(Debug, Clone)]
pub struct Release {
    pub version: String,
    zip_url: String,
    zip_name: String,
    sums_url: String,
}

#[derive(Deserialize)]
struct ApiRelease {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<ApiAsset>,
}

#[derive(Deserialize)]
struct ApiAsset {
    name: String,
    browser_download_url: String,
}

/// "1.2.10" のような番号を数の並びにする。数でないところがあれば None
pub fn parse_version(v: &str) -> Option<Vec<u64>> {
    let v = v.trim().trim_start_matches('v');
    v.split('.').map(|p| p.parse::<u64>().ok()).collect()
}

pub fn is_newer(candidate: &str, current: &str) -> bool {
    match (parse_version(candidate), parse_version(current)) {
        (Some(a), Some(b)) => a > b,
        _ => false,
    }
}

fn agent() -> ureq::Agent {
    // Windows の証明書ストアを使う（会社のプロキシなどが入れた証明書もそのまま信頼される）
    let tls = ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::NativeTls)
        .root_certs(ureq::tls::RootCerts::PlatformVerifier)
        .build();
    ureq::Agent::config_builder()
        .tls_config(tls)
        .timeout_global(Some(Duration::from_secs(600)))
        .user_agent(format!("folderdeck/{CURRENT}"))
        .build()
        .new_agent()
}

/// 新しいバージョンがあれば返す。ネットにつながっていないときは Err（画面には出さない）
pub fn check() -> Result<Option<Release>, String> {
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let mut res = agent()
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(|e| format!("更新の確認ができませんでした（{e}）"))?;
    let rel: ApiRelease = res.body_mut().read_json().map_err(|e| format!("更新の情報を読めませんでした（{e}）"))?;
    if rel.draft || rel.prerelease || !is_newer(&rel.tag_name, CURRENT) {
        return Ok(None);
    }
    let zip = rel.assets.iter().find(|a| a.name.ends_with("-windows-x64.zip"));
    let sums = rel.assets.iter().find(|a| a.name == "SHA256SUMS.txt");
    match (zip, sums) {
        (Some(z), Some(s)) => Ok(Some(Release {
            version: rel.tag_name.trim_start_matches('v').to_string(),
            zip_url: z.browser_download_url.clone(),
            zip_name: z.name.clone(),
            sums_url: s.browser_download_url.clone(),
        })),
        _ => Err("新しいバージョンの配布ファイルが見つかりませんでした".into()),
    }
}

/// 起動したときの exe の場所。更新で今の exe を「〜.old」に名前を変えたあとも、元の場所を指すように最初に覚えておく。
static EXE: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();

/// 起動直後に呼んでおく
pub fn remember_exe() {
    EXE.get_or_init(|| std::env::current_exe().ok());
}

fn exe_path() -> Result<PathBuf, String> {
    remember_exe();
    EXE.get().cloned().flatten().ok_or_else(|| "アプリの場所が分かりません".to_string())
}

pub fn app_dir() -> Result<PathBuf, String> {
    exe_path()?.parent().map(Path::to_path_buf).ok_or_else(|| "アプリの場所が分かりません".to_string())
}

/// ダウンロード・照合・展開・入れ替えまで。progress には 0.0〜1.0 を渡す。
pub fn download_and_install(release: &Release, progress: impl FnMut(f32)) -> Result<(), String> {
    let dir = app_dir()?;
    let staging = dir.join(STAGING);
    let r = download_and_install_inner(release, progress, &dir, &staging);
    // うまくいってもいかなくても、作業用フォルダは残さない
    let _ = std::fs::remove_dir_all(&staging);
    r
}

fn download_and_install_inner(
    release: &Release,
    mut progress: impl FnMut(f32),
    dir: &Path,
    staging: &Path,
) -> Result<(), String> {
    let dir = dir.to_path_buf();
    let staging = staging.to_path_buf();
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging).map_err(|e| not_writable(&dir, e))?;

    let a = agent();
    let sums = a
        .get(&release.sums_url)
        .call()
        .map_err(|e| format!("ダウンロードできませんでした（{e}）"))?
        .body_mut()
        .read_to_string()
        .map_err(|e| format!("ダウンロードできませんでした（{e}）"))?;
    let expected = expected_hash(&sums, &release.zip_name).ok_or("照合用の情報に、配布ファイルの記載がありません")?;

    let zip_path = staging.join("download.zip");
    let res = a.get(&release.zip_url).call().map_err(|e| format!("ダウンロードできませんでした（{e}）"))?;
    let total: Option<u64> = res
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok());
    let mut reader = res.into_body().into_reader();
    let mut file = std::fs::File::create(&zip_path).map_err(|e| not_writable(&dir, e))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    let mut got = 0u64;
    loop {
        let n = reader.read(&mut buf).map_err(|e| format!("ダウンロードが途中で切れました（{e}）"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        file.write_all(&buf[..n]).map_err(|e| not_writable(&dir, e))?;
        got += n as u64;
        if let Some(t) = total {
            // 1% 進むごとに知らせる（細かく送りすぎない）
            let pct = got * 100 / t.max(1);
            if pct != (got - n as u64) * 100 / t.max(1) {
                progress((got as f32 / t as f32).min(1.0) * 0.9);
            }
        }
    }
    file.sync_all().map_err(|e| not_writable(&dir, e))?;
    drop(file);
    let actual = hex(&hasher.finalize());
    if !actual.eq_ignore_ascii_case(&expected) {
        let _ = std::fs::remove_dir_all(&staging);
        return Err("ダウンロードしたファイルが壊れていたので、更新をやめました".into());
    }

    let unpacked = staging.join("new");
    extract_package(&zip_path, &unpacked)?;
    // 利用者が exe の名前を変えて使っているときは、その名前の exe を入れ替える
    // （そうしないと古い exe が残り、起動するたびに更新をやり直してしまう）
    if let Some(current) = exe_path()?.file_name()
        && current != exe_name()
    {
        std::fs::rename(unpacked.join(exe_name()), unpacked.join(current))
            .map_err(|e| format!("更新ファイルを用意できませんでした（{e}）"))?;
    }
    progress(0.95);
    install_from(&unpacked, &dir)?;
    let _ = std::fs::remove_dir_all(&staging);
    progress(1.0);
    Ok(())
}

fn not_writable(dir: &Path, e: std::io::Error) -> String {
    format!("{} に書き込めないため更新できません（{e}）", dir.display())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// "ハッシュ  ファイル名" の行から、指定のファイルのハッシュを取り出す
pub fn expected_hash(sums: &str, name: &str) -> Option<String> {
    sums.lines().find_map(|line| {
        let mut parts = line.split_whitespace();
        let h = parts.next()?;
        let n = parts.next()?.trim_start_matches('*');
        (n == name && h.len() == 64).then(|| h.to_string())
    })
}

/// zip の中の「folderdeck-v○○/」の下身を dest に出す
fn extract_package(zip_path: &Path, dest: &Path) -> Result<(), String> {
    let f = std::fs::File::open(zip_path).map_err(|e| format!("ダウンロードしたファイルを開けません（{e}）"))?;
    let mut zip = zip::ZipArchive::new(f).map_err(|e| format!("ダウンロードしたファイルを開けません（{e}）"))?;
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).map_err(|e| format!("展開できませんでした（{e}）"))?;
        // 危ないパス（../ など）は enclosed_name が弾く
        let Some(rel) = entry.enclosed_name() else { continue };
        let mut comps = rel.components();
        comps.next(); // いちばん上の「folderdeck-v○○」フォルダを外す
        let inner: PathBuf = comps.collect();
        if inner.as_os_str().is_empty() {
            continue;
        }
        let out = dest.join(&inner);
        if entry.is_dir() {
            std::fs::create_dir_all(&out).map_err(|e| format!("展開できませんでした（{e}）"))?;
            continue;
        }
        if let Some(p) = out.parent() {
            std::fs::create_dir_all(p).map_err(|e| format!("展開できませんでした（{e}）"))?;
        }
        let mut w = std::fs::File::create(&out).map_err(|e| format!("展開できませんでした（{e}）"))?;
        std::io::copy(&mut entry, &mut w).map_err(|e| format!("展開できませんでした（{e}）"))?;
    }
    if !dest.join(exe_name()).exists() {
        return Err("ダウンロードしたファイルに本体が入っていませんでした".into());
    }
    Ok(())
}

fn exe_name() -> &'static str {
    if cfg!(windows) { "folderdeck.exe" } else { "folderdeck" }
}

fn old_name(p: &Path) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(".old");
    PathBuf::from(s)
}

fn list_files(root: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d)? {
            let e = e?;
            if e.file_type()?.is_dir() {
                stack.push(e.path());
            } else {
                out.push(e.path().strip_prefix(root).expect("root の下").to_path_buf());
            }
        }
    }
    out.sort();
    Ok(out)
}

/// new_dir のファイルで app_dir を入れ替える。失敗したら元に戻す。
pub fn install_from(new_dir: &Path, app_dir: &Path) -> Result<(), String> {
    let files = list_files(new_dir).map_err(|e| format!("更新ファイルを読めませんでした（{e}）"))?;
    // 入れ替えた記録（戻すため）：(場所, 元のファイルを .old にしたか)
    let mut done: Vec<(PathBuf, bool)> = Vec::new();
    let result = (|| -> std::io::Result<()> {
        for rel in &files {
            let target = app_dir.join(rel);
            if let Some(p) = target.parent() {
                std::fs::create_dir_all(p)?;
            }
            let backup = old_name(&target);
            let had = target.exists();
            if had {
                let _ = std::fs::remove_file(&backup);
                std::fs::rename(&target, &backup)?;
            }
            done.push((target.clone(), had));
            std::fs::rename(new_dir.join(rel), &target).or_else(|_| std::fs::copy(new_dir.join(rel), &target).map(|_| ()))?;
        }
        Ok(())
    })();
    if let Err(e) = result {
        for (target, had) in done.into_iter().rev() {
            let _ = std::fs::remove_file(&target);
            if had {
                let _ = std::fs::rename(old_name(&target), &target);
            }
        }
        return Err(format!("入れ替えに失敗したので元に戻しました（{e}）"));
    }
    // 自分で作った「〜.old」だけを、次の起動時に片付けられるよう記録しておく
    let mut list = read_old_list(app_dir);
    for (target, had) in &done {
        if let (true, Ok(rel)) = (*had, target.strip_prefix(app_dir))
            && !list.iter().any(|r| r == rel)
        {
            list.push(rel.to_path_buf());
        }
    }
    let _ = write_old_list(app_dir, &list);
    Ok(())
}

/// 片付ける「〜.old」の記録（アプリのフォルダからの相対パスを1行ずつ）
const OLD_LIST: &str = ".folderdeck-old.txt";

/// 記録を始める前（バージョン 0.1.1 まで）の更新で「〜.old」になりうるファイル
const LEGACY_FILES: &[&str] = &["folderdeck.exe", "pdfium.dll", "ffmpeg.exe", "はじめにお読みください.txt"];

fn read_old_list(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_to_string(dir.join(OLD_LIST))
        .unwrap_or_default()
        .lines()
        .map(PathBuf::from)
        // アプリのフォルダの外を指す行は使わない
        .filter(|p| !p.as_os_str().is_empty() && p.components().all(|c| matches!(c, std::path::Component::Normal(_))))
        .collect()
}

fn write_old_list(dir: &Path, list: &[PathBuf]) -> std::io::Result<()> {
    let path = dir.join(OLD_LIST);
    if list.is_empty() {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    let text: String = list.iter().map(|p| format!("{}\n", p.to_string_lossy())).collect();
    std::fs::write(path, text)
}

/// 前回の更新で残った「〜.old」と作業フォルダを片付ける（起動時）
pub fn cleanup_leftovers() {
    if let Ok(dir) = app_dir() {
        cleanup_in(&dir);
    }
}

/// 自分で作った「〜.old」だけを消す。利用者のファイルには触らない。
/// 消せなかったもの（前のバージョンがまだ動いているなど）は、次の起動時にまた試す。
fn cleanup_in(dir: &Path) {
    let _ = std::fs::remove_dir_all(dir.join(STAGING));
    let mut targets = read_old_list(dir);
    let legacy = LEGACY_FILES.iter().map(PathBuf::from);
    // LICENSES がリンクになっているときは、リンク先のファイルに触らないよう読まない
    let licenses_dir = dir.join("LICENSES");
    let is_link = std::fs::symlink_metadata(&licenses_dir).map(|m| m.file_type().is_symlink()).unwrap_or(true);
    let licenses = (if is_link { Err(std::io::Error::other("link")) } else { std::fs::read_dir(&licenses_dir) })
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name();
            let base = name.to_string_lossy().strip_suffix(".old")?.to_string();
            Some(Path::new("LICENSES").join(base))
        });
    for rel in legacy.chain(licenses) {
        if !targets.contains(&rel) {
            targets.push(rel);
        }
    }
    let remaining: Vec<PathBuf> = targets
        .into_iter()
        .filter(|rel| match std::fs::remove_file(old_name(&dir.join(rel))) {
            Ok(()) => false,
            Err(e) => e.kind() != std::io::ErrorKind::NotFound,
        })
        .collect();
    let _ = write_old_list(dir, &remaining);
}

/// 更新が効く置き方か（開発中の実行ファイルや、zip から入れていないときは更新しない）
pub fn is_installed_package() -> bool {
    cfg!(all(windows, not(debug_assertions)))
        && app_dir().map(|d| d.join("pdfium.dll").exists() && d.join("ffmpeg.exe").exists()).unwrap_or(false)
}

/// 新しい exe を起動する（この後、今の窓は閉じる）
pub fn restart() -> Result<(), String> {
    let exe = exe_path()?;
    std::process::Command::new(exe).spawn().map(|_| ()).map_err(|e| format!("再起動できませんでした（{e}）"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert!(is_newer("v0.2.0", "0.1.9"));
        assert!(is_newer("0.1.10", "0.1.9"));
        assert!(!is_newer("v0.1.0", "0.1.0"));
        assert!(!is_newer("v0.1.0-beta", "0.0.1"));
    }

    #[test]
    fn sums() {
        let h = "a".repeat(64);
        let s = format!("{h}  folderdeck-v0.2.0-windows-x64.zip\n{}  other.zip\n", "b".repeat(64));
        assert_eq!(expected_hash(&s, "folderdeck-v0.2.0-windows-x64.zip"), Some(h));
        assert_eq!(expected_hash(&s, "none.zip"), None);
    }

    #[test]
    fn install_swaps_and_keeps_old() {
        let base = std::env::temp_dir().join(format!("fd-upd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (app, new) = (base.join("app"), base.join("new"));
        std::fs::create_dir_all(app.join("LICENSES")).unwrap();
        std::fs::create_dir_all(new.join("LICENSES")).unwrap();
        std::fs::write(app.join("folderdeck.exe"), "old").unwrap();
        std::fs::write(app.join("folderdeck-settings.json"), "keep").unwrap();
        std::fs::write(new.join("folderdeck.exe"), "new").unwrap();
        std::fs::write(new.join("LICENSES/a.txt"), "lic").unwrap();
        install_from(&new, &app).unwrap();
        assert_eq!(std::fs::read_to_string(app.join("folderdeck.exe")).unwrap(), "new");
        assert_eq!(std::fs::read_to_string(app.join("folderdeck.exe.old")).unwrap(), "old");
        assert_eq!(std::fs::read_to_string(app.join("folderdeck-settings.json")).unwrap(), "keep");
        assert_eq!(std::fs::read_to_string(app.join("LICENSES/a.txt")).unwrap(), "lic");
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn cleanup_removes_only_own_old_files() {
        let base = std::env::temp_dir().join(format!("fd-clean-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (app, new) = (base.join("app"), base.join("new"));
        std::fs::create_dir_all(app.join("LICENSES")).unwrap();
        std::fs::create_dir_all(app.join("仕事")).unwrap();
        std::fs::create_dir_all(new.join("tools")).unwrap();
        std::fs::write(app.join("folderdeck.exe"), "old").unwrap();
        std::fs::write(app.join("tools.txt"), "x").unwrap();
        std::fs::create_dir_all(app.join("tools")).unwrap();
        std::fs::write(app.join("tools/x.bin"), "old").unwrap();
        std::fs::write(new.join("folderdeck.exe"), "new").unwrap();
        std::fs::write(new.join("tools/x.bin"), "new").unwrap();
        // 利用者のファイル（exe と同じ場所や、その下のフォルダにある「.old」）
        std::fs::write(app.join("見積.xlsx.old"), "user").unwrap();
        std::fs::write(app.join("仕事/写真.jpg.old"), "user").unwrap();
        // 0.1.1 までの更新が残したもの（記録なし）
        std::fs::write(app.join("pdfium.dll.old"), "legacy").unwrap();
        std::fs::write(app.join("LICENSES/a.txt.old"), "legacy").unwrap();

        install_from(&new, &app).unwrap();
        assert!(app.join("tools/x.bin.old").exists());
        cleanup_in(&app);
        for gone in ["folderdeck.exe.old", "tools/x.bin.old", "pdfium.dll.old", "LICENSES/a.txt.old", OLD_LIST] {
            assert!(!app.join(gone).exists(), "{gone} が残っている");
        }
        assert!(app.join("見積.xlsx.old").exists());
        assert!(app.join("仕事/写真.jpg.old").exists());
        assert_eq!(std::fs::read_to_string(app.join("folderdeck.exe")).unwrap(), "new");
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn extract_strips_top_folder() {
        let base = std::env::temp_dir().join(format!("fd-zip-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let zp = base.join("p.zip");
        let mut z = zip::ZipWriter::new(std::fs::File::create(&zp).unwrap());
        let o = zip::write::SimpleFileOptions::default();
        z.start_file(format!("folderdeck-v9.9.9/{}", exe_name()), o).unwrap();
        z.write_all(b"bin").unwrap();
        z.start_file("folderdeck-v9.9.9/LICENSES/x.txt", o).unwrap();
        z.write_all(b"x").unwrap();
        z.start_file("../evil.txt", o).unwrap();
        z.write_all(b"no").unwrap();
        z.finish().unwrap();
        extract_package(&zp, &base.join("out")).unwrap();
        assert_eq!(std::fs::read(base.join("out").join(exe_name())).unwrap(), b"bin");
        assert!(base.join("out/LICENSES/x.txt").exists());
        assert!(!base.join("evil.txt").exists());
        std::fs::remove_dir_all(&base).unwrap();
    }
}
