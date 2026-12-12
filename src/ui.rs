//! 画面（案A：画面1枚で、フォルダを落として「パワポを作る」を押す）

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::Arc;

use eframe::egui::{
    self, Align, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Layout, Margin, RichText,
    Sense, Stroke, Vec2,
};

use folderdeck::job::{self, Analysis, Progress, Summary};
use folderdeck::scan;
use folderdeck::settings::*;
use folderdeck::update;

const INK: Color32 = Color32::from_rgb(0x1B, 0x1D, 0x21);
const SUB: Color32 = Color32::from_rgb(0x3D, 0x43, 0x4A);
const FAINT: Color32 = Color32::from_rgb(0x5A, 0x61, 0x69);
const LINE: Color32 = Color32::from_rgb(0xC9, 0xCE, 0xD4);
const DASH: Color32 = Color32::from_rgb(0x9A, 0xA3, 0xAC);
const DROP_BG: Color32 = Color32::from_rgb(0xFA, 0xFB, 0xFC);
const ACCENT: Color32 = Color32::from_rgb(0x0E, 0x7C, 0x66);
const ACCENT_SOFT: Color32 = Color32::from_rgb(0xE6, 0xF2, 0xEF);
const WARN: Color32 = Color32::from_rgb(0x8A, 0x3B, 0x00);

fn bold() -> FontFamily {
    FontFamily::Name("bold".into())
}

enum Msg {
    Analyzed(u64, Result<Analysis, String>),
    Progress { done: usize, total: usize, label: String },
    Finished(Result<Option<Summary>, String>),
    UpdateFound(update::Release),
    /// 確認できて、新しいバージョンは無かった
    UpdateNone,
    UpdateProgress(f32),
    UpdateDone(Result<String, String>),
}

/// 自動アップデートの状態（画面のいちばん下に出す）
enum UpdateState {
    Idle,
    Downloading { version: String, frac: f32 },
    Installed { version: String },
    Failed(String),
}

enum Phase {
    Empty,
    Counting,
    Ready,
    Working { done: usize, total: usize, label: String },
    Cancelling,
    Done(Summary),
    Cancelled,
    Failed(String),
}

pub struct App {
    settings: Settings,
    settings_error: Option<String>,
    folder: Option<PathBuf>,
    analysis: Option<Analysis>,
    phase: Phase,
    generation: u64,
    cancel: Arc<AtomicBool>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    show_skipped: bool,
    /// 保存先のファイル名（毎回の描画でディスクを見に行かないよう、読み込みと完成のときだけ決める）
    save_name: Option<String>,
    /// 今の作業を変えずに知らせたいこと（作業中にファイルを落とした、など）
    notice: Option<String>,
    build_thread: Option<std::thread::JoinHandle<()>>,
    ctx_for_threads: egui::Context,
    update: UpdateState,
    last_update_check: Option<std::time::Instant>,
}

