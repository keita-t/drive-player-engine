# 直近実装のレビュー

## この文書の役割

このプロジェクトで直近に完了した一つの実装単位について、レビューに必要な事実、判断、残存要件を
短時間で照合するためのスナップショットである。

同じブランチや Pull Request の更新など、作業単位が同一の場合は既存の内容を修正・追記する。
新しい実装単位を完了した場合は、その実装単位のレビューで内容全体を置き換える。

この文書は changelog、作業日誌、現在仕様の正本ではない。現在仕様は `architecture/` と `setup/`、
着手対象と未解決の課題は [TODO](TODO.md)、実装を見送った項目は [保留記録](DEFERRED.md)、
将来も再利用する判断は [完了記録](RESOLVED.md)を参照する。
更新方法は[文書更新ルール](DOCUMENTATION_UPDATE_RULES.md#直近実装のレビュー更新)に従う。

実装: 音声再生エンジンの初版（中核、FFmpeg によるデコード、PC 用の出力と確認用コマンド）

完了日: 2027-01-01

## 実装した事実

- **中核（`crates/engine`）** は外部 crate に依存せず、現在の曲と次の曲を隙間なく再生する。位置、曲の終わり、切り替わりは、出力へ渡した
  frame の通し番号から求める（[時間管理](architecture/timeline.md)、[再生の進行](architecture/playback.md)）。
- **公開 API** の操作は待たずに戻り、戻った時点で有効になっている。`set_next` の `Ok` は、その曲が必ず次に鳴ることを意味する
  （[公開 API](architecture/README.md#公開-api)）。
- **デコード（`crates/ffmpeg`）** は、WAV、FLAC、MP3、M4A（AAC-LC、ALAC）、Ogg（Vorbis、Opus、FLAC）で、元の frame を過不足なく返す。
  seek の先の音は、通しで再生したときと一致する。読み取りの失敗を曲の終わりとして扱わない（[デコード](architecture/media.md)）。
- **FFmpeg 9.1** を、LGPL 2.1 以降の部分だけの共有ライブラリとしてビルドする。構成はビルド時とテストの両方で確かめる。
- **検証:** `scripts/check.sh` の全項目が成功した。無作為な操作の列 400 本で、どの時点でも `snapshot` の位置と聞こえている frame が一致した。
  全形式で、二つに分けた曲を続けた出力が、それぞれのデコード結果の連結と完全に一致した。
- **CI:** GitHub Actions が、x86-64 と ARM64 の Linux、および対応する最も古い Rust で検査する（[CI](setup/README.md#ci)）。
- **実際の出力経路での確認:** この PC（Linux、PipeWire の仮想の出力先、48 kHz）で、二つに分けた 6 秒の正弦波（44.1 kHz の FLAC）を `dpe play`
  で続けて再生し、録音した。長さは 6.000 秒で、無音も波形の乱れもなかった。同じ条件の VLC 3.0.24 では、曲間に 361 ms の無音があった。
- **Android の実機での確認:** SH-02M で、結合層を通した再生、位置、一時停止、seek を確かめた
  （[drive-player-engine-android](https://github.com/keita-t/drive-player-engine-android)）。
- **CPU 時間:** 同じ PC（Celeron 3855U、release ビルド）で 44.1 kHz の曲を 40 秒間再生し、1 core に対して MP3 で 1.9 %、FLAC で 1.7 %だった。
  VLC は 6.8 % と 7.4 %。エンジンの制御と録音係のスレッドが起きた回数は、合わせて毎秒 1 回未満だった。

## 判断

- 出力の frame 番号を唯一の時計とした。timer、デコーダーの時刻、通知の順序は、位置にも切り替わりにも使わない。
- サンプルレートの変換を中核に置いた。継ぎ目で状態を引き継ぎ、取り消しのために写しておく必要があるためである。
- 次の曲の差し替えと出力による先取りを、一つの atomic 変数の比較交換で決着させた。中核の `unsafe` は、この仕組みを持つ `tape.rs` だけにある。
- 再生リスト、shuffle、repeat、音声フォーカスは持たず、ホストに任せた。
- MP3 の seek は、速さより正確さを選んだ。Android の結合層は別のリポジトリに分けた（[完了記録](RESOLVED.md)）。

## 現実装の残存要件

- 動画は再生できない。再生速度も変えられない（[TODO](TODO.md)）。
- 遠隔の MP3 では、初めて先の方へ移動するときに待つ（[TODO](TODO.md)）。
- HE-AAC と、Apple 製エンコーダーの M4A は確かめていない（[TODO](TODO.md)）。
- `crates/cpal` は Linux でだけ動かした。macOS と Windows では、ビルドも確かめていない。
