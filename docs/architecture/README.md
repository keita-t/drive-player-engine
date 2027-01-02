# アーキテクチャ概要

このエンジンは、曲を順に、隙間なく再生し、どの瞬間にも、どの曲のどの位置が聞こえているかを答える。
何をどの強さで約束するかは、[約束](contract.md)に定める。そのための判断はすべて中核の crate に置き、デコーダー、音声出力、ファイルの読み取りは外から差し込む。

詳細は次の文書を正本とする。

| 文書 | 内容 |
|---|---|
| [約束](contract.md) | 使う側への約束の三つの層、認めている例外、指摘や新しい機能を判断する手順 |
| [時間管理](timeline.md) | テープ、位置の求め方、切断と先取りの競合 |
| [再生の進行](playback.md) | 現在の曲と次の曲、状態、seek、失敗、出力の制御、スレッドと電力 |
| [デコード](media.md) | FFmpeg の使い方、sample の番号、対応形式、形式の追加、ライセンス |

## 構成

```mermaid
flowchart TB
    APP["アプリ"]
    BIND["環境ごとの結合層<br/>drive-player-engine-android など"]
    CLI["crates/cli<br/>確認用のコマンド dpe"]

    subgraph REPO["このリポジトリ"]
        ENGINE["crates/engine<br/>中核。外部 crate に依存しない"]
        FF["crates/ffmpeg<br/>デコードの実装"]
        SYS["crates/ffmpeg-sys<br/>FFmpeg の C の宣言"]
        CPAL["crates/cpal<br/>PC の音声出力の実装"]
        CLI
    end
    LIB["FFmpeg の共有ライブラリ<br/>third-party/ffmpeg でビルド"]

    APP --> BIND --> ENGINE
    BIND --> FF
    CLI --> ENGINE
    CLI --> FF
    CLI --> CPAL
    FF -. "MediaOpener を実装" .-> ENGINE
    CPAL -. "AudioOutput を実装" .-> ENGINE
    FF --> SYS --> LIB
```

依存は中核へ向かう。中核は FFmpeg も OS も知らず、次の口（trait）だけを通して外と話す。

| 口 | 内容 | 実装するもの |
|---|---|---|
| `ByteOrigin` / `ByteSource` | ファイルの中身を、位置を指定して読む。URL、認証、cache は実装側の都合で、エンジンは関知しない | アプリ。ローカルファイル用の `LocalFile` は中核にある |
| `MediaOpener` / `AudioReader` | バイト列を開き、一続きの音声 frame として返す | `crates/ffmpeg` の `FfmpegOpener` |
| `AudioOutput` / `AudioStream` | 自分のペースで音を受け取り、鳴らす。サンプルレートとチャンネル数は出力側が決める | 結合層。PC 用は `crates/cpal` の `CpalOutput` |

複数のデコードライブラリを併用する場合は、内容に応じて開く相手を選ぶ `MediaOpener` を一つ書けばよく、中核は変わらない。

## 公開 API

ホストが使う型は `Engine` である。現在の曲と、それに続く次の曲だけを扱い、再生リスト、shuffle、repeat は持たない。

| 操作 | 内容 |
|---|---|
| `load` | 曲を現在の曲にする。それまでの曲と次の曲は捨てる |
| `set_next` / `clear_next` | 現在の曲に続く曲を決める、または取り消す |
| `play` / `pause` / `stop` / `set_volume` | 再生、一時停止、すべての破棄、音量 |
| `seek` | 現在の曲の中で移動する。失敗した曲は、その位置からもう一度試す |
| `seek_near` | 正確に移動すると途中をすべて読むことになるファイルで、[およその位置へ移動する](media.md#推定で移動する-mp3)。ほかのファイルでは `seek` と同じ |
| `snapshot` | 現在の状態と位置を読む |

すべての操作について、次を約束する。どんなファイル、通信、出力でも成り立つ（[約束の層 1](contract.md#1-エンジンが自分で決めること)）。

- **戻った時点で有効になっている。** `seek` の直後の `snapshot` は移動先の位置を返し、`Ok` を返した `set_next` の曲は必ず次に鳴る。
- **待たない。** バイトの到着、デコード、出力のどれも待たずに戻る。どのスレッドからも、通知を受けている最中からも呼べる。
- **対象を名指しする。** 一つの曲の一回の再生には `PlayingId` が付く。`seek` と `set_next` は対象の `PlayingId` を取り、それがもう現在の曲で
  なければ `NotCurrent` を返して何も変えない。曲が自動で切り替わった瞬間に届いた操作が、別の曲に効くことはない。

起きたことは `Event` として、エンジンのスレッドから起きた順に一つずつ通知する。位置は絶えず変わるため通知せず、知りたいときに
`snapshot` を読む。`Snapshot::advancing` が真の間は位置が実時間で進むので、毎回読み直さなくても表示できる。ただし、`Snapshot::is_estimated` が真の間は、
位置が途中で直されることがあるので、ときどき読み直す。

曲が開けると、その形式、長さ、離れた位置へ移動するときに[読む量](media.md#seek-で読む量)などが `MediaInfo` として分かる。`Event::Opened` で通知し、
その後は `Snapshot::info` からも読める。seek で、読む量が思っていたものと違うと分かったときは、`Snapshot::info` の方が新しい。

## 持たないもの

- 再生リスト、shuffle、repeat、再開位置の記憶
- 音声フォーカス、通知、バックグラウンド動作など、OS とアプリの方針
- ネットワーク接続、認証、cache、先読みの方針（`ByteSource` の実装が持つ）
- タグと画像の読み取り

## 関連文書

- [セットアップと検証](../setup/README.md)
- [TODO](../TODO.md)
- [保留記録](../DEFERRED.md)
- [完了記録](../RESOLVED.md)
