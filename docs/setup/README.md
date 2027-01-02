# セットアップと検証

## 開発コンテナ

Docker と、VS Code の拡張 [Dev Containers](https://marketplace.visualstudio.com/items?itemName=ms-vscode-remote.remote-containers) があれば、
ほかに何も要らない。リポジトリを VS Code で開き、コマンドパレットで「Dev Containers: Reopen in Container」を選ぶ。初回は、イメージと FFmpeg の
ビルドに時間がかかる。終われば、以下の[ビルドと実行](#ビルドと実行)と[検証](#検証)のコマンドが、コンテナの端末でそのまま動く。

- **中身は CI と同じである。** Ubuntu 24.04 と、workflow が使う版の Rust に、日々の作業に要る道具を加えている
  （[Dockerfile](../../.devcontainer/Dockerfile)）。まれに使う道具は、要るときに足す（[テスト用メディア](#テスト用メディア)、
  [FFmpeg の版を上げる](#ffmpeg-の版を上げる)）。
- **ビルドの結果は作業ツリーに置かない。** FFmpeg と cargo の出力は、コンテナの `/home/vscode/build` に付けた Docker のボリュームに入る。
  コンテナを作り直しても残る。作業ツリーに `.local_build/` と `target/` は作られず、コンテナの外でビルドした結果と混ざることもない。
- **AI エージェントの設定は残る。** Claude Code と Codex の設定の保存先、ローカル PC からの移行、バックアップと復元は
  [AI エージェントのセットアップ](ai-agents.md) を参照する。
- **音は外へ流す。** Linux のデスクトップでは、`dpe play` の音が PulseAudio（または PipeWire）へ流れる。ほかの環境では鳴らない。`render` は
  どこでも使える。

Android 向けのビルドは含まない。[結合層](https://github.com/keita-t/drive-player-engine-android)が、Android SDK とともに行う。

ビルド用のボリュームはリポジトリを置いた場所ごとに分かれ、名前は `drive-player-engine-build-` で始まる。削除すると FFmpeg を含めて最初からビルドし直す。

## コンテナを使わない場合に必要なもの

| もの | 用途 |
|---|---|
| Rust 1.96 以降（`rustfmt`、`clippy` を含む） | すべて。[rustup](https://rustup.rs/) での導入を薦める |
| C コンパイラ、`make`、`curl`、`tar`、`xz` | FFmpeg のビルド |
| `nasm`（x86-64 のみ、任意） | デコードの高速化。なくてもビルドできる |
| `pkg-config` と ALSA の開発用ファイル（Linux のみ） | `crates/cpal`。Arch Linux では `alsa-lib`、Debian 系では `libasound2-dev` |
| Python 3 | 文書とスクリプトの検査。テスト用メディアの生成 |
| Android NDK（任意） | Android 向けの FFmpeg のビルド |

## 準備

開発コンテナでは、作ったときに済んでいる。

FFmpeg を一度だけビルドする。取得元のハッシュとライセンスの構成は、スクリプトが確かめる。

```bash
third-party/ffmpeg/build.sh                          # このマシン向け
third-party/ffmpeg/build.sh aarch64-linux-android    # Android 向け。ANDROID_NDK_HOME か ANDROID_HOME が要る
```

成果物は `.local_build/ffmpeg/<target>/` に入り、`crates/ffmpeg-sys` の build script がそこを探す。レシピが変わらなければ、次からは何もせず終わる。
別の場所の FFmpeg を使う場合は、環境変数 `FFMPEG_PREFIX` で指定する。版が合わなければビルドは止まる。

`.local_build/` と `target/` は Git に入らない。中身はすべて作り直せるので、いつ削除してもよい。別の場所に置くには、環境変数 `DPE_BUILD_DIR` と
`CARGO_TARGET_DIR` で指定する。

## ビルドと実行

```bash
cargo build --workspace
cargo run --release -p drive-player-engine-cli -- play a.flac b.flac     # 続けて再生する
cargo run --release -p drive-player-engine-cli -- render out.wav a.flac b.flac   # 鳴るはずの音を WAV に書く
cargo run --release -p drive-player-engine-cli -- info a.flac            # 形式と長さを調べる
```

`render` は、本物のエンジンを通した音を、待たずにファイルへ書く。継ぎ目を波形で確かめるのに使う。

ビルドした `dpe` を直接実行するときは、`LD_LIBRARY_PATH` に FFmpeg の `lib`（`.local_build/ffmpeg/<target>/lib`）を加える。`cargo run` と `cargo test` では要らない。

## 検証

変更を終える前に、次が成功することを確かめる。

```bash
scripts/check.sh                # すべて
scripts/check.sh test docs      # 一部だけ。format、lint、test、model、scripts、docs から選ぶ
```

### 検証の種類

| 部分 | 保証すること | 場所 |
|---|---|---|
| `test`（部品） | 変換の品質と frame の数、時計、テープ、番号の付け方 | 各 module の `tests` |
| `test`（進行） | 何が、どの順で、どの位置として聞こえるか。スレッドを使わず、仮想の時間と出力で動かす | `crates/engine/src/studio/behaviour.rs` |
| `test`（無作為な操作） | どんな操作、障害、届かないバイト、スレッドの入れ違いの列でも、`snapshot` の位置が、聞こえている frame と一致し、鳴るはずの frame が一つも欠けない。音が乱れている間は、ずれの上限を守る。どのサンプルレートでも、再生中の位置は実時間で進み、止まったままにならない | `crates/engine/src/studio/chaos.rs` |
| `test`（形式） | 全 fixture が、元の frame を過不足なく返す。seek の先が通しの再生と一致する。読み取りの失敗が終わりに見えない。一部が壊れていても終わりまで進む | `crates/ffmpeg/tests/formats.rs` |
| `test`（seek で読む量） | `MediaInfo::seeking` の答えが、全 fixture で、seek が実際に読む量と合う。Matroska では、索引がないもの、音声の一部しか載っていないもの、映像のものしかないもの、場所の述べ方が違うものも組み立てて確かめる。大きさが一定の音声では、計算した場所が先頭から数えた場所と一致し、途中で大きさが変わるファイルを見分けることを確かめる。推定で移動する MP3 では、ずれが述べた上限に収まり、後の正確な seek に混ざらず、終わりで直ることを確かめる | `crates/ffmpeg/src/seeking.rs` |
| `test`（出力の入れ替わり） | 出力が続けて失われ、知らせが前後しても、次の出力を開く。実際のスレッドで動かす | `crates/engine/tests/outputs.rs` |
| `test`（全体） | 実際のスレッドと FFmpeg を通して、分けた二曲が元どおりにつながる | `crates/ffmpeg/tests/playback.rs` |
| `test`（コマンド） | `dpe` がファイルを続けて書き出し、ごく短いファイルも落とさない。再生できないファイルは飛ばして先へ進み、書き出せなければ失敗で終わる | `crates/cli/tests/render.rs` |
| `test`（ライセンス） | link した FFmpeg が LGPL 2.1 以降である | `crates/ffmpeg/tests/license.rs` |
| `model` | テープに触る三者の、あらゆる割り込み方で約束が守られる（[loom](https://github.com/tokio-rs/loom)） | `crates/engine/src/tape.rs` の `model` |
| `format`、`lint` | `rustfmt` と `clippy` の指摘がない | — |
| `scripts` | エージェントの設定を移すスクリプトが、退避した中身を元どおりに戻し、消す前に控えを取り、写すべきものだけを写す。`docker` の代役を使い、コンテナも実際の設定も触らない。Python 3.11 以降が要る | `scripts/test_agent_settings.py` |
| `docs` | Markdown のリンクと見出しが存在し、どの文書にも到達できる | `scripts/check_docs.py` |

自動テストは音を鳴らさず、音声デバイスも要らない。実際のデバイスを通す確認は `dpe play` で行う。

### カバレッジ

```bash
rustup component add llvm-tools     # 初回だけ。開発コンテナには入っている
scripts/coverage.sh
```

テストが通った行を数え、画面に一覧を、cargo の出力先の `coverage/lcov.info` に詳細を書く。テストとその道具、自動生成した宣言は数えない。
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

Rust の版は workflow で固定している。上げるときは、両方の workflow、[Dockerfile](../../.devcontainer/Dockerfile)、`Cargo.toml` の
`rust-version` を見直す。

## テスト用メディア

`fixtures/` のファイルは、数式で決まる一つの信号を各形式にしたものである。`-a` と `-b` の付くものは、信号を途中で二つに分けてあり、続けて再生
すると元に戻る。`-long` の付くものは、page の区切りが seek に影響する Ogg のために長くしてある。`bare` は、前後の余分を述べる情報のないものである。
テストは同じ数式から期待値を計算する。
作り直すには、`libmp3lame`、`libvorbis`、`libopus`、`libopencore-amrnb`、`libvo-amrwbenc` を含む、エンジンと同じ版の `ffmpeg` コマンドと、
MKVToolNix の `mkvmerge` を用意して、次を実行する。

```bash
fixtures/generate.py
```

Ubuntu の package の `ffmpeg` は古く、作ったファイルがテストに合わない。開発コンテナでは、取得済みの source から、生成に要る部分だけを
ビルドする。

```bash
sudo apt-get update && sudo apt-get install -y mkvtoolnix \
    libmp3lame-dev libvorbis-dev libopus-dev libopencore-amrnb-dev libvo-amrwbenc-dev
mkdir -p ~/build/ffmpeg-program && cd ~/build/ffmpeg-program
../ffmpeg/src/ffmpeg-*/configure --disable-everything --disable-autodetect --disable-doc --disable-ffplay --disable-ffprobe \
    --enable-version3 --enable-lib{mp3lame,vorbis,opus,opencore-amrnb,vo-amrwbenc} \
    --enable-protocol=file,pipe,fd --enable-filter=aresample,aformat,anull,asetnsamples,asetpts --enable-demuxer='pcm*' --enable-decoder='pcm*' \
    --enable-muxer=wav,aiff,caf,flac,ipod,mp4,tgp,matroska,matroska_audio,webm,ogg,oga,opus,mp3,mp2,adts,ac3,eac3,amr \
    --enable-encoder='pcm*,adpcm_ima_wav,adpcm_ima_qt,flac,alac,aac,ac3,eac3,dca,truehd,mp2' \
    --enable-encoder=libmp3lame,libvorbis,libopus,libopencore_amrnb,libvo_amrwbenc
make -j"$(nproc)" ffmpeg
cd - && PATH="$HOME/build/ffmpeg-program:$PATH" fixtures/generate.py
```

どちらのコマンドも生成に使うだけで、エンジンには含まれない。`--enable-version3` は AMR のエンコーダーに要るもので、エンジンが使う FFmpeg には
付けない。エンコーダーのライブラリの版が違うと、MP3、Opus、AAC のファイルの内容は元と一致しないが、テストには影響しない。形式を加える手順は[デコード](../architecture/media.md#形式を追加する)を参照する。

## FFmpeg の版を上げる

1. 新しい release の署名を確かめ、`third-party/ffmpeg/source.properties` の版、URL、SHA-256 を書き換える。
2. `third-party/ffmpeg/build.sh` を実行する。
3. major version が変わった場合は、`crates/ffmpeg-sys/generate.sh` で C の宣言を作り直し、`build.rs` の版を合わせる。`bindgen` と clang が要る。
   開発コンテナでは、`sudo apt-get update && sudo apt-get install -y clang libclang-dev` と
   `cargo install --locked --version 0.73.2 bindgen-cli` で入る。clang は Android NDK のものでもよい（スクリプトの冒頭に例がある）。
4. `scripts/check.sh` を実行する。
