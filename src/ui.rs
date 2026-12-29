//! Yoake本体の画面 (egui)。専用のスレッドで動く。
//!
//! プラグインには触らず、操作を `Command` としてメインループ (session.rs) に送るだけにする。

use crate::Result;
use eframe::egui::{
    self, Align2, Color32, CornerRadius, Event, FontData, FontDefinitions, FontFamily, FontId, Key,
    Pos2, Rect, RichText, Sense, Stroke, StrokeKind, ViewportCommand, pos2, vec2,
};
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use winit::platform::x11::EventLoopBuilderExtX11;

const START_TIMEOUT: Duration = Duration::from_secs(10);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(1);

/// 画面での操作。
pub enum Command {
    NoteOn(u8),
    NoteOff(u8),
    TogglePluginWindow,
    /// 使うマイクのID。Noneなら使わない。
    SetMic(Option<String>),
    Save,
    Restart,
}

/// 操作をメインループへ送り、待っているメインループを起こす。
pub struct CommandSender {
    pub commands: mpsc::Sender<Command>,
    pub wake: UnixStream,
}

impl CommandSender {
    fn send(&self, command: Command) {
        let _ = self.commands.send(command);
        // 相手がまだ読んでいなければ、すでに起こす合図は届いている
        let _ = (&self.wake).write(&[0]);
    }
}

/// 画面に出す情報。
#[derive(Clone, Default)]
pub struct Status {
    pub plugin: String,
    pub audio: String,
    pub midi: Vec<String>,
    /// プラグインが音声入力を持つか。
    pub has_input: bool,
    /// 選べるマイクのIDと名前。
    pub mics: Vec<(String, String)>,
    /// 使っているマイクのID。
    pub mic: Option<String>,
    /// プラグインの画面が開いているか。画面を持たないプラグインではNone。
    pub plugin_window: Option<bool>,
    /// 最後に起きたこと。
    pub message: String,
}

#[derive(Default)]
struct Shared {
    status: Mutex<Status>,
    /// 前回の描画からの最大音量。0以上のf32はビット列のままでも大小が保たれる。
    peak: AtomicU32,
    mic_peak: AtomicU32,
}

/// メインループ側から見た画面。
pub struct Ui {
    thread: JoinHandle<std::result::Result<(), String>>,
    ctx: egui::Context,
    shared: Arc<Shared>,
}