const UPDATE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(6 * 60 * 60);

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> App {
        update::remember_exe();
        setup_style(&cc.egui_ctx);
        let (tx, rx) = channel();
        let mut app = App {
            settings: Settings::load(),
            settings_error: None,
            folder: None,
            analysis: None,
            phase: Phase::Empty,
            generation: 0,
            cancel: Arc::new(AtomicBool::new(false)),
            tx,
            rx,
            show_skipped: false,
            save_name: None,
            notice: None,
            build_thread: None,
            ctx_for_threads: cc.egui_ctx.clone(),
            update: UpdateState::Idle,
            last_update_check: None,
        };
        if update::is_installed_package() {
            update::cleanup_leftovers();
        }
        // exe のアイコンにフォルダを落として起動したときは、そのフォルダを読み込む
        if let Some(arg) = std::env::args_os().nth(1) {
            app.open_folder(&cc.egui_ctx, PathBuf::from(arg));
        }
        app
    }

    fn busy(&self) -> bool {
        matches!(self.phase, Phase::Counting | Phase::Working { .. } | Phase::Cancelling)
    }

    fn open_folder(&mut self, ctx: &egui::Context, path: PathBuf) {
        if !path.is_dir() {
            // 読み込み済みのフォルダや作業中の内容はそのままにして、知らせるだけにする
            self.notice = Some("フォルダを落としてください（ファイルは1つずつではなく、フォルダごと渡します）".into());
            return;
        }
        self.notice = None;
        self.save_name = None;
        self.folder = Some(path);
        self.analyze(ctx);
    }

    fn analyze(&mut self, ctx: &egui::Context) {
        let Some(folder) = self.folder.clone() else { return };
        self.generation += 1;
        let generation = self.generation;
        self.analysis = None;
        self.phase = Phase::Counting;
        self.show_skipped = false;
        let settings = self.settings;
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let r = job::analyze(&folder, &settings);
            let _ = tx.send(Msg::Analyzed(generation, r));
            ctx.request_repaint();
        });
    }

    fn start_build(&mut self, ctx: &egui::Context) {
        let Some(analysis) = self.analysis.clone() else { return };
        let settings = self.settings;
        let total = analysis.slide_count(settings.title_and_sections);
        self.phase = Phase::Working { done: 0, total, label: String::new() };
        self.show_skipped = false;
        self.notice = None;
        self.cancel = Arc::new(AtomicBool::new(false));
        let cancel = self.cancel.clone();
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        self.build_thread = Some(std::thread::spawn(move || {
            let tx2 = tx.clone();
            let ctx2 = ctx.clone();
            let mut last = std::time::Instant::now() - std::time::Duration::from_secs(1);
            let mut last_label = String::new();
            let r = job::build(&analysis, &settings, &cancel, |Progress::Step { done, total, label }| {
                // 画面の書き換えは 1秒に20回まで。ただし扱うファイルが変わったときは必ず知らせる
                // （大きな動画の前で、前のファイル名のまま止まって見えないように）
                if last.elapsed().as_millis() >= 50 || done == total || label != last_label {
                    last = std::time::Instant::now();
                    last_label.clone_from(&label);
                    let _ = tx2.send(Msg::Progress { done, total, label });
                    ctx2.request_repaint();
                }
            });
            let _ = tx.send(Msg::Finished(r));
            ctx.request_repaint();
        }));
    }

    fn receive(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Analyzed(generation, r) => {
                    if generation != self.generation {
                        continue; // 古い数え結果は捨てる
                    }
                    match r {
                        Ok(a) => {
                            self.save_name = Some(scan::display_name(&job::output_path(&a.plan.root)));
                            self.analysis = Some(a);
                            self.phase = Phase::Ready;
                        }
                        Err(e) => self.phase = Phase::Failed(e),
                    }
                }
                Msg::Progress { done, total, label } => {
                    if let Phase::Working { .. } = self.phase {
                        self.phase = Phase::Working { done, total, label };
                    }
                }
                Msg::UpdateFound(release) => {
                    self.update = UpdateState::Downloading { version: release.version.clone(), frac: 0.0 };
                    self.download_update(release);
                }
                Msg::UpdateProgress(f) => {
                    if let UpdateState::Downloading { frac, .. } = &mut self.update {
                        *frac = f;
                    }
                }
                Msg::UpdateNone => {
                    if let UpdateState::Failed(_) = self.update {
                        self.update = UpdateState::Idle;
                    }
                }
                Msg::UpdateDone(r) => {
                    self.update = match r {
                        Ok(version) => UpdateState::Installed { version },
                        Err(e) => UpdateState::Failed(e),
                    };
                }
                Msg::Finished(r) => {
                    self.build_thread = None;
                    // 次に作るときの保存先（同じ名前ができたので「(2)」になる）
                    self.save_name = self.folder.as_ref().map(|f| scan::display_name(&job::output_path(f)));
                    self.phase = match r {
                        Ok(Some(summary)) => Phase::Done(summary),
                        Ok(None) => Phase::Cancelled,
                        Err(e) => Phase::Failed(e),
                    };
                }
            }
        }
    }

    /// 起動時と6時間ごとに、新しいバージョンがあるか調べる（zip から入れた exe のときだけ）
    fn maybe_check_update(&mut self, ctx: &egui::Context) {
        // 失敗したあとも、次の確認の時刻になったらまた試す
        if !update::is_installed_package() || !matches!(self.update, UpdateState::Idle | UpdateState::Failed(_)) {
            return;
        }
        if self.last_update_check.is_some_and(|t| t.elapsed() < UPDATE_INTERVAL) {
            return;
        }
        self.last_update_check = Some(std::time::Instant::now());
        let tx = self.tx.clone();
        let ctx2 = ctx.clone();
        std::thread::spawn(move || {
            // ネットにつながっていないなどで確認できないときは、何も出さない（次の確認でまた試す）
            match update::check() {
                Ok(Some(release)) => {
                    let _ = tx.send(Msg::UpdateFound(release));
                    ctx2.request_repaint();
                }
                Ok(None) => {
                    let _ = tx.send(Msg::UpdateNone);
                    ctx2.request_repaint();
                }
                Err(_) => {}
            }
        });
        ctx.request_repaint_after(UPDATE_INTERVAL);
    }

    fn download_update(&mut self, release: update::Release) {
        let tx = self.tx.clone();
        let ctx = self.ctx_for_threads.clone();
        std::thread::spawn(move || {
            let tx2 = tx.clone();
            let ctx2 = ctx.clone();
            let r = update::download_and_install(&release, |f| {
                let _ = tx2.send(Msg::UpdateProgress(f));
                ctx2.request_repaint();
            });
            let _ = tx.send(Msg::UpdateDone(r.map(|_| release.version.clone())));
            ctx.request_repaint();
        });
    }

    fn update_status(&mut self, ui: &mut egui::Ui) {
        match &self.update {
            UpdateState::Idle => {}
            UpdateState::Downloading { version, frac } => {
                ui.label(
                    RichText::new(format!("新しいバージョン {version} をダウンロードしています（{:.0}%）", frac * 100.0))
                        .size(12.0)
                        .color(SUB),
                );
            }
            UpdateState::Installed { version } => {
                let version = version.clone();
                ui.label(RichText::new(format!("バージョン {version} に更新しました。次に開いたときから使えます")).size(12.0).color(ACCENT));
                let can_restart = !self.busy();
                if ui.add_enabled(can_restart, egui::Button::new(RichText::new("今すぐ再起動").size(12.0)).small()).clicked() {
                    match update::restart() {
                        Ok(()) => ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close),
                        Err(e) => self.update = UpdateState::Failed(e),
                    }
                }
            }
            UpdateState::Failed(e) => {
                ui.label(RichText::new(format!("更新できませんでした：{e}")).size(12.0).color(WARN));
                ui.hyperlink_to(RichText::new("ダウンロードページ").size(12.0), update::RELEASES_PAGE);
            }
        }
    }

    /// 作っている途中なら止めて、作りかけのファイルが片付くまで待つ（窓を閉じたとき）
    fn stop_build_and_wait(&mut self) {
        if let Some(h) = self.build_thread.take() {
            self.cancel.store(true, Ordering::Relaxed);
            let _ = h.join();
        }
    }

    fn save_settings(&mut self) {
        self.settings_error = self.settings.save().err().map(|e| format!("設定を保存できませんでした（{e}）"));
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.stop_build_and_wait();
    }
}

