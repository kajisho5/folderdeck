// Windows の exe にアイコンと、著作権などのファイル情報を埋め込む
fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon.ico")
            .set("ProductName", "folderdeck")
            .set("FileDescription", "フォルダ→パワポ")
            .set("CompanyName", "SEVENTHWELL")
            .set("LegalCopyright", "© 2026 SEVENTHWELL");
        res.compile().expect("exe にアイコンとファイル情報を入れられませんでした");
    }
}