impl Ui {
    /// 窓を開き、使えるようになるまで待つ。
    pub fn start(status: Status, sender: CommandSender) -> Result<Self> {
        let shared = Arc::new(Shared {
            status: Mutex::new(status),
            ..Default::default()
        });
        let (ready, wait_ready) = mpsc::channel();
        let app = App {
            shared: shared.clone(),
            sender,
            keys: Keys::default(),
            base: FIRST_BASE,
            level: Level::default(),
            mic_level: Level::default(),
            drawn_at: Instant::now(),
        };
        let thread = std::thread::Builder::new()
            .name("yoake-ui".into())
            .spawn(move || run_window(app, ready))?;
        match wait_ready.recv_timeout(START_TIMEOUT) {
            Ok(ctx) => Ok(Self {
                thread,
                ctx,
                shared,
            }),
            Err(mpsc::RecvTimeoutError::Timeout) => Err("窓の準備が終わりません".into()),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err(join(thread).err().unwrap_or_default().into())
            }
        }
    }

    pub fn update_status(&self, change: impl FnOnce(&mut Status)) {
        change(&mut self.shared.status.lock().unwrap());
        self.ctx.request_repaint();
    }

    pub fn show_peak(&self, peak: f32) {
        // 無音のあいだは描き直さない
        if peak > from_db(METER_FLOOR) {
            self.shared.peak.fetch_max(peak.to_bits(), Relaxed);
            self.ctx.request_repaint();
        }
    }

    pub fn show_mic_peak(&self, peak: f32) {
        if peak > from_db(METER_FLOOR) {
            self.shared.mic_peak.fetch_max(peak.to_bits(), Relaxed);
            // 部屋の物音でも動き続けるので、描き直しは控えめにする
            self.ctx.request_repaint_after(Duration::from_millis(50));
        }
    }

    pub fn is_closed(&self) -> bool {
        self.thread.is_finished()
    }

    /// 窓を閉じて片付ける。画面が異常終了していたらその理由を返す。
    pub fn close(self) -> std::result::Result<(), String> {
        self.ctx.send_viewport_cmd(ViewportCommand::Close);
        let deadline = Instant::now() + CLOSE_TIMEOUT;
        while !self.thread.is_finished() {
            if Instant::now() >= deadline {
                return Ok(()); // プロセスの終了と一緒に閉じる
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        join(self.thread)
    }
}

fn join(thread: JoinHandle<std::result::Result<(), String>>) -> std::result::Result<(), String> {
    thread
        .join()
        .unwrap_or_else(|_| Err("画面の処理が異常終了しました".into()))
}

fn run_window(app: App, ready: mpsc::Sender<egui::Context>) -> std::result::Result<(), String> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Yoake")
            .with_app_id("yoake")
            .with_inner_size([760.0, 380.0])
            .with_min_inner_size([600.0, 340.0]),
        event_loop_builder: Some(Box::new(|builder| {
            // メインスレッドはプラグインが使うので、別スレッドで動かす
            builder.with_x11().with_any_thread(true);
        })),
        ..Default::default()
    };
    eframe::run_native(
        "yoake",
        options,
        Box::new(move |cc| {
            set_style(&cc.egui_ctx);
            let _ = ready.send(cc.egui_ctx.clone());
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| e.to_string())
}

const BACKGROUND: Color32 = Color32::from_rgb(0x1c, 0x1b, 0x2b);
const DAWN: Color32 = Color32::from_rgb(0xff, 0x9e, 0x5e);
const DANGER: Color32 = Color32::from_rgb(0xff, 0x5c, 0x5c);

fn set_style(ctx: &egui::Context) {
    ctx.set_theme(egui::Theme::Dark);
    ctx.all_styles_mut(|style| {
        style.visuals.panel_fill = BACKGROUND;
        style.visuals.override_text_color = Some(Color32::from_gray(0xe6));
        style.spacing.button_padding = vec2(12.0, 6.0);
        style.spacing.item_spacing = vec2(10.0, 8.0);
    });
    match japanese_font() {
        Some(font) => {
            let mut fonts = FontDefinitions::default();
            fonts.font_data.insert("japanese".into(), Arc::new(font));
            for family in [FontFamily::Proportional, FontFamily::Monospace] {
                fonts
                    .families
                    .entry(family)
                    .or_default()
                    .push("japanese".into());
            }
            ctx.set_fonts(fonts);
        }
        None => eprintln!(
            "注意: 日本語フォントが見つからず、画面の文字が□になります (fonts-noto-cjk を入れてください)"
        ),
    }
}

/// eguiは日本語フォントを持っていないので、システムのものをfontconfigに選んでもらう。
fn japanese_font() -> Option<FontData> {
    let output = std::process::Command::new("fc-match")
        .args(["-f", "%{index}\n%{file}", "Noto Sans CJK JP:lang=ja"])
        .output()
        .ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    let (index, file) = text.split_once('\n')?;
    let mut font = FontData::from_owned(std::fs::read(file).ok()?);
    // 上位16bitは可変フォントの種類なので除く
    font.index = index.parse::<u32>().ok()? & 0xffff;
    Some(font)
}

/// 音を鳴らしている操作。
#[derive(Clone, Copy, PartialEq, Debug)]
enum Source {
    Mouse,
    Key(Key),
}

struct Held {
    source: Source,
    note: u8,
    fresh: bool,
    released: bool,
}

/// 押されている鍵と、実際に鳴らしている音の管理。
#[derive(Default)]
struct Keys {
    held: Vec<Held>,
    sounding: Vec<u8>,
}

impl Keys {
    /// 1回の描画の先頭で呼ぶ。
    fn begin_frame(&mut self) {
        self.held.retain(|h| !h.released);
        for h in &mut self.held {
            h.fresh = false;
        }
    }

    fn press(&mut self, source: Source, note: u8) {
        self.held.retain(|h| h.source != source);
        self.held.push(Held {
            source,
            note,
            fresh: true,
            released: false,
        });
    }

    /// 1回の描画の間に押して離された音は、長さ0にならないよう次の描画まで鳴らす。
    fn release(&mut self, matches: impl Fn(Source) -> bool) {
        for h in self.held.iter_mut().filter(|h| matches(h.source)) {
            h.released = true;
        }
        self.held.retain(|h| !h.released || h.fresh);
    }

    fn note_of(&self, source: Source) -> Option<u8> {
        let held = self.held.iter().find(|h| h.source == source && !h.released);
        held.map(|h| h.note)
    }

    fn needs_another_frame(&self) -> bool {
        self.held.iter().any(|h| h.released)
    }

    /// 前回から変わった分だけを `send` に渡す。
    fn sync(&mut self, mut send: impl FnMut(Command)) {
        let mut wanted: Vec<u8> = self.held.iter().map(|h| h.note).collect();
        wanted.sort_unstable();
        wanted.dedup();
        for &note in self.sounding.iter().filter(|n| !wanted.contains(n)) {
            send(Command::NoteOff(note));
        }
        for &note in wanted.iter().filter(|n| !self.sounding.contains(n)) {
            send(Command::NoteOn(note));
        }
        self.sounding = wanted;
    }
}

/// パソコンのキーと、`base` からの半音の数。Aがド。
const KEY_MAP: [(Key, &str, u8); 16] = [
    (Key::A, "A", 0),
    (Key::W, "W", 1),
    (Key::S, "S", 2),
    (Key::E, "E", 3),
    (Key::D, "D", 4),
    (Key::F, "F", 5),
    (Key::T, "T", 6),
    (Key::G, "G", 7),
    (Key::Y, "Y", 8),
    (Key::H, "H", 9),
    (Key::U, "U", 10),
    (Key::J, "J", 11),
    (Key::K, "K", 12),
    (Key::O, "O", 13),
    (Key::L, "L", 14),
    (Key::P, "P", 15),
];
const FIRST_BASE: u8 = 60;
const MIN_BASE: u8 = 24;
const MAX_BASE: u8 = 96;
/// 画面の鍵盤は、`base` の1オクターブ下から3オクターブと1音。
const OCTAVES: u8 = 3;

const ROW_HEIGHT: f32 = 28.0;
const METER_FLOOR: f32 = -60.0;
/// メーターが下がる速さ (dB/秒)。
const METER_FALL: f32 = 40.0;

struct App {
    shared: Arc<Shared>,
    sender: CommandSender,
    keys: Keys,
    /// Aキーで鳴る音。
    base: u8,
    level: Level,
    mic_level: Level,
    drawn_at: Instant,
}

/// 音量のメーター。
#[derive(Default)]
struct Level(f32);

impl Level {
    /// `peak` に届いた最大音量を取り出して描く。`elapsed` は前の描画からの秒数。
    fn show(&mut self, ui: &mut egui::Ui, peak: &AtomicU32, elapsed: f32) {
        let peak = f32::from_bits(peak.swap(0, Relaxed));
        self.0 = peak.max(self.0 * from_db(-METER_FALL * elapsed));
        if self.0 <= from_db(METER_FLOOR) {
            self.0 = 0.0;
        } else {
            ui.ctx().request_repaint_after(Duration::from_millis(33));
        }

        let text_width = 70.0;
        let width = (ui.available_width() - text_width).max(0.0);
        let (rect, _) = ui.allocate_exact_size(vec2(width, 14.0), Sense::hover());
        let db = 20.0 * self.0.max(1e-9).log10();
        let filled = ((db - METER_FLOOR) / -METER_FLOOR).clamp(0.0, 1.0);
        let bar = Rect::from_min_size(rect.min, vec2(rect.width() * filled, rect.height()));
        let color = if db > -1.0 { DANGER } else { DAWN };
        let painter = ui.painter();
        painter.rect_filled(rect, 4.0, Color32::from_black_alpha(110));
        painter.rect_filled(bar, 4.0, color);
        ui.label(if self.0 > 0.0 {
            format!("{db:.0} dB")
        } else {
            "無音".into()
        });
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let status = self.shared.status.lock().unwrap().clone();
        egui::Panel::bottom("keyboard")
            .exact_size(180.0)
            .show_separator_line(false)
            .show(ui, |ui| {
                self.octave_row(ui);
                self.keyboard(ui);
            });
        egui::CentralPanel::default().show(ui, |ui| {
            self.header(ui, &status);
            self.meters(ui, &status);
            ui.label(RichText::new(&status.message).weak());
        });
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.keys.release(|_| true);
        self.keys.begin_frame();
        self.keys.sync(|c| self.sender.send(c));
    }
}

impl App {
    fn header(&self, ui: &mut egui::Ui, status: &Status) {
        ui.horizontal(|ui| {
            ui.label(RichText::new(&status.plugin).size(22.0).color(DAWN));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("音声とMIDIを開き直す").clicked() {
                    self.sender.send(Command::Restart);
                }
                if ui.button("設定を保存").clicked() {
                    self.sender.send(Command::Save);
                }
                if let Some(open) = status.plugin_window {
                    let label = if open {
                        "VSTの画面を閉じる"
                    } else {
                        "VSTの画面を開く"
                    };
                    if ui.button(label).clicked() {
                        self.sender.send(Command::TogglePluginWindow);
                    }
                }
            });
        });
        ui.label(format!("音声出力: {}", status.audio));
        let midi = if status.midi.is_empty() {
            "なし (つないでから「音声とMIDIを開き直す」を押すと使えます)".into()
        } else {
            status.midi.join(" / ")
        };
        ui.label(format!("MIDI入力: {midi}"));
    }

    fn meters(&mut self, ui: &mut egui::Ui, status: &Status) {
        let elapsed = self.drawn_at.elapsed().as_secs_f32();
        self.drawn_at = Instant::now();
        ui.horizontal(|ui| {
            // 高さの違う部品と並べても、文字が上に寄らないようにする
            ui.set_min_height(ROW_HEIGHT);
            ui.label("マイク");
            self.mic_picker(ui, status);
            if status.mic.is_some() {
                self.mic_level.show(ui, &self.shared.mic_peak, elapsed);
            }
        });
        ui.horizontal(|ui| {
            ui.label("音量");
            self.level.show(ui, &self.shared.peak, elapsed);
        });
    }

    fn mic_picker(&self, ui: &mut egui::Ui, status: &Status) {
        if !status.has_input {
            ui.label(RichText::new("このプラグインには音声入力がありません").weak());
            return;
        }
        if status.mics.is_empty() {
            ui.label(RichText::new("なし (つないでから「音声とMIDIを開き直す」)").weak());
            return;
        }
        let current = status.mic.as_ref();
        let name = status.mics.iter().find(|(id, _)| Some(id) == current);
        egui::ComboBox::from_id_salt("mic")
            .width(240.0)
            .truncate()
            .selected_text(name.map_or("使わない", |(_, name)| name))
            .show_ui(ui, |ui| {
                let off = ui.selectable_label(current.is_none(), "使わない");
                if off.clicked() && current.is_some() {
                    self.sender.send(Command::SetMic(None));
                }
                for (id, name) in &status.mics {
                    let on = Some(id) == current;
                    if ui.selectable_label(on, name).clicked() && !on {
                        self.sender.send(Command::SetMic(Some(id.clone())));
                    }
                }
            });
        if current.is_none() {
            ui.label(RichText::new("使うときはヘッドホンで (音が回るのを防ぐため)").weak());
        }
    }

    fn octave_row(&mut self, ui: &mut egui::Ui) {
        let mut shift = 0i8;
        ui.horizontal(|ui| {
            if ui.button("◀ 低く (Z)").clicked() {
                shift -= 1;
            }
            if ui.button("高く (X) ▶").clicked() {
                shift += 1;
            }
            ui.label(RichText::new("マウスか、鍵盤に書いてある文字のキーで弾けます").weak());
        });
        ui.input(|i| {
            for event in &i.events {
                if let Event::Key {
                    key,
                    pressed: true,
                    repeat: false,
                    modifiers,
                    ..
                } = event
                    && !modifiers.any()
                {
                    match key {
                        Key::Z => shift -= 1,
                        Key::X => shift += 1,
                        _ => {}
                    }
                }
            }
        });
        let base = self.base as i16 + 12 * shift as i16;
        self.base = base.clamp(MIN_BASE as i16, MAX_BASE as i16) as u8;
    }

    fn keyboard(&mut self, ui: &mut egui::Ui) {
        let size = ui.available_size();
        let (rect, _) = ui.allocate_exact_size(size, Sense::click_and_drag());
        let layout = KeyboardLayout {
            rect,
            lowest: self.base - 12,
        };

        self.keys.begin_frame();
        ui.input(|i| self.read_input(i, &layout));
        self.keys.sync(|c| self.sender.send(c));
        if self.keys.needs_another_frame() {
            ui.ctx().request_repaint();
        }
        self.draw_keyboard(ui.painter(), &layout);
    }

    fn read_input(&mut self, input: &egui::InputState, layout: &KeyboardLayout) {
        for event in &input.events {
            match event {
                Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    ..
                } => {
                    if !pressed {
                        self.keys.release(|s| s == Source::Mouse);
                    } else if let Some(note) = layout.note_at(*pos) {
                        self.keys.press(Source::Mouse, note);
                    }
                }
                // 押したまま隣の鍵へ滑らせる
                Event::PointerMoved(pos) => {
                    if let (Some(old), Some(new)) =
                        (self.keys.note_of(Source::Mouse), layout.note_at(*pos))
                        && old != new
                    {
                        self.keys.press(Source::Mouse, new);
                    }
                }
                Event::Key {
                    key,
                    pressed,
                    repeat: false,
                    modifiers,
                    ..
                } => {
                    if !pressed {
                        self.keys.release(|s| s == Source::Key(*key));
                    } else if let Some((_, _, step)) = KEY_MAP.iter().find(|k| k.0 == *key)
                        && !modifiers.ctrl
                        && !modifiers.alt
                    {
                        self.keys.press(Source::Key(*key), self.base + step);
                    }
                }
                _ => {}
            }
        }
        // 離したことが届かない場合に鳴りっぱなしになるのを防ぐ
        if !input.focused {
            self.keys.release(|s| s != Source::Mouse);
        }
        if !input.pointer.primary_down() {
            self.keys.release(|s| s == Source::Mouse);
        }
    }

    fn draw_keyboard(&self, painter: &egui::Painter, layout: &KeyboardLayout) {
        for black in [false, true] {
            for note in layout.notes().filter(|n| is_black(*n) == black) {
                let rect = layout.key_rect(note);
                let on = self.keys.sounding.contains(&note);
                let (fill, text) = match (on, black) {
                    (true, _) => (DAWN, Color32::BLACK),
                    (false, true) => (Color32::from_gray(0x22), Color32::from_gray(0xaa)),
                    (false, false) => (Color32::from_gray(0xf2), Color32::from_gray(0x55)),
                };
                let corners = CornerRadius {
                    sw: 4,
                    se: 4,
                    ..Default::default()
                };
                let border = Stroke::new(1.0, Color32::from_gray(0x44));
                painter.rect(rect, corners, fill, border, StrokeKind::Inside);

                let label = |y: f32, label: &str| {
                    let font = FontId::proportional(12.0);
                    let at = pos2(rect.center().x, y);
                    painter.text(at, Align2::CENTER_BOTTOM, label, font, text);
                };
                let step = note.checked_sub(self.base);
                if let Some(key) = KEY_MAP.iter().find(|k| Some(k.2) == step) {
                    label(rect.bottom() - if black { 6.0 } else { 22.0 }, key.1);
                }
                if note.is_multiple_of(12) {
                    label(rect.bottom() - 5.0, &format!("C{}", note / 12 - 1));
                }
            }
        }
    }
}