fn setup_style(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    fonts.font_data.insert(
        "noto".into(),
        Arc::new(FontData::from_static(include_bytes!("../assets/fonts/NotoSansJP-Regular-subset.otf"))),
    );
    fonts.font_data.insert(
        "noto-bold".into(),
        Arc::new(FontData::from_static(include_bytes!("../assets/fonts/NotoSansJP-Bold-subset.otf"))),
    );
    // 同梱フォントに無い珍しい漢字は、Windows 標準の日本語フォントで表示する
    let mut fallbacks = Vec::new();
    for (i, p) in ["C:\\Windows\\Fonts\\YuGothM.ttc", "C:\\Windows\\Fonts\\meiryo.ttc"].iter().enumerate() {
        if let Ok(bytes) = std::fs::read(p) {
            let key = format!("system-{i}");
            fonts.font_data.insert(key.clone(), Arc::new(FontData::from_owned(bytes)));
            fallbacks.push(key);
            break;
        }
    }
    let prop = fonts.families.entry(FontFamily::Proportional).or_default();
    prop.insert(0, "noto".into());
    prop.extend(fallbacks.iter().cloned());
    let mono = fonts.families.entry(FontFamily::Monospace).or_default();
    mono.push("noto".into());
    mono.extend(fallbacks.iter().cloned());
    let mut b = vec!["noto-bold".to_string(), "noto".to_string()];
    b.extend(fallbacks);
    fonts.families.insert(bold(), b);
    ctx.set_fonts(fonts);

    ctx.set_visuals(egui::Visuals::light());
    ctx.global_style_mut(|style| {
        style.text_styles.insert(egui::TextStyle::Body, FontId::proportional(13.5));
        style.text_styles.insert(egui::TextStyle::Button, FontId::proportional(13.5));
        style.text_styles.insert(egui::TextStyle::Small, FontId::proportional(11.5));
        style.text_styles.insert(egui::TextStyle::Monospace, FontId::monospace(12.0));
        style.spacing.button_padding = Vec2::new(14.0, 7.0);
        style.spacing.interact_size.y = 34.0;
        style.spacing.item_spacing = Vec2::new(10.0, 8.0);
        let v = &mut style.visuals;
        v.panel_fill = Color32::WHITE;
        v.window_fill = Color32::WHITE;
        v.override_text_color = Some(INK);
        v.selection.bg_fill = ACCENT_SOFT;
        v.selection.stroke = Stroke::new(1.0, ACCENT);
        let r = CornerRadius::same(3);
        for w in [&mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open] {
            w.corner_radius = r;
        }
        v.widgets.inactive.bg_stroke = Stroke::new(1.0, LINE);
        v.widgets.inactive.weak_bg_fill = Color32::WHITE;
        v.widgets.inactive.bg_fill = Color32::WHITE;
        v.widgets.hovered.bg_stroke = Stroke::new(1.0, INK);
        v.widgets.hovered.weak_bg_fill = Color32::from_rgb(0xF3, 0xF4, 0xF6);
        v.widgets.active.bg_stroke = Stroke::new(1.0, INK);
        v.widgets.open.bg_stroke = Stroke::new(1.0, INK);
        v.window_corner_radius = r;
        v.menu_corner_radius = r;
        v.popup_shadow = egui::epaint::Shadow { offset: [0, 2], blur: 8, spread: 0, color: Color32::from_black_alpha(30) };
    });
}

