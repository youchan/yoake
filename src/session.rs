//! `play`: プラグインを開いて演奏するメインループ。

use crate::audio::Engine;
use crate::discovery::FoundPlugin;
use crate::host::Plugin;
use crate::state::StateFile;
use crate::ui::{Command, CommandSender, Status, Ui};
use crate::window::PluginWindow;
use crate::{Result, host, mic, midi};
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// 真ん中のド (MIDIノート60)。
pub const MIDDLE_C: u8 = 60;
const NOTE_LENGTH: Duration = Duration::from_secs(1);
const MAX_WAIT: Duration = Duration::from_millis(10);

pub fn play(found: FoundPlugin, fresh: bool, gui: bool) -> Result<()> {
    let quit = Arc::new(AtomicBool::new(false));
    for signal in [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM] {
        signal_hook::flag::register(signal, quit.clone())?;
    }

    println!("Yoake {} - DAWの夜明けぜよ！\n", env!("CARGO_PKG_VERSION"));
    println!("プラグイン: {}  [{}]", found.name, found.id);
    let mut plugin = host::instantiate(&found)?;
    let state = StateFile::open(&mut plugin, &found, fresh)?;
    let mut engine = Engine::start(&mut plugin)?;

    let mut inputs = mic::list();

    let (mut wake, wake_sender) = UnixStream::pair()?;
    wake.set_nonblocking(true)?;
    wake_sender.set_nonblocking(true)?;
    let (command_sender, ui_commands) = mpsc::channel();
    let mut ui = None;
    let mut window = None;
    if gui {
        // Yoakeの画面を先に開く。X11をスレッド対応にする初期化が、プラグインの画面より先に要るため
        let sender = CommandSender {
            commands: command_sender,
            wake: wake_sender,
        };
        let status = Status {
            plugin: found.name.clone(),
            ..Default::default()
        };
        match Ui::start(status, sender) {
            Ok(u) => ui = Some(u),
            Err(e) => eprintln!("注意: Yoakeの画面を開けません: {e}"),
        }
        window = open_window(&mut plugin, &found.name);
    }
    let has_window = window.is_some();
    if let Some(ui) = &ui {
        ui.update_status(|s| s.plugin_window = has_window.then_some(true));
        show_devices(ui, &engine, &inputs);
    }

    println!(
        "\nEnter: 「ド」を鳴らす / m: マイクのオン・オフ / s: 設定を保存 / r: 音声とMIDIを開き直す / q: 終了"
    );
    let commands = read_commands();
    let mut note_off_at: Option<Instant> = None;
    let mut note_peak = 0.0f32;

    let result = loop {
        if quit.load(Relaxed) {
            break Ok(());
        }
        if ui.as_ref().is_some_and(Ui::is_closed) {
            match ui.take().unwrap().close() {
                Ok(()) => break Ok(()),
                // 画面だけが落ちたときは、音を止めずに続ける
                Err(e) => eprintln!("注意: Yoakeの画面が閉じました: {e}"),
            }
        }

        let peak = engine.meter.take_peak();
        note_peak = note_peak.max(peak);
        if let Some(ui) = &ui {
            ui.show_peak(peak);
            ui.show_mic_peak(engine.meter.take_mic_peak());
        }

        let mut save = false;
        // 外側のNoneは変更なし、内側のNoneはマイクを使わない
        let mut new_mic: Option<Option<String>> = None;
        while let Ok(command) = commands.try_recv() {
            match command.trim() {
                "" => {
                    if note_off_at.is_some() {
                        engine.send(midi::note_off(MIDDLE_C));
                    }
                    note_peak = 0.0;
                    engine.send(midi::note_on(MIDDLE_C));
                    note_off_at = Some(Instant::now() + NOTE_LENGTH);
                }
                "m" if engine.mic().is_some() => new_mic = Some(None),
                "m" => match inputs.first() {
                    Some(input) => new_mic = Some(Some(input.id.clone())),
                    None => println!("マイクが見つかりません (つないでから r を入力してください)"),
                },
                "s" => save = true,
                "r" => request_restart(&plugin),
                "q" => quit.store(true, Relaxed),
                other => println!("「{other}」というコマンドはありません"),
            }
        }
        // 合図を読み捨ててから受け取る。逆にすると、間に届いた操作に気づくのが遅れる
        while wake.read(&mut [0; 64]).is_ok_and(|n| n > 0) {}
        while let Ok(command) = ui_commands.try_recv() {
            match command {
                Command::NoteOn(key) => engine.send(midi::note_on(key)),
                Command::NoteOff(key) => engine.send(midi::note_off(key)),
                Command::SetMic(id) => new_mic = Some(id),
                Command::Save => save = true,
                Command::Restart => request_restart(&plugin),
                Command::TogglePluginWindow => {
                    match window.take() {
                        Some(w) => w.close(&mut plugin),
                        None => window = open_window(&mut plugin, &found.name),
                    }
                    if let Some(ui) = &ui {
                        ui.update_status(|s| s.plugin_window = Some(window.is_some()));
                    }
                }
            }
        }
        if save {
            let message = match state.save(&mut plugin) {
                Ok(()) => "設定を保存しました".into(),
                Err(e) => {
                    eprintln!("注意: 設定を保存できません: {e}");
                    format!("設定を保存できません: {e}")
                }
            };
            if let Some(ui) = &ui {
                ui.update_status(|s| s.message = message);
            }
        }

        if let Some(id) = new_mic {
            let message = change_mic(&mut engine, &inputs, id.as_deref());
            println!("{message}");
            if let Some(ui) = &ui {
                show_devices(ui, &engine, &inputs);
                ui.update_status(|s| s.message = message);
            }
        }
        if engine.mic().is_some_and(mic::Mic::is_lost) {
            let _ = engine.set_mic(None);
            inputs = mic::list();
            println!("マイクの接続が切れました");
            if let Some(ui) = &ui {
                show_devices(ui, &engine, &inputs);
                ui.update_status(|s| s.message = "マイクの接続が切れました".into());
            }
        }

        if note_off_at.is_some_and(|t| Instant::now() >= t) {
            note_off_at = None;
            engine.send(midi::note_off(MIDDLE_C));
            println!("ド: {}", describe_peak(note_peak));
        }
        if engine.meter.failed.swap(false, Relaxed) {
            break Err("プラグインの音声処理が失敗しました".into());
        }
        if plugin.access_shared_handler(|s| s.restart_requested.swap(false, Relaxed)) {
            let mic_id = engine.mic().map(|m| m.id.clone());
            engine.stop(&mut plugin);
            note_off_at = None;
            engine = match Engine::start(&mut plugin) {
                Ok(engine) => engine,
                Err(e) => {
                    state.save_on_exit(&mut plugin);
                    close_windows(window, ui, &mut plugin);
                    return Err(e);
                }
            };
            inputs = mic::list();
            let message = mic_id.map(|id| change_mic(&mut engine, &inputs, Some(&id)));
            if let Some(ui) = &ui {
                show_devices(ui, &engine, &inputs);
                ui.update_status(|s| s.message = message.unwrap_or_default());
            }
        }

        let fds: Vec<_> = window
            .as_ref()
            .and_then(PluginWindow::fd)
            .into_iter()
            .chain(ui.as_ref().map(|_| wake.as_raw_fd()))
            .collect();
        host::pump(&mut plugin, &fds, MAX_WAIT);

        if let Some(w) = &mut window {
            match w.update(&mut plugin) {
                Ok(true) => {}
                Ok(false) => {
                    // Yoakeの画面が残っていれば、プラグインの画面だけを閉じる
                    let Some(ui) = &ui else { break Ok(()) };
                    window.take().unwrap().close(&mut plugin);
                    ui.update_status(|s| s.plugin_window = Some(false));
                }
                Err(e) => break Err(e),
            }
        }
    };

    state.save_on_exit(&mut plugin);
    close_windows(window, ui, &mut plugin);
    engine.stop(&mut plugin);
    result
}

