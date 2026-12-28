# Yoake 引き継ぎメモ

自分専用DAW。作者がやりたいことだけをできるようにする。Reaperは高機能すぎて難しい、というのが出発点。
使い方とファイルの役割は `README.md` を参照。

## 環境と前提

- Linux Mint + Cinnamon、X11セッション。Mintの画面をSelkiesでそのまま映して使っている。
  SelkiesのWayland対応は専用セッション方式で、動作中のCinnamonのWayland画面は映せない見込みなので、X11のまま使う。
- 最優先の目標は、作者の作品 PicoRuby VIBE FM (https://github.com/youchan/picoruby-vibe-fm) を鳴らすこと。
  中身は `.wasm` のファームウェアで、VIBE FM VST (CLAP版) の中で動く。Reaperで鳴ることは作者が確認済み。

## 決めたこと

- 言語はRust。プラグイン形式はまずCLAPだけ。VST3は後回し。
- CLAPホストは `clack`。`clack-finder` がcrates.ioに無いため、一式を同じgitの版に固定している。
- プラグインの画面はX11の別ウィンドウ。Linuxのプラグイン画面はX11前提のものが多く、Wayland環境でもXWaylandで動く。
- DAW本体の画面は未着手。候補は `egui`。
- 名前はYoake、コマンドは `yoake`。旧名は `jibun-daw` で、旧名の設定ファイルは自動で読む。

## 守ること

- 音のスレッド (`Processor::process` とその先) では、メモリ確保・ロック・ファイル読み書き・表示をしない。
  他のスレッドとは `rtrb` のキューかアトミック変数でやりとりする。
- プラグインの停止 (`stop_processing`) は音のスレッド側で行い、その後に無効化する。
- 出力は必ず -1.0〜1.0 に収める (耳とスピーカーの保護)。
- 読み込めなかった設定ファイルを上書きしない。

## 確認済み

仮想の音声デバイスと仮想のX11画面で、dpf-plugins-clapのNekobiとKarsを使って確認した。

- 「ド」の再生とWAVへの書き出し
- 画面の表示、つまみの操作、窓を閉じての終了
- 設定の保存と復元、`r` での開き直し

## 未確認

- VIBE FM VST本体での動作 (開発環境に入手できなかった)
- 実機のMIDIキーボードと、実機の音声デバイス
- 窓への `.zip` のドロップ。埋め込んだ画面までドロップが届かない可能性がある。
  代わりに `~/.local/share/VIBE FM/Firmware` に置いたものをプラグインの画面から選べるはず。

## 次にやること

1. 実機でVIBE FM VSTを開いて「ド」を鳴らす
2. 音声入力をつなぎ、ボコーダーを使えるようにする (今は `audio.rs` の `run_plugin` で無音を渡している)
3. トラックとタイムライン、録音かMIDI打ち込み
4. プラグインを別プロセスで動かし、落ちても本体が残るようにする (参考: maolan-plugin-host)
