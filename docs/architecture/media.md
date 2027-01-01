# デコード

`crates/ffmpeg` の `FfmpegOpener` が、FFmpeg（libavformat / libavcodec）で `MediaOpener` を実装する。中核に対する約束は二つだけである。

1. **エンコード前にあった frame だけを、続けて渡す。** 最初の frame が 0 番で、最後の frame が最後の番号になる。エンコーダーが付け足した遅延や
   padding は渡さない。
2. **seek は、指定した番号の frame へ移動する。**

ギャップレス再生と正確な位置は、この二つから成り立つ。

## 対応形式

| 容れ物 | 確かめた中身 | 前後の余分の情報源 |
|---|---|---|
| WAV | PCM、IMA ADPCM | 全体の長さ |
| AIFF / AIFC | PCM、IMA ADPCM | なし（PCM には余分がない） |
| CAF | PCM、ALAC、AAC、Opus、IMA ADPCM | packet table |
| FLAC | FLAC | なし（余分がない） |
| MP3 | MP3 | Xing / LAME header、`iTunSMPB` |
| MP4 / M4A / 3GP（分割されたものを含む） | AAC、ALAC、FLAC、Opus、E-AC-3、DTS、AMR | edit list、`iTunSMPB`、全体の長さ |
| Matroska / WebM | PCM、FLAC、AAC、Vorbis、Opus、AC-3、TrueHD | codec delay、discard padding |
| Ogg | Vorbis、Opus、FLAC | granule position、pre-skip |
| 容れ物なし | MP2、AAC（ADTS）、AC-3、E-AC-3、AMR | なし |

PCM は、8 / 16 / 24 / 32 bit 整数と 32 / 64 bit 浮動小数点、A-law、µ-law を扱う。上の表はテストで確かめた組み合わせである。ほかの組み合わせ
（CAF の MP3、Matroska の DTS など）も、FFmpeg の demuxer が対応していれば同じデコーダーで鳴る。

前後の余分を述べる情報を持たない file（タグのない MP3、容れ物のない形式、edit list のない 3GP など）は、余分も含めて再生する。推測では
削らない。音全体が一つの page に収まる、ごく短い Vorbis は、FFmpeg が末尾の 128 frame（約 3 ミリ秒）を余分に削る。

Dolby Atmos は、E-AC-3 と TrueHD に含まれる通常のチャンネルの音だけを鳴らす。音の位置を表す情報は使わない。

