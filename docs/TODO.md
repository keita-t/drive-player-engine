# TODO

この文書は、このプロジェクトの着手中の作業、backlog、未解決の設計論点、追跡すべき懸念を集約する。
実装を見送った項目と将来の追加実装の余地は [保留記録](DEFERRED.md) で管理する。
現在の仕様や完了記録は置かない。編集権限と項目の移動規則は
[文書更新ルール](DOCUMENTATION_UPDATE_RULES.md#パーミッションルール)に従う。
実装単位を完了したときは、ここを整理した後に
[直近実装のレビュー](IMPLEMENTATION_REVIEW.md)を文書更新ルールに従って更新する。

## この文書の構造

- **In Progress**: 現在着手中の具体タスク。
- **Implementation Backlog**: 受け入れ条件が明確で、着手可能な具体タスク。
- **Unresolved Design Concerns**: まだ具体タスクに落ちていないアイデアや設計論点。
- **Points of Concern**: すぐには着手できないが、継続して追跡すべき懸念。

## 更新ルール

- 各項目には必要に応じて、備忘や情報の鮮度を示す `マーク: *要点*`、現在の対応状態を示す
  `Status`、判断や変更の根拠をたどるための `Trace` を記録する。日付を添えてもよい。
- 具体タスクに着手したら **In Progress** に移す。調査や判断によって具体化したタスクは、
  着手状況に応じて **Implementation Backlog** または **In Progress** に移す。
- 前提条件が整うまで追跡すべき懸念や未検証事項は **Points of Concern** に置き、確認できた範囲と残る確認事項を更新する。
- 実装を見送った項目は [保留記録](DEFERRED.md) へ移す。解決した項目は正本文書を同期して削除し、
  再利用価値のある結論を [完了記録](RESOLVED.md) へ移す。
- 定期的な開発サイクルにおける追加、更新、移動、完了項目の削除は通常作業として行ってよい。
  詳細な運用は [TODO の更新](DOCUMENTATION_UPDATE_RULES.md#todo-の更新) に従う。

以下の項目は記述例であり、内容に応じて自然な文章や箇条書きで記述できる。

## In Progress

<!--
### 着手中のタスク名

現在進めている変更の目的と期待する結果を記述する。

Acceptance:

- [x] 確認済みの受け入れ条件
- [ ] 残る実装・検証・文書更新

現在の進捗、残作業、作業を進めるために必要な判断を記述する。

Status: 実装中 / 検証中 / レビュー対応中（YYYY-MM-DD）
Related: [正本文書](architecture/README.md)
Trace: `issue-or-change-id`
-->

現在、着手中の項目はない。

## Implementation Backlog

<!--
### 成果が分かる項目名

解決する問題と期待する結果を記述する。
詳細な実装計画がある場合は、計画へのリンクを添える。

Acceptance:

- [ ] 完了を外部から確認できる条件
- [ ] 必要なテストと文書更新

Constraints:

- 守るべき制約、非目的、依存関係

Related: [正本文書](architecture/README.md)
Status: 未着手
Trace: `issue-or-change-id`
-->

### 動画を再生する

DrivePlayer は音楽と動画を扱うが、エンジンは音声だけを再生する。動画ファイルの映像を、音声に合わせて表示できるようにする。

Acceptance:

- [ ] MP4（H.264 + AAC）を再生し、各画像を、対応する音が聞こえる時刻に出力へ渡す
- [ ] 一時停止中の seek で、移動先の画像を表示する
- [ ] 音声のない動画と、音声より長い映像を、終わりまで再生する
- [ ] 画像の時刻が音とそろうことを、仮想の時間のテストで固定する

Constraints:

- 時計は[テープ](architecture/timeline.md)のままにする。音のない区間は無音をテープに書けば、映像も同じ時計で進められる。
- Android では、電力のために端末の decoder（MediaCodec）と Surface への直接出力を前提とする。
- 映像のギャップレス再生は求めない。

Status: 未着手

### 再生速度を変える

音の高さを保って、0.5〜2 倍程度で再生できるようにする。テープの 1 frame が表す曲の長さを、区間ごとに持たせる必要がある。

Acceptance:

- [ ] 再生中に速度を変えても、位置が連続し、実際に聞こえている場所と一致する
- [ ] 速度の違いによらず、曲の継ぎ目に隙間ができない

Constraints:

- 速度が 1 のときは、音に手を加えない。

Status: 未着手

### CBR の MP3 で、途中を読まずに離れた位置へ移動する

MP3 の seek は、移動先までのバイトをすべて読んで位置を数える（[デコード](architecture/media.md#seek)）。遠隔の長いファイルでは、初めて先の方へ
移動するときに待ち時間が長い。5 分、128 kbps の MP3 で 80% の位置へ移動すると、3.8 MB を 58 回に分けて読む。1 時間なら約 46 MB になる。
bit rate が一定（CBR）なら、移動先のバイトの位置を計算できる。

Acceptance:

- [ ] CBR の MP3 で、途中を読まずに、先頭から数えた場合と同じ frame へ移動する
- [ ] CBR に見えて途中で bit rate が変わるファイルでも、誤った位置を返さない。計算と合わなければ、今のように数える
- [ ] 読み取りの量と回数を、テストで固定する

Constraints:

- 位置の正確さを落とさない。VBR は[別の論点](#索引のない遠隔のファイルで速さと正確さのどちらを優先するか)とする。

Status: 未着手（2027-01-01）
Related: [seek](architecture/media.md#seek)
Trace: [PR #3](https://github.com/keita-t/drive-player-engine-core/pull/3)

## Unresolved Design Concerns

<!--
### 判断する論点

アイデアや問題提起、現在の構造、既知の事実、選択肢、判断基準を記述する。
判断後に具体タスクへ落とし込むための条件も記述する。

Status: 調査中 / 判断待ち / 前提待ち
Decision needed: 決定に必要な情報または権限
Related: [正本文書](architecture/README.md)
Trace: `issue-or-change-id`
-->

### 索引のない遠隔のファイルで、速さと正確さのどちらを優先するか

VBR の MP3、MP2、ADTS、単体の AC-3 / E-AC-3 / AMR と、索引のない Matroska は、移動先までを読まなければ正確な位置が分からない。今は
[正確さを選んでいる](RESOLVED.md)ため、遠隔のファイルでは、初めて先の方へ移動するときに転送を待つ。一度読んだ範囲への移動は速い。

選択肢:

- 今のまま数える。位置は正確で、待ち時間は移動先までの大きさに比例する。
- VBR の MP3 では、Xing の TOC から推定した場所へすぐ移る。位置は最大で曲の長さの約 1/256（5 分の曲で約 1.2 秒）ずれる。推定であることを
  `Snapshot` から判別できるようにする必要がある。
- エンジンは変えず、`ByteSource` の実装が先読みと読んだ範囲の保存をする。どの形式にも効くが、初回の転送量は減らない。エンジンは 64 KB ずつ順に
  読むため、読み取りのたびに要求を送る実装では、往復の遅延も回数分かかる。

Status: 判断待ち（2027-01-01）
Decision needed: DrivePlayer での実際の待ち時間と、位置のずれをどこまで許せるか
Related: [seek](architecture/media.md#seek)
Trace: [PR #3](https://github.com/keita-t/drive-player-engine-core/pull/3)

## Points of Concern

<!--
### 追跡すべき懸念

懸念の内容、現在の影響、確認済みの範囲、着手できない理由を記述する。
必要な環境が整ったときや次の全体検証で確認すべき事項を具体的に残す。

確認事項:

- [ ] 未確認の環境、条件、振る舞い
- [ ] 懸念を解消したと判断できる検証結果

マーク: *環境待ち（YYYY-MM-DD）*
Status: 追跡中
Related: [正本文書](architecture/README.md)
Trace: `issue-or-change-id`
-->

### 音が途切れる間の位置の表示を、実機で確かめていない

バイトが足りずに音が途切れる間は、位置が遅れ、止まって見えることがある（[どこまで正確か](architecture/timeline.md#どこまで正確か)）。仮想の
環境では、ずれが上限を超えず、音が戻れば位置も戻ることを確かめている。実際の通信で、表示として不自然でないかは分からない。

確認事項:

- [ ] 通信が遅く音が途切れる間の、位置の表示が不自然でない。音が戻れば、位置が音とそろう

マーク: *DrivePlayer への組み込み後に確認（2027-01-01）*
Status: 追跡中
Related: [再生の進行](architecture/playback.md#状態)
Trace: [PR #1](https://github.com/keita-t/drive-player-engine-core/pull/1)

### すぐ壊れる出力を、上限なく開き直す

動いている出力が壊れると、エンジンはすぐに開き直す。開けて動き始めるのに、鳴らす前に毎回壊れる出力があると、開き直しが間を置かずに続き、
CPU と電力を使い続ける。開けない出力や、一度も動き始めない出力は `Failed` になるので、この問題は起きない。

確認事項:

- [ ] 端末や OS の実際の故障で、この繰り返しが起きるか
- [ ] 起きる場合に、音が聞こえないまま続けて壊れた回数で `Failed` にするか、間隔を空けて試すか

Status: 追跡中（2027-01-01）
Related: [失敗](architecture/playback.md#失敗)

### 現在の曲のバイトを待っている間の seek は、その待ちが終わるまで効かない

録音係は、現在の曲の `ByteSource::read_at` の中で待つ。その間に現在の曲を seek すると、位置はすぐに変わるが、音は今の読み取りが返るまで
出ない。`cancel` は以後の読み取りもすべて失敗させる約束なので、待ちを終わらせるには曲を開き直す必要がある。seek のたびに開き直すと、
接続し直す時間と通信が毎回かかる。

今は `ByteSource` の実装が、待つ時間に上限を設ける前提にしている。

確認事項:

- [ ] DrivePlayer の実際の通信で、読み取り待ちの最中の seek にどれだけ待つか
- [ ] 待ちが問題になる場合に、`cancel` とは別の「今の読み取りだけを終わらせる」操作を `ByteSource` に加えるか

Status: 追跡中（2027-01-01）
Related: [seek](architecture/playback.md#seek)

### 作る道具がなく、実物で確かめていない形式がある

fixture は FFmpeg と、FFmpeg から使えるエンコーダーで作っている。CAF の AAC と Opus は FFmpeg が書けないため、仕様に沿って
`fixtures/generate.py` が書く。次のものは FFmpeg の対応に依存しており、frame の数と位置が元と一致するかを確かめていない。

確認事項:

- [ ] HE-AAC v1 / v2 と xHE-AAC で、長さ、継ぎ目、seek の先が正しい
- [ ] iTunes または `afconvert` で作った M4A、CAF、AIFC で、継ぎ目に隙間がない
- [ ] MP1、DTS-HD、Dolby Atmos を含む E-AC-3 と TrueHD が鳴り、seek の先が正しい
- [ ] Android の端末で録音した 3GP が鳴る

マーク: *実物のファイルの入手待ち（2027-01-01）*
Status: 追跡中
Related: [対応形式](architecture/media.md#対応形式)