fn open_window(plugin: &mut Plugin, title: &str) -> Option<PluginWindow> {
    // 前の画面からの依頼が残っていると、開いた直後に閉じてしまう
    plugin.access_shared_handler(|s| {
        s.gui_closed.store(false, Relaxed);
        s.take_resize();
    });
    match PluginWindow::open(plugin, title) {
        Ok(None) => println!("このプラグインには表示できる画面がありません"),
        Ok(window) => return window,
        Err(e) => eprintln!("注意: プラグインの画面を開けません: {e}"),
    }
    None
}

fn close_windows(window: Option<PluginWindow>, ui: Option<Ui>, plugin: &mut Plugin) {
    if let Some(w) = window {
        w.close(plugin);
    }
    if let Some(ui) = ui {
        let _ = ui.close();
    }
}

fn request_restart(plugin: &Plugin) {
    plugin.access_shared_handler(|s| s.restart_requested.store(true, Relaxed));
}

/// マイクを切り替え、結果を知らせる文を返す。
fn change_mic(engine: &mut Engine, inputs: &[mic::Input], id: Option<&str>) -> String {
    let input = inputs.iter().find(|i| Some(i.id.as_str()) == id);
    if id.is_some() && !engine.has_input {
        return "このプラグインには音声入力がありません".into();
    }
    if id.is_some() && input.is_none() {
        return "選んだマイクが見つかりません".into();
    }
    match engine.set_mic(input) {
        Ok(()) => match engine.mic() {
            Some(mic) => format!("マイクを使っています: {}", mic.name),
            None => "マイクをオフにしました".into(),
        },
        Err(e) => format!("マイクを開けません: {e}"),
    }
}

fn show_devices(ui: &Ui, engine: &Engine, inputs: &[mic::Input]) {
    ui.update_status(|s| {
        s.audio = engine.output.clone();
        s.midi = engine.midi_names().to_vec();
        s.has_input = engine.has_input;
        s.mics = inputs
            .iter()
            .map(|i| (i.id.clone(), i.name.clone()))
            .collect();
        s.mic = engine.mic().map(|m| m.id.clone());
    });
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
