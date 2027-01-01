# デコード

`crates/ffmpeg` の `FfmpegOpener` が、FFmpeg（libavformat / libavcodec）で `MediaOpener` を実装する。中核に対する約束は二つだけである。

1. **エンコード前にあった frame だけを渡す。** 最初の frame が 0 番で、最後の frame が最後の番号になる。エンコーダーが付け足した遅延や
   padding は渡さない。
2. **すべての frame に正しい番号を付ける。**

ギャップレス再生と正確な位置は、この二つから成り立つ。

## 対応形式

| 容れ物 | コーデック | 前後の余分の情報源 |
|---|---|---|
| WAV | PCM（8 / 16 / 24 / 32 bit 整数、32 bit 浮動小数点） | なし（余分がない） |
| FLAC | FLAC | なし（余分がない） |
| MP3 | MP3 | Xing / LAME header、`iTunSMPB` |
| MP4 / M4A | AAC、ALAC | edit list、`iTunSMPB` |
| Ogg | Vorbis、Opus、FLAC | granule position、pre-skip |

前後の余分を述べる情報を持たない file（タグのない MP3 など）は、余分も含めて再生する。推測では削らない。

形式は FFmpeg をビルドするときに決まり、`crates/ffmpeg` の code は形式を列挙しない。リポジトリでは
[components.txt](../../third-party/ffmpeg/components.txt) が正本である。

### 形式を追加する

1. `third-party/ffmpeg/components.txt` に demuxer、parser、decoder を書き足し、`third-party/ffmpeg/build.sh` を実行する。
2. `fixtures/generate.py` の一覧に加えて実行する。
3. `cargo test -p drive-player-engine-ffmpeg` を実行する。

テストは `fixtures/` の全ファイルに同じ条件を課す。frame の数と長さが元と一致すること、seek の先の音が通しの再生と一致すること、二つに
分けた曲がつながること、読み取りの失敗が終わりに見えないことである。これを満たさない形式は、ギャップレスで再生できない形式として加えない。
seek の後に落ち着くまで長くかかるコーデックは、`reader.rs` の `preroll` に必要な長さを足す。

## frame の番号

番号は数えて付ける。容れ物の時刻には、ミリ秒に丸めたものや誤ったものがあるため、次の場合だけ時刻に従う（`numbering.rs`）。

| 場合 | 扱い |
|---|---|
| 数える起点がない（開いた直後、seek の直後） | 時刻から番号を決める |
| 丸めでは説明できないほど、数えた番号より進んでいる | 途中が欠けている。進んだ番号を付け、中核が無音で埋める |
| 1 秒以内だけ戻っている | 同じ音が二度来た。中核が重なりを捨てる |
| 1 秒を超えて戻る、または 60 秒を超えて進む | 時計が狂ったとみなし、数えた番号を続ける |

0 番より前になる frame は、エンコーダーの遅延なので捨てる。

## seek

圧縮された音は、前の部分に依存して復号される。目的の frame より手前から復号を始め、落ち着くまでの分を捨てて、目的の frame ちょうどから
渡す。手前の長さはコーデックごとに決める。

demuxer が目的の場所を見つけられない、または通り過ぎた場合は、1 秒、10 秒、先頭の順に手前から試し直す。FFmpeg の FLAC の demuxer は、
末尾の直前を見つけられない。

MP3 は時刻の索引を持たないため、初めて通る場所までのバイトを読んで数える。位置は正確になるが、遠隔のファイルで先の方へ移動すると、
そこまでの転送を待つ。

## 読み取りの失敗

FFmpeg の入力層は、読み取りの失敗とファイルの終わりを同じ状態にする。そのまま従うと、通信が切れた曲が「最後まで再生された」ことになる。
そこで、FFmpeg にバイトを渡す側（`input.rs` の `Cursor`）が失敗を覚えておき、packet を受け取るたびに確かめて、失敗として返す。

復号できない packet は飛ばし、欠けた分は番号の差として無音になる。200 個続いたら、壊れたファイルとして打ち切る。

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
