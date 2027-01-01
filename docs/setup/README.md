# セットアップと検証

## 必要なもの

| もの | 用途 |
|---|---|
| Rust 1.96 以降（`rustfmt`、`clippy` を含む） | すべて。[rustup](https://rustup.rs/) での導入を薦める |
| C コンパイラ、`make`、`curl`、`tar`、`xz` | FFmpeg のビルド |
| `nasm`（x86-64 のみ、任意） | デコードの高速化。なくてもビルドできる |
| `pkg-config` と ALSA の開発用ファイル（Linux のみ） | `crates/cpal`。Arch Linux では `alsa-lib`、Debian 系では `libasound2-dev` |
| Python 3 | 文書の検査。テスト用メディアの生成 |
| Android NDK（任意） | Android 向けの FFmpeg のビルド |

## 準備

FFmpeg を一度だけビルドする。取得元のハッシュとライセンスの構成は、スクリプトが確かめる。

```bash
third-party/ffmpeg/build.sh                          # このマシン向け
third-party/ffmpeg/build.sh aarch64-linux-android    # Android 向け。ANDROID_NDK_HOME か ANDROID_HOME が要る
```

成果物は `.local_build/ffmpeg/<target>/` に入り、`crates/ffmpeg-sys` の build script がそこを探す。レシピが変わらなければ、次からは何もせず終わる。
別の場所の FFmpeg を使う場合は、環境変数 `FFMPEG_PREFIX` で指定する。版が合わなければビルドは止まる。

`.local_build/` と `target/` は Git に入らない。

## ビルドと実行

```bash
cargo build --workspace
cargo run --release -p drive-player-engine-cli -- play a.flac b.flac     # 続けて再生する
cargo run --release -p drive-player-engine-cli -- render out.wav a.flac b.flac   # 鳴るはずの音を WAV に書く
cargo run --release -p drive-player-engine-cli -- info a.flac            # 形式と長さを調べる
```

`render` は、本物のエンジンを通した音を、待たずにファイルへ書く。継ぎ目を波形で確かめるのに使う。

ビルドした `dpe` を直接実行するときは、`LD_LIBRARY_PATH` に `.local_build/ffmpeg/<target>/lib` を加える。`cargo run` と `cargo test` では要らない。

## 検証

変更を終える前に、次が成功することを確かめる。

```bash
scripts/check.sh                # すべて
scripts/check.sh test docs      # 一部だけ。format、lint、test、model、docs から選ぶ
```

### 検証の種類

| 部分 | 保証すること | 場所 |
|---|---|---|
| `test`（部品） | 変換の品質と frame の数、時計、テープ、番号の付け方 | 各 module の `tests` |
| `test`（進行） | 何が、どの順で、どの位置として聞こえるか。スレッドを使わず、仮想の時間と出力で動かす | `crates/engine/src/studio/behaviour.rs` |
| `test`（無作為な操作） | どんな操作、障害、届かないバイト、スレッドの入れ違いの列でも、`snapshot` の位置が、聞こえている frame と一致し、鳴るはずの frame が一つも欠けない。音が乱れている間は、ずれの上限を守る。どのサンプルレートでも、再生中の位置は実時間で進み、止まったままにならない | `crates/engine/src/studio/chaos.rs` |
| `test`（形式） | 全 fixture が、元の frame を過不足なく返す。seek の先が通しの再生と一致する。読み取りの失敗が終わりに見えない。一部が壊れていても終わりまで進む | `crates/ffmpeg/tests/formats.rs` |
| `test`（出力の入れ替わり） | 出力が続けて失われ、知らせが前後しても、次の出力を開く。実際のスレッドで動かす | `crates/engine/tests/outputs.rs` |
| `test`（全体） | 実際のスレッドと FFmpeg を通して、分けた二曲が元どおりにつながる | `crates/ffmpeg/tests/playback.rs` |
| `test`（コマンド） | `dpe` がファイルを続けて書き出し、ごく短いファイルも落とさない。再生できないファイルは飛ばして先へ進み、書き出せなければ失敗で終わる | `crates/cli/tests/render.rs` |
| `test`（ライセンス） | link した FFmpeg が LGPL 2.1 以降である | `crates/ffmpeg/tests/license.rs` |
| `model` | テープに触る三者の、あらゆる割り込み方で約束が守られる（[loom](https://github.com/tokio-rs/loom)） | `crates/engine/src/tape.rs` の `model` |
| `format`、`lint` | `rustfmt` と `clippy` の指摘がない | — |
| `docs` | Markdown のリンクと見出しが存在し、どの文書にも到達できる | `scripts/check_docs.py` |

自動テストは音を鳴らさず、音声デバイスも要らない。実際のデバイスを通す確認は `dpe play` で行う。

### カバレッジ

```bash
rustup component add llvm-tools     # 初回だけ
scripts/coverage.sh
```

テストが通った行を数え、画面に一覧を、`target/coverage/lcov.info` に詳細を書く。テストとその道具、自動生成した宣言は数えない。
`crates/cpal` は音声デバイスが要るため、テストは通らない。

### CI

`main` への push と Pull Request ごとに、GitHub Actions（[build.yml](../../.github/workflows/build.yml)）が `scripts/check.sh` を実行する。

| 環境 | 項目 |
|---|---|
| Linux x86-64 | すべて |
| Linux ARM64 | `test`、`model`。Android と同じ CPU の種類で確かめる |
| Linux x86-64、対応する最も古い Rust | `test` |

カバレッジは [coverage.yml](../../.github/workflows/coverage.yml) が測り、[Codecov](https://app.codecov.io/github/keita-t/drive-player-engine-core)
へ送る。Codecov の判定は参考として表示するだけで、CI の成否には影響しない。送信には、リポジトリの secret `CODECOV_TOKEN` を使う。

Rust の版は workflow で固定している。上げるときは、両方の workflow と `Cargo.toml` の `rust-version` を見直す。

## テスト用メディア

`fixtures/` のファイルは、数式で決まる一つの信号を途中で二つに分け、各形式にしたものである。`-long` の付くものは、page の区切りが seek に
影響する Ogg のために、二つに分けずに長くしてある。テストは同じ数式から期待値を計算する。
作り直すには、`libmp3lame`、`libvorbis`、`libopus` を含む `ffmpeg` コマンドを用意して、次を実行する。

```bash
fixtures/generate.py
```

`ffmpeg` コマンドは生成に使うだけで、エンジンには含まれない。形式を加える手順は[デコード](../architecture/media.md#形式を追加する)を参照する。

## FFmpeg の版を上げる

1. 新しい release の署名を確かめ、`third-party/ffmpeg/source.properties` の版、URL、SHA-256 を書き換える。
2. `third-party/ffmpeg/build.sh` を実行する。
3. major version が変わった場合は、`crates/ffmpeg-sys/generate.sh` で C の宣言を作り直し、`build.rs` の版を合わせる。`bindgen` と clang が要る。
   clang は Android NDK のものでもよい（スクリプトの冒頭に例がある）。
4. `scripts/check.sh` を実行する。
