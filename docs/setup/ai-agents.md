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
ボリュームを削除すると、その中のデータも失われる。GitHub CLI のログイン（`~/.config/gh`）はどのボリュームにも入らないので、エージェントに
Pull Request を作らせる場合は、作り直すたびに `gh auth login` を実行する。

Claude Code と Codex の両方の既存データを引き継ぐ場合は、どちらも退避してからコンテナを作り直す。

## Claude Code の設定を移す

設定のある場所に応じて、次のどちらか、または両方を行う。両方を行う場合は、既存のコンテナからの引き継ぎを先に済ませる。

### 既存のコンテナから引き継ぐ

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

### ローカル PC から移す

ローカル PC の設定は、通常 `~/.claude`（`CLAUDE_CONFIG_DIR` を指定していればそのディレクトリ）にある。コンテナからは見えないため、Docker CLI で
コンテナを操作できるローカル PC の端末からコピーする。コマンドは Bash で実行する。

| 対象 | 扱い |
|---|---|
| `settings.json`、`CLAUDE.md`、`keybindings.json`、`rules/`、`skills/`、`agents/`、`commands/`、`workflows/`、`output-styles/`、`themes/`、`hooks/`、`agent-memory/` | 手順 2 でコピーする |
| このリポジトリのメモリー（`projects/<プロジェクト>/memory/`） | 手順 3 でコピーする。コンテナではフォルダ名が変わる |
| `.credentials.json`（ログイン） | コピーせず、コンテナ側でログインする |
| `.claude.json`（アカウント情報、プロジェクトの信頼、個人用の MCP サーバー） | コピーしない。必要な MCP サーバーは、コンテナで `claude mcp add` を使って登録し直す |
| `plugins/`（プラグイン） | コピーせず、コンテナの Claude Code で `/plugin` から入れ直す |
| 会話の履歴、キャッシュなど | コピーしない |

各ファイルの役割は [Claude Code のディレクトリ](https://code.claude.com/docs/en/claude-directory)を参照する。

**1. コンテナを確認する。** ボリュームを付けてコンテナを作り直し、コンテナにある Claude Code のセッションを終了しておく。コンテナの ID とボリュームを確認する。

```bash
docker ps --format 'table {{.ID}}\t{{.Names}}'
container='コンテナの ID'
docker inspect --format '{{range .Mounts}}{{println .Type .Name .Destination}}{{end}}' "$container"
```

`/home/vscode/.claude` が `volume` になっていることを確かめる。なっていなければ、コピーしても次に作り直したときに失われる。
以降の手順は同じ端末で続ける。別の端末では変数 `container` が空になり、`No such container` などのエラーになる。

**2. 設定をコピーする。** 同じ名前のファイルは上書きされる。コンテナ側の `settings.json` は、先に `settings.json.bak` へ控える。

```bash
docker exec -u vscode "$container" sh -c \
    'cd "$CLAUDE_CONFIG_DIR" && if [ -f settings.json ]; then cp -a settings.json settings.json.bak; fi'

claude_src="${CLAUDE_CONFIG_DIR:-$HOME/.claude}"
(
    set -euo pipefail
    cd "$claude_src"
    files=()
    for item in settings.json CLAUDE.md keybindings.json rules skills agents commands workflows output-styles themes hooks \
        agent-memory; do
        if [[ -e "$item" ]]; then
            files+=("$item")
        fi
    done
    if ((${#files[@]})); then
        tar --exclude='skills/synced' --exclude='skills/.trash' -chf - "${files[@]}" |
            docker exec -i -u vscode "$container" sh -c \
                'umask 077; tar --no-same-owner --no-same-permissions -xf - -C "$CLAUDE_CONFIG_DIR"'
    fi
)
```

シンボリックリンクは、リンク先の中身をコピーする。`skills/synced/` はアカウントから自動で同期されるため除く。

**3. メモリーをコピーする。** メモリーは、リポジトリのパスの記号を `-` に置き換えた名前のフォルダに、リポジトリごとに保存される。ローカル PC での名前を確かめる。

```bash
ls -d "$claude_src"/projects/*/memory
```

このリポジトリのものを `memory_src` に指定し、コンテナでの名前のフォルダへコピーする。コンテナでは、リポジトリは `/workspaces/drive-player-engine` にある。
リポジトリを別の名前のフォルダに置いている場合は、`-workspaces-` に続く名前を読み替える。

```bash
memory_src='上で確かめたフォルダ'
tar -C "$memory_src" -cf - . | docker exec -i -u vscode "$container" sh -c \
    'umask 077
    memory="$CLAUDE_CONFIG_DIR/projects/-workspaces-drive-player-engine/memory"
    mkdir -p "$memory" && tar --no-same-owner --no-same-permissions --no-overwrite-dir -xf - -C "$memory"'
```

目次の `MEMORY.md` も上書きされる。コンテナにもメモリーがある場合は、どちらを引き継ぐか選んでからコピーする。

**4. コンテナの環境に合わせる。** コピーした設定に、ローカル PC のパスが残っていないかを調べる。何も表示されなければ、残っていない。

```bash
docker exec -u vscode "$container" sh -c \
    'cd "$CLAUDE_CONFIG_DIR" && grep -rnF "$1/" settings.json CLAUDE.md rules skills agents commands workflows hooks \
        projects/*/memory 2>/dev/null' sh "$HOME"
```

`settings.json` のフックは、スクリプトを絶対パスで指定していることが多く、そのままではセッションのたびに失敗する。Claude Code の設定ディレクトリを指すパスは、
次のコマンドでまとめて書き換える。

```bash
docker exec -u vscode "$container" sh -c \
    'sed -i "s#$1/#$CLAUDE_CONFIG_DIR/#g" "$CLAUDE_CONFIG_DIR/settings.json"' sh "$claude_src"
```

ほかの場所を指すパスや、コンテナにないコマンドは、コンテナで使えるものに直す。

**5. 確かめる。** コンテナの端末で、保存先の権限とコピーされたファイルを確認する。

```bash
stat -c '%a %U %n' "$CLAUDE_CONFIG_DIR"
ls -A "$CLAUDE_CONFIG_DIR" "$CLAUDE_CONFIG_DIR/projects/-workspaces-drive-player-engine/memory"
```

Claude Code にログインして新しいセッションを始め、`/hooks` と `/memory` で、フックとメモリーが読み込まれていることを確かめる。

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

`/home/vscode/.codex` と `/home/vscode/.agents/skills` の両方が `volume` になっていることを確かめる。手順 3 も、変数 `container` を設定した同じ端末で続ける。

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