fn dashed_rect(painter: &egui::Painter, rect: egui::Rect, color: Color32) {
    let stroke = Stroke::new(1.5, color);
    let (dash, gap) = (6.0, 4.0);
    let edge = |a: egui::Pos2, b: egui::Pos2| {
        let len = a.distance(b);
        let dir = (b - a) / len;
        let mut t = 0.0;
        while t < len {
            let e = (t + dash).min(len);
            painter.line_segment([a + dir * t, a + dir * e], stroke);
            t += dash + gap;
        }
    };
    let r = rect.shrink(0.75);
    edge(r.left_top(), r.right_top());
    edge(r.right_top(), r.right_bottom());
    edge(r.right_bottom(), r.left_bottom());
    edge(r.left_bottom(), r.left_top());
}

fn folder_icon(painter: &egui::Painter, center: egui::Pos2) {
    let s = Stroke::new(1.6, INK);
    let p = |x: f32, y: f32| center + Vec2::new(x, y);
    let outline = vec![p(-15.0, -10.0), p(-5.0, -10.0), p(-1.0, -6.0), p(15.0, -6.0), p(15.0, 12.0), p(-15.0, 12.0), p(-15.0, -10.0)];
    painter.add(egui::Shape::line(outline, s));
    painter.line_segment([p(0.0, 8.0), p(0.0, -1.0)], s);
    painter.add(egui::Shape::line(vec![p(-4.0, 3.0), p(0.0, -1.0), p(4.0, 3.0)], s));
}

