# AI エージェントのセットアップ

[開発コンテナ](README.md#開発コンテナ)で Claude Code や Codex を使うときの、設定の保存先、ローカル PC からの移行、バックアップと復元をまとめる。

| したいこと | 方法 |
|---|---|
| コンテナを作り直す | 何も要らない。設定はボリュームに残る |
| ローカル PC の設定とメモリーをコンテナでも使う | [`migrate`](#ローカル-pc-から移す) |
| ボリュームを消す前や、別の PC へ移る前に控えを取る | [`backup` と `restore`](#バックアップと復元) |

## 設定の永続化

Docker の名前付きボリュームに、エージェントの設定、メモリー、会話の履歴などを保存する。コンテナを作り直してもデータは残る。
ボリュームはリポジトリを置いた場所ごとに分かれ、ローカル PC の設定からは独立している。使わないエージェントのボリュームは空のままである。

| ボリューム名の接頭辞 | コンテナ内の保存先 | 保存するもの |
|---|---|---|
| `drive-player-engine-claude-` | `/home/vscode/.claude` | Claude Code のログイン、設定、メモリー、会話の履歴 |
| `drive-player-engine-codex-` | `/home/vscode/.codex` | Codex の設定、メモリー、会話の履歴、ファイルに保存したログイン |
| `drive-player-engine-agent-skills-` | `/home/vscode/.agents/skills` | ユーザー単位のスキル |

`CLAUDE_CONFIG_DIR` と `CODEX_HOME` は、それぞれの保存先を指している。Claude Code のアカウント情報などを持つ `.claude.json` も、その中に保存される。
イメージでは、各保存先をコンテナの利用者 `vscode` だけがアクセスできる権限 `0700` のディレクトリとして作る。

ボリュームを削除すると、その中のデータも失われる。GitHub CLI のログイン（`~/.config/gh`）はどのボリュームにも入らないので、エージェントに
Pull Request を作らせる場合は、コンテナを作り直すたびに `gh auth login` を実行する。

## 設定を移すスクリプト

[`scripts/agent_settings.py`](../../scripts/agent_settings.py) が、ローカル PC とコンテナの間で設定を移す。**コンテナの中ではなく、
ローカル PC の端末で、リポジトリのディレクトリから実行する。** Python 3.9 以降と、`docker` コマンドが要る。Windows のパスには対応していない。

- **先に、コンテナを開いている VS Code のウィンドウを閉じる。** エージェントが動いている間は、データベースの写しが壊れたり、写した設定が書き戻されたりする。
  動いていれば、スクリプトは何もせずに止まる。ウィンドウを閉じるとコンテナも止まるが、スクリプトが必要な間だけ起動する。
- **コンテナは自動で見つかる。** このリポジトリを VS Code で開いたときのコンテナを使う。見つからないか、一つに決まらないときは `--container ID` で指定する。
- **上書きする前に控えを取る。** `restore` と `migrate` は、コンテナにそれまであった内容を `before-restore-` か `before-migrate-` で始まるファイルに残す。
  そのファイルを `restore` に渡せば、元に戻せる。
- **片方だけを扱える。** `restore` と `migrate` は、`--only claude` か `--only codex` を付けると、もう一方に触れない。

控えとバックアップは、ローカル PC の `~/.local/share/drive-player-engine/agent-settings/` に、自分だけが読めるファイルとして置かれる。**ログイン情報と会話を
含む**ので、ほかの人に渡したり、Git の管理下に置いたりしない。自動では消えないため、要らなくなったら削除する。

## ローカル PC から移す

ローカル PC で使っている設定とメモリーを、コンテナへ写す。ローカル PC の側は変わらない。

```bash
scripts/agent_settings.py migrate
```

終わったら VS Code でコンテナを開き、Claude Code と Codex にログインする。続けて、スクリプトが最後に表示した依頼文をどちらかのエージェントに渡す。
エージェントは[依頼テンプレート](../../prompts/agent-settings.md)に従い、コンテナにないコマンドやパスなど、機械的に決められないものを直す。

### 写すもの

| 対象 | 扱い |
|---|---|
| Claude Code の `settings.json`、`CLAUDE.md`、`keybindings.json`、`statusline*`、`rules/`、`skills/`、`agents/`、`commands/`、`workflows/`、`output-styles/`、`themes/`、`hooks/`、`agent-memory/` | 写す |
| Codex の `config.toml`、`*.config.toml`、`AGENTS.md`、`AGENTS.override.md`、`hooks.json`、`rules/`、`agents/` と、`~/.agents/skills/` | 写す。`config.toml` に登録されたプロジェクトは、このリポジトリだけを残す |
| このリポジトリについての Claude Code のメモリー | 写す。メモリーのディレクトリの名前は、コンテナでのリポジトリのパスに合わせる |
| Codex のメモリー（`memories/`、`memories_v2/`） | まとめだけを写す。会話ごとの記録（`raw_memories.md`、`rollout_summaries/`）は、元の会話がない環境では Codex が消すので写さない |
| ログイン | 写さない。コンテナでログインする |
| Claude Code の MCP サーバー | 写さない。アカウント情報と同じ `.claude.json` にある。名前を表示するので、コンテナで `claude mcp add` を使って登録する |
| Claude Code のプラグイン | 写さない。コンテナで `/plugin` から入れる |
| 会話の履歴、キャッシュ | 写さない |

- 保存先は `CLAUDE_CONFIG_DIR` と `CODEX_HOME` に従い、なければ `~/.claude` と `~/.codex` を使う。シンボリックリンクは、リンク先の中身を写す。
- 設定に書かれた、設定ディレクトリ、スキル、このリポジトリのパスは、コンテナのものに置き換える。メモリーの文章は変えない。ほかにローカル PC のホームを指す
  箇所があれば、ファイルと行を表示する。
- 同じ名前の設定は上書きし、コンテナにだけある設定は残す。
- **コンテナにメモリーがすでにあれば、それを残す。** ローカル PC のもので置き換えるには `--replace-memory` を付ける。二つのメモリーを混ぜることはしない。
- Claude Code のメモリーは、リポジトリのパスに基づく名前で保存されている。リポジトリを移動したなどの理由で見つからなければ、
  `--claude-memory ~/.claude/projects/<名前>/memory` のように指定する。

各ファイルの役割は、[Claude Code のディレクトリ](https://code.claude.com/docs/en/claude-directory)と
[Codex の設定と状態](https://learn.chatgpt.com/docs/config-file/config-advanced#config-and-state-locations)を参照する。

## バックアップと復元

コンテナにある Claude Code と Codex のデータを、ログインや会話の履歴も含めてすべて一つのファイルに取り、元どおりに戻す。除くのは Codex の一時ファイルだけである。

```bash
scripts/agent_settings.py backup                 # 日時の付いた名前で保存する
scripts/agent_settings.py restore                # 最後に backup で取ったものを戻す

scripts/agent_settings.py backup ~/agents.tar.gz      # 場所を指定する
scripts/agent_settings.py restore ~/agents.tar.gz
```

- **復元は置き換えである。** バックアップにあるディレクトリの中身は、バックアップの時点の状態になり、その後に増えたファイルは消える。バックアップの時点で
  空だったディレクトリには触れない。
- **ボリュームのあるコンテナにだけ復元する。** ボリュームのない古いコンテナからは、`backup` を取ってからコンテナを作り直し、`restore` で戻す。
- 読めないファイルや、このスクリプトが作ったものでないファイルを渡すと、何も変えずに止まる。
- 復元したログインが期限切れになっていれば、ログインし直す。

別の PC へ移るときは、ファイルをその PC へ運び、リポジトリを VS Code で一度コンテナとして開いてから `restore` を実行する。
