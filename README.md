# drive-player-engine

[![Build](https://github.com/keita-t/drive-player-engine-core/actions/workflows/build.yml/badge.svg?branch=main)](https://github.com/keita-t/drive-player-engine-core/actions/workflows/build.yml?query=branch%3Amain)
[![Coverage](https://codecov.io/github/keita-t/drive-player-engine-core/graph/badge.svg?branch=main)](https://app.codecov.io/github/keita-t/drive-player-engine-core)
[![License](https://img.shields.io/github/license/keita-t/drive-player-engine-core)](LICENSE)

[DrivePlayer](https://github.com/keita-t/drive-player) のために書かれた再生エンジンですが、汎用性を重視して設計されています。Rust で書かれ、FFmpeg（LGPL 2.1 以降の範囲だけで構成）でデコードします。特定のアプリや OS には依存せず、音の出力、ファイルの読み取り、デコーダーを外から差し込んで使います。

- **ギャップレス再生** — 曲と曲の間に 1 sample の隙間も重なりも作りません。エンコーダーが付け足した前後の無音は取り除きます。
  サンプルレートやチャンネル数が違う曲も、途切れずにつながります。
- **正確な時刻** — 再生位置は「いま聞こえている sample の番号」から計算します。seek や一時停止の直後に古い位置を返すことはなく、
  長時間の再生でも誤差は積もりません。何をどこまで約束するかは、[約束](docs/architecture/contract.md)にまとめています。
- **省電力** — 数秒分をまとめてデコードして眠ります。一時停止中は、どのスレッドも起きません。

```text
アプリ
  └ 環境ごとの結合層（Android は drive-player-engine-android）
      └ エンジンの中核（このリポジトリの crates/engine）
          ├ デコードの口   ← FFmpeg による実装（crates/ffmpeg）
          ├ 音声出力の口   ← 結合層による実装。PC 用は crates/cpal
          └ バイト入力の口 ← アプリによる実装
```

## 対応形式

次の音声を再生します。動画はまだ再生できません。

- **容れ物:** WAV、AIFF / AIFC、CAF、FLAC、MP3、MP4 / M4A / 3GP、Matroska / WebM、Ogg、ADTS
- **コーデック:** PCM、FLAC、ALAC、MP3（MP1、MP2 を含む）、AAC、Vorbis、Opus、AC-3、E-AC-3、DTS、TrueHD、AMR、IMA ADPCM

組み合わせごとの詳細と、形式の追加方法は[デコード](docs/architecture/media.md#対応形式)を参照してください。

## 試す

Docker と VS Code があれば、[開発コンテナ](docs/setup/README.md#開発コンテナ)で開くだけで準備が終わります。使わない場合は、Rust、C コンパイラ、
`make`、`curl` が必要です。詳細は[セットアップと検証](docs/setup/README.md)にあります。

```bash
third-party/ffmpeg/build.sh                                        # 初回だけ。FFmpeg をビルドする
cargo run --release -p drive-player-engine-cli -- play 1.flac 2.flac   # 続けて再生する
```

## Android で使う

Kotlin の API と `AudioTrack` への出力は [drive-player-engine-android](https://github.com/keita-t/drive-player-engine-android) にあります。

## ライセンス

[GNU Lesser General Public License 2.1](LICENSE) またはそれ以降の版です。使用する FFmpeg も、同じ条件の部分だけで構成しています
（[構成と取得元](docs/architecture/media.md#ライセンス)）。

## 開発者向けドキュメント

- 規約と作業前の確認事項: [プロジェクト憲章](docs/project-charter.md)
- 構造、時間管理、公開契約: [アーキテクチャ](docs/architecture/README.md)
- ビルドとテスト: [セットアップと検証](docs/setup/README.md)
- 正本文書の一覧と読書順: [文書案内](docs/README.md)