fn from_db(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

fn is_black(note: u8) -> bool {
    matches!(note % 12, 1 | 3 | 6 | 8 | 10)
}

/// 画面の鍵盤の並び。`lowest` は必ずド。
struct KeyboardLayout {
    rect: Rect,
    lowest: u8,
}

impl KeyboardLayout {
    fn notes(&self) -> impl Iterator<Item = u8> {
        self.lowest..=self.lowest + OCTAVES * 12
    }

    fn key_rect(&self, note: u8) -> Rect {
        let width = self.rect.width() / (OCTAVES as f32 * 7.0 + 1.0);
        let whites_below = (self.lowest..note).filter(|n| !is_black(*n)).count();
        let left = self.rect.left() + width * whites_below as f32;
        if is_black(note) {
            let black = vec2(width * 0.62, self.rect.height() * 0.6);
            Rect::from_min_size(pos2(left - black.x / 2.0, self.rect.top()), black)
        } else {
            Rect::from_min_size(pos2(left, self.rect.top()), vec2(width, self.rect.height()))
        }
    }

    fn note_at(&self, pos: Pos2) -> Option<u8> {
        let hit = |black| {
            self.notes()
                .find(|&n| is_black(n) == black && self.key_rect(n).contains(pos))
        };
        // 黒鍵が上に重なっている
        hit(true).or_else(|| hit(false))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sync(keys: &mut Keys) -> Vec<(bool, u8)> {
        let mut sent = Vec::new();
        keys.sync(|c| match c {
            Command::NoteOn(n) => sent.push((true, n)),
            Command::NoteOff(n) => sent.push((false, n)),
            _ => unreachable!(),
        });
        sent
    }

    #[test]
    fn a_click_within_one_frame_still_sounds() {
        let mut keys = Keys::default();
        keys.begin_frame();
        keys.press(Source::Mouse, 60);
        keys.release(|s| s == Source::Mouse);
        assert_eq!(sync(&mut keys), [(true, 60)]);
        assert!(keys.needs_another_frame());
        keys.begin_frame();
        assert_eq!(sync(&mut keys), [(false, 60)]);
        assert!(!keys.needs_another_frame());
    }

    #[test]
    fn a_note_held_twice_stops_only_after_both_are_released() {
        let mut keys = Keys::default();
        keys.press(Source::Mouse, 60);
        keys.press(Source::Key(Key::A), 60);
        assert_eq!(sync(&mut keys), [(true, 60)]);
        keys.begin_frame();
        keys.release(|s| s == Source::Mouse);
        assert_eq!(sync(&mut keys), []);
        keys.release(|s| s == Source::Key(Key::A));
        assert_eq!(sync(&mut keys), [(false, 60)]);
    }

    #[test]
    fn every_key_is_found_at_its_own_place() {
        for base in [MIN_BASE, FIRST_BASE, MAX_BASE] {
            let layout = KeyboardLayout {
                rect: Rect::from_min_size(pos2(10.0, 20.0), vec2(700.0, 120.0)),
                lowest: base - 12,
            };
            for note in layout.notes() {
                assert!(note <= 127);
                let bottom = layout.key_rect(note).center_bottom() - vec2(0.0, 1.0);
                assert_eq!(layout.note_at(bottom), Some(note));
            }
            assert_eq!(layout.note_at(pos2(0.0, 0.0)), None);
        }
    }
}
