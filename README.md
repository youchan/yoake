# Yoake (夜明け)

自分専用DAWの土台。CLAPプラグインを1つ読み込み、音・MIDI・画面・設定保存を扱います。

## 準備 (Linux Mint / Ubuntu)

    sudo apt install build-essential pkg-config libasound2-dev
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh   # Rustがまだ無い場合

Rust 1.95以降が必要です。`apt`版のRustは古いことがあるので、rustupをおすすめします (更新は `rustup update`)。

## 使い方

    cargo run --release -- list
    cargo run --release -- play "VIBE FM VST"
    cargo run --release -- render "VIBE FM VST" do.wav

`play` で、Yoakeの画面とプラグインの画面が開きます。Yoakeの画面でできること:

- 鍵盤をマウスかパソコンのキーで弾く (A S D F…が白鍵、W E T Y U…が黒鍵、Z / X で1オクターブ移動)
- マイクを選んで、プラグインの音声入力につなぐ (VIBE FM VSTではIN 1に入り、ボコーダーで使えます)
- マイクと出力の音量の確認
- プラグインの画面の開け閉め、設定の保存、音声とMIDIの開き直し

パソコンのキーで弾けるのは、Yoakeの画面が選ばれているときだけです。
Yoakeの画面を閉じると終了します。プラグインの画面だけを閉じても、音は鳴り続けます。

マイクは、起動したときはいつもオフです。スピーカーから出た音をマイクが拾うと音が回って大きくなるので、
ヘッドホンを使ってください。後からつないだマイクは「音声とMIDIを開き直す」で一覧に出ます。

端末でも次の入力ができます。

| 入力 | 動作 |
|---|---|
| Enter | 「ド」を1秒鳴らし、最大音量を表示 |
| m | マイクのオン・オフ (普段使いの入力を使います) |
| s | プラグインの設定を保存 |
| r | 音声とMIDIを開き直す (MIDIキーボードを後からつないだとき) |
| q / Ctrl+C / Yoakeの画面を閉じる | 設定を保存して終了 |

設定は `~/.local/share/yoake/` に保存され、次回の起動時に復元されます。
1つ前の設定は `.bak` に残ります。`--fresh` を付けると、復元も自動保存もしません。

`yoake` というコマンドで使えるようにするには `cargo install --path .` を実行します。

名前は「これが日本の夜明けぜよ」から。

## ファイルの役割

| ファイル | 役割 |
|---|---|
| `discovery.rs` | CLAPプラグインを探して読み込む |
| `host.rs` | プラグインから呼ばれる機能、タイマーなどの処理 |
| `audio.rs` | 音のスレッドと音声デバイス |
| `mic.rs` | マイクの一覧と入力 |
| `midi.rs` | MIDI入力 |
| `window.rs` | プラグインの画面を載せるX11の窓 |
| `ui.rs` | Yoake本体の画面 (egui) |
| `state.rs` | 設定の保存と復元 |
| `session.rs` | `play` のメインループ |
| `render.rs` | WAVへの書き出し |

## まだ無いもの

- `render` での音声入力 (無音を渡しています)
- 窓へのファイルのドラッグ&ドロップの中継
- 複数トラック、タイムライン
- 別プロセスでのプラグイン実行 (今はプラグインが落ちると本体も落ちます)
