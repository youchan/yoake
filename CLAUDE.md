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
- DAW本体の画面は `egui` (`eframe`)。描画はglow (OpenGL)、窓はX11だけ。専用のスレッドで動かし、
  プラグインには触らず `ui.rs` の `Command` をメインループに送る。メインスレッドはプラグインのもの。
- 画面は変化があったときだけ描き直す (Selkiesで映しているので、無駄な更新を避ける)。
- 子の窓に `_XEMBED_INFO` があるプラグイン (VIBE FM VSTなど、GTK / WebKitGTKの画面) は、`window.rs` がXEMBEDの
  載せる側として、表示・大きさ合わせ・キー入力の受け渡しをする。無ければ、子の窓が自分で表示する。
- マイクはPulseAudioの窓口 (PipeWireも同じ) から48000Hzなど出力と同じ速さの1chで受け取り、最初の入力ポートの左だけに入れる
  (VIBE FM VSTでは左がIN 1 = 声、右がIN 2 = 外からのキャリア)。出力はALSAのまま。cpalの `default_host` は
  PulseAudioを選ぶようになったので使わない。
- マイクと出力の時計のずれは、`mic.rs` の `Reader` が読む速さをわずかに変えて吸収する。
- マイクは起動時は必ずオフ (ハウリング防止)。抜けたら止める。PulseAudioは抜けたマイクの代わりにスピーカーの音
  (`.monitor`) へ勝手につなぎ替えるので、エラーを待たずに一覧を見張る。
- 名前はYoake、コマンドは `yoake`。旧名は `jibun-daw` で、旧名の設定ファイルは自動で読む。

## 守ること

- 音のスレッド (`Processor::process` とその先) では、メモリ確保・ロック・ファイル読み書き・表示をしない。
  他のスレッドとは `rtrb` のキューかアトミック変数でやりとりする。
- プラグインの停止 (`stop_processing`) は音のスレッド側で行い、その後に無効化する。
- 出力は必ず -1.0〜1.0 に収める (耳とスピーカーの保護)。
- 読み込めなかった設定ファイルを上書きしない。

## 確認済み

仮想の音声デバイスと仮想のX11画面で、dpf-plugins-clapのNekobiとKarsを使って確認した。

- 「ド」の再生とWAVへの書き出し (実機のVIBE FM VST + PicoRuby VIBE FM 1.0.1でも確認済み)
- 画面の表示、つまみの操作、窓を閉じての終了
- Yoake本体の画面: マウスとキーでの演奏、プラグインの画面の開け閉め、保存、開き直し
- 設定の保存と復元、`r` での開き直し
- マイク: 仮想のマイクと、入力をそのまま出すテスト用プラグインで、オン・オフ、選択、抜けたときの動作、20秒間音切れなし

## 未確認

- 実機のMIDIキーボード
- 実機のマイクとVIBE FM VSTのVOCODERモード
- Yoake本体の画面の、実機とVIBE FM VSTでの動作
- 窓への `.zip` のドロップ。埋め込んだ画面までドロップが届かない可能性がある。
  代わりに `~/.local/share/VIBE FM/Firmware` に置いたものをプラグインの画面から選べるはず。

## 次にやること

1. トラックとタイムライン、録音かMIDI打ち込み
2. プラグインを別プロセスで動かし、落ちても本体が残るようにする (参考: maolan-plugin-host)
