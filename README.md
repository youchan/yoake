# Yoake (夜明け)

自分専用DAWの土台。CLAPプラグインを1つ読み込み、音・MIDI・画面・設定保存を扱います。

## 準備 (Linux Mint / Ubuntu)

    sudo apt install build-essential pkg-config libasound2-dev
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh   # Rustがまだ無い場合

Rust 1.88以降が必要です。`apt`版のRustは古いことがあるので、rustupをおすすめします。

## 使い方

    cargo run --release -- list
    cargo run --release -- play "VIBE FM VST"
    cargo run --release -- render "VIBE FM VST" do.wav

`play` の間、端末で次の入力ができます。

| 入力 | 動作 |
|---|---|
| Enter | 「ド」を1秒鳴らし、最大音量を表示 |
| s | プラグインの設定を保存 |
| r | 音声とMIDIを開き直す (MIDIキーボードを後からつないだとき) |
| q / Ctrl+C / 窓を閉じる | 設定を保存して終了 |

設定は `~/.local/share/yoake/` に保存され、次回の起動時に復元されます。
1つ前の設定は `.bak` に残ります。`--fresh` を付けると、復元も自動保存もしません。

VIBE FM VSTだけは、`--fresh` を付けなくても復元と自動保存をしません。保存した設定を戻すと
PicoRuby VIBE FMのファームウェアがクラッシュして無音になるためです。毎回、画面でファームウェアを選んでください。
保存済みのファイルは消えません。`--restore` を付けると復元と自動保存をします。
ファームウェアが直ったら、`state.rs` の `BROKEN_RESTORE` から外します。

`yoake` というコマンドで使えるようにするには `cargo install --path .` を実行します。

名前は「これが日本の夜明けぜよ」から。

## ファイルの役割

| ファイル | 役割 |
|---|---|
| `discovery.rs` | CLAPプラグインを探して読み込む |
| `host.rs` | プラグインから呼ばれる機能、タイマーなどの処理 |
| `audio.rs` | 音のスレッドと音声デバイス |
| `midi.rs` | MIDI入力 |
| `window.rs` | プラグインの画面を載せるX11の窓 |
| `state.rs` | 設定の保存と復元 |
| `session.rs` | `play` のメインループ |
| `render.rs` | WAVへの書き出し |

## まだ無いもの

- 音声入力 (今は無音を渡しています。入れる場所は `audio.rs` の `run_plugin`)
- 窓へのファイルのドラッグ&ドロップの中継
- 複数トラック、タイムライン
- 別プロセスでのプラグイン実行 (今はプラグインが落ちると本体も落ちます)
