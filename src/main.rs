//! Yoake (夜明け) - 自分専用DAWの土台: CLAPプラグインを1つ読み込み、音・MIDI・画面・設定保存を扱う。

mod audio;
mod discovery;
mod host;
mod mic;
mod midi;
mod render;
mod session;
mod state;
mod ui;
mod window;

use std::error::Error;
use std::path::PathBuf;

pub type Result<T> = std::result::Result<T, Box<dyn Error>>;

const USAGE: &str = "\
使い方:
  yoake list                       見つかったCLAPプラグインを一覧表示
  yoake play <名前|ID|.clapのパス>     プラグインを開いて演奏
  yoake render <名前...> <出力.wav>    「ド」を音声デバイスなしでWAVに書き出す

play / render のオプション:
  --fresh     保存済みの設定を読み込まない (終了時の自動保存もしない)
play のオプション:
  --no-gui    Yoakeとプラグインの画面を開かない";

fn main() {
    if let Err(e) = run() {
        eprintln!("エラー: {e}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let (flags, args): (Vec<String>, Vec<String>) =
        std::env::args().skip(1).partition(|a| a.starts_with("--"));
    let mut fresh = false;
    let mut gui = true;
    for flag in &flags {
        match flag.as_str() {
            "--fresh" => fresh = true,
            "--no-gui" => gui = false,
            "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            other => return Err(format!("知らないオプション {other}\n\n{USAGE}").into()),
        }
    }

    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["list"] => {
            discovery::print_list();
            Ok(())
        }
        ["play", query] => session::play(discovery::find(query)?, fresh, gui),
        ["render", query, out] => {
            render::render(discovery::find(query)?, fresh, &PathBuf::from(out))
        }
        _ => {
            println!("{USAGE}");
            Ok(())
        }
    }
}
