//! `play`: プラグインを開いて演奏するメインループ。

use crate::audio::Engine;
use crate::discovery::FoundPlugin;
use crate::state::{Mode, StateFile};
use crate::window::PluginWindow;
use crate::{Result, host, midi};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// 真ん中のド (MIDIノート60)。
pub const MIDDLE_C: u8 = 60;
const NOTE_LENGTH: Duration = Duration::from_secs(1);
const MAX_WAIT: Duration = Duration::from_millis(10);

pub fn play(found: FoundPlugin, mode: Mode, gui: bool) -> Result<()> {
    let quit = Arc::new(AtomicBool::new(false));
    for signal in [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM] {
        signal_hook::flag::register(signal, quit.clone())?;
    }

    println!("Yoake {} - DAWの夜明けぜよ！\n", env!("CARGO_PKG_VERSION"));
    println!("プラグイン: {}  [{}]", found.name, found.id);
    let mut plugin = host::instantiate(&found)?;
    let state = StateFile::open(&mut plugin, &found, mode)?;
    let mut engine = Engine::start(&mut plugin)?;

    let mut window = None;
    if gui {
        match PluginWindow::open(&mut plugin, &found.name) {
            Ok(Some(w)) => window = Some(w),
            Ok(None) => println!("このプラグインには表示できる画面がありません"),
            Err(e) => eprintln!("注意: プラグインの画面を開けません: {e}"),
        }
    }

    println!("\nEnter: 「ド」を鳴らす / s: 設定を保存 / r: 音声とMIDIを開き直す / q: 終了");
    let commands = read_commands();
    let mut note_off_at: Option<Instant> = None;

    let result = loop {
        if quit.load(Relaxed) {
            break Ok(());
        }
        while let Ok(command) = commands.try_recv() {
            match command.trim() {
                "" => {
                    if note_off_at.is_some() {
                        engine.send(midi::note_off(MIDDLE_C));
                    }
                    engine.meter.take_peak();
                    engine.send(midi::note_on(MIDDLE_C));
                    note_off_at = Some(Instant::now() + NOTE_LENGTH);
                }
                "s" => {
                    if let Err(e) = state.save(&mut plugin) {
                        eprintln!("注意: 設定を保存できません: {e}");
                    }
                }
                "r" => plugin.access_shared_handler(|s| s.restart_requested.store(true, Relaxed)),
                "q" => quit.store(true, Relaxed),
                other => println!("「{other}」というコマンドはありません"),
            }
        }
        if note_off_at.is_some_and(|t| Instant::now() >= t) {
            note_off_at = None;
            engine.send(midi::note_off(MIDDLE_C));
            println!("ド: {}", describe_peak(engine.meter.take_peak()));
        }
        if engine.meter.failed.swap(false, Relaxed) {
            break Err("プラグインの音声処理が失敗しました".into());
        }
        if plugin.access_shared_handler(|s| s.restart_requested.swap(false, Relaxed)) {
            engine.stop(&mut plugin);
            note_off_at = None;
            engine = match Engine::start(&mut plugin) {
                Ok(engine) => engine,
                Err(e) => {
                    state.save_on_exit(&mut plugin);
                    if let Some(w) = window {
                        w.close(&mut plugin);
                    }
                    return Err(e);
                }
            };
        }
        host::pump(
            &mut plugin,
            window.as_ref().and_then(PluginWindow::fd),
            MAX_WAIT,
        );
        if let Some(w) = &mut window {
            match w.update(&mut plugin) {
                Ok(true) => {}
                Ok(false) => break Ok(()),
                Err(e) => break Err(e),
            }
        }
    };

    state.save_on_exit(&mut plugin);
    if let Some(w) = window {
        w.close(&mut plugin);
    }
    engine.stop(&mut plugin);
    result
}

/// 端末からの入力を別スレッドで読む。
fn read_commands() -> mpsc::Receiver<String> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::stdin().lines().map_while(|l| l.ok()) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    rx
}

pub fn describe_peak(peak: f32) -> String {
    if peak < 1e-5 {
        "無音でした (プラグイン側で音源が選ばれているか確認してください)".into()
    } else {
        format!("鳴りました (最大音量 {:.1} dB)", 20.0 * peak.log10())
    }
}
