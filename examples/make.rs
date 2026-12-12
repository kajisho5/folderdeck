//! 開発用：画面を使わずにパワポを作る。`cargo run --example make -- <フォルダ> [light] [black] [cover] [43]`
use std::sync::atomic::AtomicBool;
use folderdeck::{job, settings::*};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let root = std::path::PathBuf::from(&args[1]);
    let mut s = Settings::default();
    for a in &args[2..] {
        match a.as_str() {
            "light" => s.quality = Quality::Light,
            "black" => s.background = Background::Black,
            "cover" => s.fit = Fit::Cover,
            "43" => s.aspect = Aspect::Standard,
            "plain" => s.title_and_sections = false,
            _ => {}
        }
    }
    let a = job::analyze(&root, &s).unwrap();
    println!("slides={} images={} videos={} pdfs={}({}p) folders={}", a.slide_count(s.title_and_sections), a.plan.counts.images, a.plan.counts.videos, a.plan.counts.pdfs, a.pdf_page_total, a.plan.counts.folders);
    let cancel = AtomicBool::new(false);
    let sum = job::build(&a, &s, &cancel, |job::Progress::Step { done, total, label }| eprintln!("{done}/{total} {label}")).unwrap().unwrap();
    println!("{} slides={} bytes={}", sum.output.display(), sum.slides, sum.bytes);
    for k in &sum.skipped { println!("skip {} : {}", k.path.display(), k.reason); }
    for n in &sum.notes { println!("note {n}"); }
}
