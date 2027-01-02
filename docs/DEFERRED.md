# 保留記録

この文書は、このプロジェクトで一度は計画に浮上したが実装を見送った項目と、
既存実装に対する将来の追加実装の余地を集約する。
着手中の作業、具体的な backlog、未解決の設計論点、追跡すべき懸念は [TODO](TODO.md) で管理する。

## 更新ルール

- 項目には見送った理由、現状、再検討する条件を記述し、必要に応じて判断の根拠や受容した代償を残す。
- 現在の仕様は正本文書へのリンクで示す。判断の経緯を追跡できるように `Trace` を維持する。
- 現状や根拠の補足には `マーク: *要点*`、`Status` を使用できる。
- 再検討して着手対象になった項目は [TODO](TODO.md) の該当セクションへ移す。
- 論点が解決した場合は、再利用価値のある結論だけを [完了記録](RESOLVED.md) に移す。
- 編集権限と項目の移動規則は [文書更新ルール](DOCUMENTATION_UPDATE_RULES.md#保留記録の更新)
  および[パーミッションルール](DOCUMENTATION_UPDATE_RULES.md#パーミッションルール)に従う。

## 保留項目

<!--
### 見送った案または将来の拡張項目

期待する価値、現在の実装範囲、見送った理由、受容した制約や代償を記述する。

Revisit when: 需要、費用対効果、規模、外部条件などの再検討条件
Status: 現在の状態（任意）
Related: [正本文書](architecture/README.md)
Trace: `issue-or-change-id`
-->

### クロスフェード

前の曲の終わりと次の曲の始まりを重ねる。DrivePlayer では、libVLC の曲間の隙間を目立たなくする代替策として使われていた。このエンジンは
隙間を作らないため、その目的では要らない。重ねる間は二曲を同時にデコードし、`set_next` を受け付ける期限も早まる。

Revisit when: 演出として重ねたいという需要が出たとき
Related: [再生の進行](architecture/playback.md#現在の曲と次の曲)

### C ABI

Swift、C#、C++ などから使うための C の関数と header。中核の口は trait と値だけなので、薄い crate として追加できる。今の利用者は Rust と
Android（JNI）だけで、使う相手のいない公開契約を保守することになるため見送った。

Revisit when: Rust と JVM 以外から使う結合層を作るとき
Related: [公開 API](architecture/README.md#公開-api)

### 3 チャンネル以上の出力

5.1 などの音源を、そのままのチャンネルで出力する。現在は stereo にまとめる。口がチャンネルの並びを伝えていないため、`StreamSpec` に
並びを加える必要がある。

Revisit when: 多チャンネルの出力機器で使う需要が出たとき
Related: [時間管理](architecture/timeline.md#サンプルレートの変換)

### 圧縮音声のオフロード再生

Android などで、デコードを音声 DSP に任せ、CPU を長く眠らせる。位置、継ぎ目、対応形式が端末の実装に依存し、このエンジンが保証する性質を
保てない。

Revisit when: 画面を消した再生の電力が、デコードのまとめ処理では足りないと分かったとき
Related: [電力](architecture/playback.md#電力)

### 番号が重複した、つなげた Ogg

[つなげた Ogg](architecture/media.md#つなげた-ogg) は、部分ごとに違う番号（serial number）を付けることが規格（RFC 3533）で義務づけられており、エンジンはこの番号で
見分ける。同じファイルをそのまま二つつなげたものなど、番号が重複したものは見分けられず、一つの録音として扱う。規格が認めていないつなげ方なので、
[対応しないもの](architecture/contract.md#一つのファイルに複数の録音があるとき)とした。そのとき起きることは次のとおりである。

- 長さが、最後の部分だけの値になる。終わりまで再生すると直る。
- seek の後の位置が、前の部分の長さだけずれることがある。
- 部分ごとに符号化の設定が違うと、後の部分の音が正しく出ない。Opus では音量が違い、bit 数の違う FLAC では鳴らず、Vorbis では最大の振幅の 100 倍を超える雑音に
  なることがある。

通常の道具は番号を乱数で決めるため、別々に作ったファイルで重複することはまれである。FFmpeg は、再現できる出力（bitexact）を指定すると、いつも同じ番号を付ける。
確実に見分けるには、途中をすべて読むしかない。page の通し番号は部分ごとに 0 へ戻るが、末尾の 1 個を見ても分からない。普通の Ogg を開くたびに全部を読むことに
なるため見送った。

Revisit when: 番号が重複したファイルが実際に見つかったとき（特に、雑音が出たとき）、または読み取りを増やさずに見分けられるとき
Related: [つなげた Ogg](architecture/media.md#つなげた-ogg)
Trace: [PR #11](https://github.com/keita-t/drive-player-engine/pull/11)

### 対応しない音声形式

ExoPlayer が扱う音声形式のうち、次のものは鳴らせない。どれも `components.txt` への追加だけでは足りない。

| 形式 | 足りないもの |
|---|---|
| AC-4 | FFmpeg にデコーダーがない。ExoPlayer も端末のデコーダーに任せている |
| MPEG-H 3D Audio | FFmpeg では `libmpeghdec` だけが復号でき、そのライセンスは LGPL と両立しない（`--enable-nonfree` が要る） |
| IAMF | FFmpeg は容れ物と中の音を読めるが、それらを一つの音に混ぜる処理を持たない。`libiamf` を加えるか、自作する必要がある |
| DTS:X（DTS-UHD Profile 2） | FFmpeg にデコーダーがない |
| MIDI | 音そのものを含まない。シンセサイザーと音色のデータが要る |

AC-4、MPEG-H、DTS:X は、Android では端末の MediaCodec で復号できることがある。その場合は結合層に別の `MediaOpener` を作ることになるが、
前後の余分と seek の正確さが端末の実装に依存する。

Revisit when: これらのファイルを再生する需要が出たとき、または FFmpeg の LGPL の範囲にデコーダーが加わったとき
Related: [対応形式](architecture/media.md#対応形式)

### 動画用の容れ物に入った音声

MPEG-TS、MPEG-PS、FLV、AVI の音声。demuxer を加えれば音は鳴るが、時刻の飛びや途中からの開始が普通にあり、frame の位置を保証するための検討が
形式ごとに要る。音声だけのファイルに使われることは少ないため、音声だけを扱う間は見送る。

Revisit when: [動画の再生](TODO.md#動画を再生する)に着手するとき
Related: [対応形式](architecture/media.md#対応形式)

### 古い QuickTime の音声コーデック

CAF、AIFC、MOV には、MACE、QDM2、GSM、QCELP、iLBC などの古いコーデックも入る。FFmpeg にデコーダーはあるが、試すためのファイルを作れず、
約束を満たすか確かめられない。

Revisit when: 実物のファイルが手に入り、再生する需要が出たとき
Related: [対応形式](architecture/media.md#対応形式)