fn human_bytes(b: u64) -> String {
    let mb = b as f64 / 1_000_000.0;
    if mb >= 1000.0 {
        format!("{:.1}GB", mb / 1000.0)
    } else if mb >= 10.0 {
        format!("{mb:.0}MB")
    } else {
        format!("{mb:.1}MB")
    }
}

fn open_path(path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    let r = std::process::Command::new("explorer").arg(path).spawn();
    #[cfg(not(windows))]
    let r = std::process::Command::new("xdg-open").arg(path).spawn();
    r.map(|_| ()).map_err(|e| format!("開けませんでした（{e}）"))
}

fn reveal_path(path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    let r = {
        use std::os::windows::process::CommandExt;
        std::process::Command::new("explorer").raw_arg(format!("/select,\"{}\"", path.display())).spawn()
    };
    #[cfg(not(windows))]
    let r = std::process::Command::new("xdg-open").arg(path.parent().unwrap_or(path)).spawn();
    r.map(|_| ()).map_err(|e| format!("開けませんでした（{e}）"))
}

/// options：(値, 閉じているときの短い表示, 開いたときの説明つき表示)
fn combo<T: PartialEq + Copy>(ui: &mut egui::Ui, id: &str, label: &str, value: &mut T, options: &[(T, &str, &str)], enabled: bool) -> bool {
    let mut changed = false;
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 4.0;
        ui.label(RichText::new(label).size(12.0).color(SUB));
        let current = options.iter().find(|(v, _, _)| v == value).map(|(_, l, _)| *l).unwrap_or("");
        ui.add_enabled_ui(enabled, |ui| {
            egui::ComboBox::from_id_salt(id).width(ui.available_width()).selected_text(current).show_ui(ui, |ui| {
                for (v, _, l) in options {
                    if ui.selectable_value(value, *v, *l).changed() {
                        changed = true;
                    }
                }
            });
        });
    });
    changed
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if ctx.input(|i| i.viewport().close_requested()) {
            self.stop_build_and_wait();
        }
        self.receive();
        self.maybe_check_update(&ctx);

        // フォルダのドラッグ＆ドロップ
        let (hovering, dropped) = ctx.input(|i| {
            (!i.raw.hovered_files.is_empty(), i.raw.dropped_files.first().map(|f| f.path().to_path_buf()))
        });
        if let Some(path) = dropped {
            if !self.busy() || matches!(self.phase, Phase::Counting) {
                self.open_folder(&ctx, path);
            }
        }

        egui::Frame::central_panel(ui.style()).fill(Color32::WHITE).inner_margin(Margin::symmetric(24, 18)).show(ui, |ui| {
            let full = ui.available_rect_before_wrap();
            ui.set_min_size(full.size());
            ui.spacing_mut().item_spacing.y = 14.0;

            self.drop_zone(ui, &ctx, hovering);
            self.stats_row(ui);
            self.settings_grid(ui, &ctx);
            self.bottom_row(ui, &ctx);

            ui.with_layout(Layout::bottom_up(Align::Max), |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.horizontal(|ui| {
                    self.update_status(ui);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(RichText::new(format!("© 2026 SEVENTHWELL ・ バージョン {}", update::CURRENT)).size(11.0).color(FAINT));
                    });
                });
                if let Some(e) = &self.settings_error {
                    ui.label(RichText::new(e).size(11.0).color(WARN));
                }
            });
        });
    }
}