完結した Ogg を後ろにつなげたファイル（chained）は、特別に扱わない。先頭から通せば最後まで鳴る。長さは最後の部分だけの値になり、終わりまで
再生すると直る。seek は保証しない（[見送った理由](../DEFERRED.md#つなげた-ogg-の長さと-seek)）。

形式は FFmpeg をビルドするときに決まり、リポジトリでは [components.txt](../../third-party/ffmpeg/components.txt) が正本である。`crates/ffmpeg` の
code は形式を列挙せず、FFmpeg に任せると上の二つの約束を守れない箇所でだけ、形式の名前を見る。

対応しない形式とその理由は[保留記録](../DEFERRED.md#対応しない音声形式)にある。

### 形式を追加する

1. `third-party/ffmpeg/components.txt` に demuxer、parser、decoder を書き足し、`third-party/ffmpeg/build.sh` を実行する。
2. `fixtures/generate.py` の一覧に加えて実行する。
3. `cargo test -p drive-player-engine-ffmpeg` を実行する。

テストは `fixtures/` の全ファイルに同じ条件を課す。frame の数と長さが元と一致すること、seek の先の音が通しの再生と一致すること、二つに
分けた曲がつながること、読み取りの失敗が終わりに見えないことである。これを満たさない形式は加えない。余分を述べる情報のない形式だけは、一覧の `lead` と `tail` に余分の
長さを書き、それ以外の frame が出ないことを確かめる。
seek の後に落ち着くまで長くかかるコーデックは、`reader.rs` の `preroll` に必要な長さを足す。

## frame の番号

音は、復号した順に続けて渡す。容れ物の時刻には、ミリ秒に丸めたものや誤ったものがあるため、続きを渡すときには見ない。時刻を使うのは、開いた
直後と seek の直後に、どの frame に着いたかを知るときだけである（`numbering.rs`）。0 番より前の frame は、エンコーダーの遅延なので捨てる。

Matroska のように時刻が frame より粗い容れ物では、時刻だけでは frame が一つに決まらない。デコーダーが返す block は決まった間隔で始まるので、
最初の二つの block から間隔を測り、時刻に最も近い block の先頭に着いたとみなす。block の間隔は時刻の誤差より長いため、取り違えない。例外は
次の二つで、どちらも位置が約 1.5 ミリ秒ずれることがある。

- mkvmerge で作った、Matroska の Vorbis。最初の packet の長さの数え方が FFmpeg と違う。
- block の長さが途中で変わり、先頭が間隔に合わないファイル。

Matroska は全体の長さも丸めて述べるため、長さは `Length::Estimated` になり、終わりまで再生すると正確になる。

## 壊れたメディア

**読めた音を、順につなげて鳴らす。** 壊れた部分を無音で埋めたり、時刻を推測して位置を直したりはしない。守るのは、止まらずに終わりまで進む
ことだけである。

| 状態 | 扱い |
|---|---|
| 復号できない部分がある | 飛ばして、次に読める音へ続ける。その後の位置は、飛ばした分だけ手前を示す |
| 時刻が飛ぶ、または戻る | 従わない。数えた番号を続ける |
| 述べられた長さが誤っている | 音に従って進み、終わりまで再生した時点で正しい長さになる。それまでの seek は、述べられた長さの範囲に限る |
| 復号できない packet が 200 個続く | 壊れたファイルとして `Failed` にする |

無音として記録された部分は、正常な音なのでそのまま鳴る。エンジンは音の大きさを見ない。例外は、録音を止めていた区間を時刻の飛びだけで表す
ファイルで、データがないため、その区間は詰まる。映像と合わせるときは、この区間をデコーダーの側で無音にする必要がある。

通信の失敗はこれに含めない。[読み取りの失敗](#読み取りの失敗)として、終わりとは厳密に区別する。

## seek

圧縮された音は、前の部分に依存して復号される。目的の frame より手前から復号を始め、落ち着くまでの分を捨てて、目的の frame ちょうどから
渡す。手前の長さはコーデックごとに決める。

`AudioReader::seek` は着いた番号を返す。目的の frame より前に音が終わるなら、その終わりの番号になる。長さを述べない MP3 などでは、これで初めて
正確な長さが分かる。

着いた場所は、時刻が付いた最初の frame から決める。それより前に復号した frame は、そこから数え戻す。Ogg の page は、中の一部の packet にしか
時刻がない。FFmpeg は残りを推測して埋めるが、seek の後は数 block ずれた時刻になることがある。そこで Ogg では、埋めずに容れ物が述べた時刻だけを
受け取る（`input.rs`）。

demuxer が目的の場所を見つけられない、通り過ぎた、または着いた場所の時刻が分からない場合は、1 秒、10 秒、先頭の順に手前から試し直す。FFmpeg の FLAC の demuxer は、
末尾の直前を見つけられない。

MP3、容れ物のない形式、索引のない Matroska は、時刻の索引を持たないため、初めて通る場所までのバイトを読んで数える。位置は正確になるが、遠隔の
ファイルで先の方へ移動すると、そこまでの転送を待つ。分割された MP4 は、開くときに全体の分割を調べるため、細かく分割されていると、開くだけで
ファイルのほとんどを読む。

seek の先の音を通しの再生と一致させるため、FFmpeg の次の動作には `crates/ffmpeg` の側で対処する。

- AMR のデコーダーは、状態を捨てる命令に応じない。seek のたびに作り直す（`decoder.rs`）。
- AC-3 のデコーダーは、省かれた帯域を乱数の雑音で埋める。同じ場所では同じ雑音になる設定にする（`decoder.rs`）。
- CAF の demuxer は、エンコーダーの遅延の部分へ戻れない。そこへ戻るときは開き直す（`input.rs`）。

AIFC と CAF の IMA ADPCM は、途中から始めるための値を粗く持つ。AAC は、雑音に置き換えた帯域を乱数で作る。この二つでは、seek の後の音が
通しの再生とわずかに異なる（最大の振幅に対して約 0.5%）。frame の位置はずれない。

## 読み取りの失敗

FFmpeg の入力層は、読み取りの失敗とファイルの終わりを同じ状態にする。そのまま従うと、通信が切れた曲が「最後まで再生された」ことになる。
そこで、FFmpeg にバイトを渡す側（`input.rs` の `Cursor`）が失敗を覚えておき、packet を受け取るたびに確かめて、失敗として返す。

## ライセンス

エンジンは LGPL 2.1 以降で配布する（[LICENSE](../../LICENSE)）。FFmpeg も同じ条件の部分だけで構成し、共有ライブラリとして link する。
受け取った人は、自分でビルドした FFmpeg に差し替えられる。

- 取得元と SHA-256 は [source.properties](../../third-party/ffmpeg/source.properties) に固定する。改変はしない。
- `--enable-gpl`、`--enable-version3`、`--enable-nonfree` は使わない。ビルドは configure の結果を確かめ、違えば止まる。link したライブラリが
  述べるライセンスも、テストで確かめる。
- ライブラリ名に `-dpe` を付ける（`libavcodec-dpe.so`）。多くの Linux に入っている FFmpeg は GPL で構成されており、取り違えを防ぐ。
- ビルドは `build-info.txt`（版、取得元、configure の引数）とライセンス本文を成果物に添える。配布するときは、これらと対応するソースの
  入手方法を一緒に示す。

## 関連文書

- [時間管理](timeline.md)
- [セットアップと検証](../setup/README.md)
