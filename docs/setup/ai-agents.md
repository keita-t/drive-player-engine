# AI エージェントのセットアップ

[開発コンテナ](README.md#開発コンテナ)で Claude Code や Codex を使用する場合のセットアップと設定の移行手順をまとめる。

## 設定の永続化

Docker の名前付きボリュームにエージェントの設定、メモリー、会話の履歴などを保存する。コンテナを作り直してもデータは残る。
ボリュームはリポジトリを置いた場所ごとに分け、ホストのエージェント設定から独立している。使わないエージェントのボリュームは空のままである。

| ボリューム名の接頭辞 | コンテナ内の保存先 | 保存するもの |
|---|---|---|
| `drive-player-engine-claude-` | `/home/vscode/.claude` | Claude Code のログイン、設定、メモリー、会話の履歴 |
| `drive-player-engine-codex-` | `/home/vscode/.codex` | Codex の設定、メモリー、会話の履歴、ファイルに保存したログイン |
| `drive-player-engine-agent-skills-` | `/home/vscode/.agents/skills` | ユーザー単位のスキル |

`CLAUDE_CONFIG_DIR` と `CODEX_HOME` はそれぞれのボリュームの保存先を指定している。Claude Code のアカウント情報などを持つ `.claude.json` もその中に保存される。
イメージでは、各保存先をコンテナの利用者 `vscode` だけがアクセスできる権限 `0700` のディレクトリとして作る。
ボリュームを削除すると、その中のデータも失われる。

Claude Code と Codex の両方の既存データを引き継ぐ場合は、どちらも退避してからコンテナを作り直す。

## Claude Code の設定を移す

既存のコンテナに Claude Code の設定がある場合は、作り直しても残る `~/build` を経由して移す。コンテナにある Claude Code のセッションを終了しておく。

作り直す前に、コンテナの端末で次を実行する。

```bash
umask 077
mkdir -m 700 ~/build/claude-home
cp -a ~/.claude/. ~/build/claude-home/
if [ -f ~/.claude.json ]; then
    cp -a ~/.claude.json ~/build/claude-home/
fi
```

VS Code のコマンドパレットから「Dev Containers: Rebuild Container」を実行する。作り直した後、Claude Code を開く前に、コンテナの端末で次を実行する。

```bash
cp -a ~/build/claude-home/. ~/.claude/ && rm -r ~/build/claude-home
```

退避先にはログイン情報も含まれるので、移し終えたら削除する。

## Codex の設定を移す

Codex CLI と VS Code の Codex 拡張をコンテナ内で使う場合の手順である。ローカル PC の設定は、通常 `~/.codex`（`CODEX_HOME` を指定していればそのディレクトリ）にある。
Codex のメモリーは版によって `memories/` または `memories_v2/` に保存され、ユーザーのスキルは `~/.agents/skills/` に置く。
詳細は [Codex の設定と状態](https://learn.chatgpt.com/docs/config-file/config-advanced#config-and-state-locations)、[メモリー](https://developers.openai.com/codex/memories) と
[スキル](https://developers.openai.com/codex/skills) を参照する。

**1. コンテナにすでにあるデータを退避する。** 新しくボリュームを付けてコンテナを作り直すと、以前のコンテナの書き込み層は失われる。
既存の Codex セッションを終了してから、Docker CLI でコンテナを操作するローカル PC の端末（Bash）で、現在のコンテナの ID を確認し、必要なデータを
ホームディレクトリに退避する。

```bash
docker ps -a --format 'table {{.ID}}\t{{.Names}}'
old_container='現在のコンテナの ID'
codex_backup=$(mktemp -d "$HOME/codex-container-backup.XXXXXX")
docker cp "$old_container:/home/vscode/.codex" "$codex_backup/codex"
# コンテナにユーザーのスキルがある場合
docker cp "$old_container:/home/vscode/.agents/skills" "$codex_backup/skills"
```

退避先には認証情報や会話も含まれることがあるので、Git の管理下に置かず、自分以外が読めない場所で管理する。

**2. コンテナを作り直す。** VS Code のコマンドパレットから「Dev Containers: Rebuild Container」を実行する。
作り直した後、ローカル PC で新しいコンテナの ID とボリュームを確認する。

```bash
docker ps --format 'table {{.ID}}\t{{.Names}}'
container='新しいコンテナの ID'
docker inspect --format '{{range .Mounts}}{{println .Type .Name .Destination}}{{end}}' "$container"
```

`/home/vscode/.codex` と `/home/vscode/.agents/skills` の両方が `volume` になっていることを確かめる。

**3. ローカル PC から設定とメモリーをコピーする。** コピー元とコピー先で Codex の使用を終えておく。既存のデータのあるボリュームへコピーするときは、この手順で上書きする
ファイルを事前に手順 1 と同じ方法で退避する。コピー先に以前の `memories/` や `memories_v2/` があり、コピー元のメモリーに置き換える場合は、それらを別の場所に
移してから実行する。退避した旧コンテナから引き継ぐ場合は、`codex_src` に `$codex_backup/codex` を指定できる。

ローカル PC の Bash で、次を実行する。存在する設定とメモリーディレクトリを、コンテナの利用者 `vscode` の権限で展開する。

```bash
codex_src="${CODEX_HOME:-$HOME/.codex}"
(
    set -euo pipefail
    cd "$codex_src"
    shopt -s nullglob
    files=()
    for item in config.toml *.config.toml AGENTS.md AGENTS.override.md hooks.json rules agents memories memories_v2; do
        if [[ -e "$item" || -L "$item" ]]; then
            files+=("$item")
        fi
    done
    if ((${#files[@]})); then
        tar -cf - "${files[@]}" | docker exec -i -u vscode "$container" sh -c \
            'umask 077; tar --no-same-owner --no-same-permissions -xf - -C "$CODEX_HOME"'
    fi
)

# ユーザーのスキルがある場合
tar -C "$HOME/.agents/skills" -cf - . | docker exec -i -u vscode "$container" sh -c \
    'umask 077; tar --no-same-owner --no-same-permissions --no-overwrite-dir -xf - -C "$HOME/.agents/skills"'
```

手順 3 は、ローカル PC の設定と生成済みメモリーを移すものである。両方の環境にメモリーがある場合は、どちらを引き継ぐか選んでからコピーする。
会話の履歴やデータベースを含む既存状態は手順 1 の退避先で保管できる。`auth.json` はコピーせず、コンテナ側でログインし直す。

**4. コンテナの環境に合わせる。** `config.toml`、プロファイル、フック、MCP サーバー、スキルなどを見直し、ローカル PC の絶対パスやコマンドをコンテナで使えるものに
直す。たとえば、信頼するプロジェクトのパスは `/workspaces/drive-player-engine` になる。設定から参照する独自ファイルや外部ツールも必要に応じて移す。
プロジェクト内の `AGENTS.md`、`.codex/`、`.agents/skills/` は作業ツリーにある。

メモリーを使用する場合は、`$CODEX_HOME/config.toml` の既存の `[features]` に `memories = true` があることを確認する。
Codex 拡張のログイン画面からログインし直す。CLI を導入して使う場合は `codex login` でもよい。
OS の認証ストアを使う設定の場合、必要に応じて認証方式を見直す。`cli_auth_credentials_store = "file"` では、ログイン情報がボリューム内の `auth.json` に残る
（[認証](https://developers.openai.com/codex/auth)）。

最後に、コンテナの端末で保存先と権限を確認し、Codex の新しい会話を始める。

```bash
printf '%s\n' "$CODEX_HOME"
stat -c '%a %U %n' "$CODEX_HOME" "$HOME/.agents/skills"
```