impl App {
    fn drop_zone(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, hovering: bool) {
        let extra = match &self.phase {
            Phase::Done(s) if self.show_skipped && !(s.skipped.is_empty() && s.notes.is_empty()) => {
                ((s.skipped.len() + s.notes.len()) as f32 * 18.0).min(72.0) + 8.0
            }
            _ => 0.0,
        };
        let height = 132.0 + extra;
        let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::hover());
        let painter = ui.painter_at(rect);
        let can_drop = !self.busy();
        let fill = if hovering && can_drop { ACCENT_SOFT } else { DROP_BG };
        painter.rect_filled(rect, CornerRadius::same(4), fill);
        dashed_rect(&painter, rect, if hovering && can_drop { ACCENT } else { DASH });

        let inner = rect.shrink2(Vec2::new(20.0, 14.0));
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(inner).layout(Layout::top_down(Align::Center)));
        let ui = &mut child;
        ui.spacing_mut().item_spacing.y = 8.0;

        if hovering && can_drop {
            ui.add_space(38.0);
            ui.label(RichText::new("ここで離すと読み込みます").family(bold()).size(16.0).color(ACCENT));
            return;
        }

        match &self.phase {
            Phase::Empty | Phase::Ready | Phase::Cancelled | Phase::Failed(_) => {
                let center = ui.cursor().center_top() + Vec2::new(0.0, 16.0);
                folder_icon(ui.painter(), egui::pos2(inner.center().x, center.y));
                ui.add_space(34.0);
                let title = if self.folder.is_some() { "別のフォルダをドラッグして入れ替え" } else { "ここにフォルダをドラッグ" };
                ui.label(RichText::new(title).family(bold()).size(16.0));
                if ui.add(egui::Button::new("フォルダを選ぶ…").stroke(Stroke::new(1.0, INK))).clicked() {
                    if let Some(p) = rfd::FileDialog::new().set_title("パワポにするフォルダを選ぶ").pick_folder() {
                        self.open_folder(ctx, p);
                    }
                }
            }
            Phase::Counting => {
                ui.add_space(36.0);
                ui.horizontal(|ui| {
                    ui.add_space((ui.available_width() - 170.0).max(0.0) / 2.0);
                    ui.add(egui::Spinner::new().size(18.0).color(ACCENT));
                    ui.label(RichText::new("中身を数えています…").family(bold()).size(15.0));
                });
            }
            Phase::Working { done, total, label } => {
                let (done, total, label) = (*done, *total, label.clone());
                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                    ui.spacing_mut().item_spacing.y = 8.0;
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(done.to_string()).family(bold()).size(30.0));
                        ui.label(RichText::new(format!("/ {total} 枚")).size(16.0).color(SUB));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.add(egui::Button::new("やめる").stroke(Stroke::new(1.0, INK))).clicked() {
                                self.cancel.store(true, Ordering::Relaxed);
                                self.phase = Phase::Cancelling;
                            }
                        });
                    });
                    let frac = if total == 0 { 0.0 } else { done as f32 / total as f32 };
                    let (bar, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 8.0), Sense::hover());
                    ui.painter().rect_filled(bar, CornerRadius::ZERO, Color32::from_rgb(0xE4, 0xE7, 0xEA));
                    let mut fill = bar;
                    fill.set_width(bar.width() * frac);
                    ui.painter().rect_filled(fill, CornerRadius::ZERO, ACCENT);
                    ui.add(egui::Label::new(RichText::new(label).size(12.0).color(SUB)).truncate());
                });
            }
            Phase::Cancelling => {
                ui.add_space(40.0);
                ui.label(RichText::new("止めています…").family(bold()).size(15.0));
            }
            Phase::Done(summary) => {
                let summary = summary.clone();
                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                    ui.spacing_mut().item_spacing.y = 6.0;
                    ui.label(RichText::new(format!("{}枚のパワポができました", summary.slides)).family(bold()).size(18.0));
                    ui.label(
                        RichText::new(format!("{}（{}）", scan::display_name(&summary.output), human_bytes(summary.bytes)))
                            .monospace()
                            .color(SUB),
                    );
                    ui.horizontal(|ui| {
                        let open = egui::Button::new(RichText::new("パワポを開く").family(bold()).color(Color32::WHITE)).fill(ACCENT);
                        if ui.add(open).clicked() {
                            if let Err(e) = open_path(&summary.output) {
                                self.settings_error = Some(e);
                            }
                        }
                        if ui.add(egui::Button::new("保存場所を開く").stroke(Stroke::new(1.0, INK))).clicked() {
                            if let Err(e) = reveal_path(&summary.output) {
                                self.settings_error = Some(e);
                            }
                        }
                        let n = summary.skipped.len() + summary.notes.len();
                        if n > 0 {
                            let text = if self.show_skipped {
                                format!("飛ばしたもの・注意 {n}件 ▾")
                            } else {
                                format!("飛ばしたもの・注意 {n}件 ▸")
                            };
                            if ui.add(egui::Button::new(RichText::new(text).color(WARN)).frame(false)).clicked() {
                                self.show_skipped = !self.show_skipped;
                            }
                        }
                    });
                    if self.show_skipped {
                        egui::ScrollArea::vertical().max_height(72.0).auto_shrink([false, true]).show(ui, |ui| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            let root = self.folder.clone().unwrap_or_default();
                            for s in &summary.skipped {
                                ui.label(
                                    RichText::new(format!("{}：{}", job::relative_label(&root, &s.path), s.reason))
                                        .size(12.0)
                                        .color(WARN),
                                );
                            }
                            for n in &summary.notes {
                                ui.label(RichText::new(n).size(12.0).color(WARN));
                            }
                        });
                    }
                });
            }
        }
        if let Phase::Failed(e) = &self.phase {
            ui.label(RichText::new(e).size(12.5).color(WARN));
        }
        if let Phase::Cancelled = &self.phase {
            ui.label(RichText::new("途中でやめました。ファイルは作っていません").size(12.5).color(SUB));
        }
        if let Some(n) = &self.notice {
            ui.label(RichText::new(n).size(12.5).color(WARN));
        }
    }

    fn stats_row(&mut self, ui: &mut egui::Ui) {
        let Some(folder) = &self.folder else { return };
        ui.horizontal(|ui| {
            let counts = self.analysis.as_ref().map(|a| {
                let c = &a.plan.counts;
                (c.images, c.videos, c.pdfs, a.pdf_page_total, c.folders)
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 14.0;
                if let Some((img, vid, pdf, pages, dirs)) = counts {
                    let item = |ui: &mut egui::Ui, name: &str, n: usize, extra: Option<String>| {
                        let mut job = egui::text::LayoutJob::default();
                        let normal = egui::TextFormat { font_id: FontId::proportional(13.5), color: INK, ..Default::default() };
                        let strong = egui::TextFormat { font_id: FontId::new(13.5, bold()), color: INK, ..Default::default() };
                        job.append(name, 0.0, normal.clone());
                        job.append(&n.to_string(), 4.0, strong);
                        if let Some(e) = extra {
                            job.append(&e, 0.0, normal);
                        }
                        ui.label(job);
                    };
                    // 右から並ぶので逆順
                    item(ui, "フォルダ", dirs, None);
                    item(ui, "PDF", pdf, (pdf > 0).then(|| format!("（{pages}ページ）")));
                    item(ui, "動画", vid, None);
                    item(ui, "画像", img, None);
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.add(egui::Label::new(RichText::new(folder.display().to_string()).monospace().color(SUB)).truncate());
                });
            });
        });
    }

    fn settings_grid(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let enabled = !self.busy();
        let before = self.settings;
        let gap = 12.0;
        let col = (ui.available_width() - gap * 2.0) / 3.0;
        egui::Grid::new("settings").num_columns(3).spacing(Vec2::new(gap, 10.0)).min_col_width(col).max_col_width(col).show(ui, |ui| {
            let s = &mut self.settings;
            combo(ui, "aspect", "スライドの形", &mut s.aspect, &[(Aspect::Wide, "16:9（ワイド）", "16:9（ワイド）"), (Aspect::Standard, "4:3", "4:3")], enabled);
            combo(ui, "fit", "はめ方", &mut s.fit, &[(Fit::Contain, "全体が収まる", "全体が収まる（余りは背景色）"), (Fit::Cover, "余白なしで埋める", "余白なしで埋める（はみ出た分を切る）")], enabled);
            combo(ui, "order", "並び順", &mut s.order, &[(SortOrder::Name, "名前順（1,2,10）", "名前順（1,2,10）"), (SortOrder::Modified, "更新日時順", "更新日時順（古い順）")], enabled);
            ui.end_row();
            combo(
                ui,
                "quality",
                "画質",
                &mut s.quality,
                &[(Quality::Original, "元の画質", "元の画質（HEIC・WebP・TIFF・PDFはPNGに）"), (Quality::Light, "軽くする", "軽くする（JPG・長辺1920px）")],
                enabled,
            );
            combo(ui, "bg", "背景", &mut s.background, &[(Background::White, "白", "白"), (Background::Black, "黒", "黒")], enabled);
            ui.end_row();
        });
        ui.add_enabled_ui(enabled, |ui| {
            ui.checkbox(&mut self.settings.title_and_sections, "1枚目にフォルダ名の表紙、サブフォルダの前に区切りを入れる");
        });
        if self.settings != before {
            self.save_settings();
            if self.settings.order != before.order && self.folder.is_some() {
                self.analyze(ctx);
            } else if matches!(self.phase, Phase::Done(_) | Phase::Cancelled) {
                self.phase = Phase::Ready;
            }
        }
    }

    fn bottom_row(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let count = self.analysis.as_ref().map(|a| a.slide_count(self.settings.title_and_sections));
            // 表紙だけのパワポを作らないよう、中身が1枚も無いときは押せない
            let has_content = self.analysis.as_ref().is_some_and(|a| a.content_count() > 0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let label = match count {
                    Some(n) => format!("パワポを作る（{n}枚）"),
                    None => "パワポを作る".to_string(),
                };
                let ready = has_content && !self.busy();
                let text_color = if ready { Color32::WHITE } else { FAINT };
                let button = egui::Button::new(RichText::new(label).family(bold()).size(15.0).color(text_color))
                    .fill(if ready { ACCENT } else { Color32::from_rgb(0xE4, 0xE7, 0xEA) })
                    .stroke(Stroke::NONE)
                    .min_size(Vec2::new(0.0, 44.0));
                if ui.add_enabled(ready, button).clicked() {
                    self.start_build(ctx);
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    let text = match &self.save_name {
                        Some(name) => format!("保存先：選んだフォルダと同じ場所に「{name}」"),
                        None => "保存先：選んだフォルダと同じ場所に「フォルダ名.pptx」".to_string(),
                    };
                    ui.add(egui::Label::new(RichText::new(text).size(12.0).color(SUB)).truncate());
                });
            });
        });
        if let Some(a) = &self.analysis
            && matches!(self.phase, Phase::Ready)
        {
            if a.content_count() == 0 {
                ui.label(RichText::new("このフォルダには貼れるもの（画像・動画・PDF）がありません").size(12.5).color(WARN));
            }
            if let Some(p) = &a.pdf_problem {
                ui.label(RichText::new(format!("PDF は入れられません：{p}")).size(12.5).color(WARN));
            }
        }
    }
}
