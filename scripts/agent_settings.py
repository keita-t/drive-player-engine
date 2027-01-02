#!/usr/bin/env python3
"""Moves what Claude Code and Codex keep about their user in and out of the development container.

    scripts/agent_settings.py backup [FILE]     what they keep in the container, into an archive on this machine
    scripts/agent_settings.py restore [FILE]    an archive back into the container: the last backup, if no FILE is given
    scripts/agent_settings.py migrate           the settings and the memory they have on this machine, into the container

Runs outside the container, where the docker command is, and needs nothing but Python 3.9 or later. It finds the container
that VS Code made for this repository, and starts it for the time it takes if it is stopped. docs/setup/ai-agents.md says
what is moved.
"""

import argparse
import gzip
import io
import json
import os
import pathlib
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import time
import zlib
from typing import NamedTuple

REPOSITORY = pathlib.Path(__file__).resolve().parent.parent
BACKUPS = pathlib.Path.home() / ".local/share/drive-player-engine/agent-settings"

# The container, as .devcontainer/devcontainer.json describes it. The directories are volumes, and named from the home.
USER, HOME = "vscode", "/home/vscode"
WORKSPACE = f"/workspaces/{REPOSITORY.name}"
DIRECTORIES = {"claude": [".claude"], "codex": [".codex", ".agents/skills"]}

# Where the same is on this machine.
CLAUDE = pathlib.Path(os.environ.get("CLAUDE_CONFIG_DIR") or pathlib.Path.home() / ".claude").absolute()
CODEX = pathlib.Path(os.environ.get("CODEX_HOME") or pathlib.Path.home() / ".codex").absolute()
SKILLS = pathlib.Path.home() / ".agents/skills"

# What a person has set up. A list of what to take, since what these directories hold besides is logins, conversations and
# caches, and more of it with every version.
CLAUDE_SETTINGS = ["settings.json", "CLAUDE.md", "keybindings.json", "statusline*", "rules", "skills", "agents", "commands",
                   "workflows", "output-styles", "themes", "hooks", "agent-memory"]
CODEX_SETTINGS = ["config.toml", "*.config.toml", "AGENTS.md", "AGENTS.override.md", "hooks.json", "rules", "agents"]
CODEX_MEMORIES = ["memories", "memories_v2"]
# Claude Code fetches the first from the account by itself, and has thrown the second away.
LEFT_OUT = {".claude/skills/synced", ".claude/skills/.trash"}
# What Codex writes anew from the conversations it has a record of, and where it notes the last state. Without the record it
# would delete them, and then take what the memory says on their ground for something to forget.
LEFT_OUT |= {f".codex/{memories}/{name}" for memories in CODEX_MEMORIES
             for name in ("rollout_summaries", "raw_memories.md", "phase2_workspace_diff.md", ".git", ".codex-baseline")}

# Packs what there is. Without CLAUDE_CONFIG_DIR, as in a container from before the volumes, Claude Code keeps .claude.json
# beside its directory; it goes to where it is looked for now. What Codex keeps for the moment is most of its size, and
# left out.
PACK = r"""
for directory in .claude .codex .agents/skills; do
    if [ -n "$(ls -A "$directory" 2>/dev/null)" ]; then set -- "$@" "$directory"; fi
done
if [ -f .claude.json ] && [ ! -e .claude/.claude.json ]; then set -- "$@" .claude.json; fi
[ $# -gt 0 ] || exit 3
exec tar --transform 's#^\.claude\.json$#.claude/.claude.json#' \
    --exclude=.codex/.tmp --exclude=.codex/tmp -I 'gzip -1' -cf - "$@"
"""
NOTHING_TO_PACK = 3


def fail(message):
    sys.exit(f"{pathlib.Path(sys.argv[0]).name}: {message}")


def docker(*arguments):
    """What a docker command prints."""
    result = subprocess.run(["docker", *arguments], stdin=subprocess.DEVNULL, stdout=subprocess.PIPE)
    if result.returncode:
        fail(f"docker {arguments[0]} failed")
    return result.stdout.decode()


class Container:
    """The development container, running for as long as this is entered."""

    def __init__(self, name):
        if not shutil.which("docker"):
            fail("there is no docker command here. This runs on the machine outside, and not in the container")
        found = json.loads(docker("inspect", name)) if name else self.of_this_repository()
        # One that VS Code left behind is stopped.
        found = [each for each in found if each["State"]["Running"]] or found
        if len(found) != 1:
            listed = "".join(f"\n  {each['Id'][:12]}" for each in found)
            fail(f"there {'are several containers' if found else 'is no container'} for {REPOSITORY}. Open it in VS Code "
                 f"(Dev Containers: Reopen in Container), or give a container with --container{listed}")
        self.id = found[0]["Id"][:12]
        self.was_running = found[0]["State"]["Running"]
        self.volumes = {mount["Destination"] for mount in found[0]["Mounts"] if mount["Type"] == "volume"}

    @staticmethod
    def of_this_repository():
        label = "devcontainer.local_folder"
        every = docker("ps", "--all", "--quiet", "--filter", f"label={label}").split()
        every = json.loads(docker("inspect", *every)) if every else []
        return [each for each in every if pathlib.Path(each["Config"]["Labels"][label]).resolve() == REPOSITORY]

    def __enter__(self):
        if not self.was_running:
            docker("start", self.id)
        return self

    def __exit__(self, *_):
        if not self.was_running:
            docker("stop", self.id)

    def run(self, *command, stdin=subprocess.DEVNULL, stdout=None):
        """Runs a command in the home directory, and gives its exit status."""
        where = ["--interactive", "--user", USER, "--workdir", HOME, self.id]
        return subprocess.run(["docker", "exec", *where, *command], stdin=stdin, stdout=stdout).returncode

    def do(self, *command, stdin=subprocess.DEVNULL):
        if status := self.run(*command, stdin=stdin):
            fail(f"{command[0]} failed in the container {self.id} with status {status}")

    def holds(self, *command):
        """The answer of a command that says no with the status 1."""
        status = self.run(*command, stdout=subprocess.DEVNULL)
        if status not in (0, 1):
            fail(f"{command[0]} failed in the container {self.id} with status {status}")
        return status == 0

    def expect_rest(self):
        """Running agents write to their databases, of which a copy would come apart, and would undo what is put there."""
        if self.holds("pgrep", "--exact", "claude|codex"):
            fail("Claude Code or Codex is running in the container. Close its VS Code window, or end them, and try again")

    def expect_volumes(self, directories):
        if missing := [name for name in directories if f"{HOME}/{name}" not in self.volumes]:
            fail(f"{', '.join(missing)} would be lost with the container, which has no volume there. Rebuild it first "
                 "(Dev Containers: Rebuild Container)")


def new_archive(kind):
    while True:
        path = BACKUPS / f"{kind}-{time.strftime('%Y%m%d-%H%M%S')}.tar.gz"
        if not path.exists():
            return path
        time.sleep(0.1)


def save(container, path):
    """Writes what the container holds into an archive, and says whether there was anything.

    It has the logins in it, so nobody else may read it. Until it is complete it has another name.
    """
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    partial = path.with_name(f"{path.name}.partial")
    try:
        with open(partial, "wb", opener=lambda name, flags: os.open(name, flags, 0o600)) as archive:
            status = container.run("sh", "-c", PACK, stdout=archive)
        if status == NOTHING_TO_PACK:
            return False
        if status:
            fail(f"the container's files could not be read (status {status})")
        partial.rename(path)
        return True
    finally:
        partial.unlink(missing_ok=True)


def save_before(container, kind):
    path = new_archive(f"before-{kind}")
    if save(container, path):
        print(f"What the container had so far is in {path}")


def directories_in(path):
    """The directories an archive holds, after reading all of it: what it replaces is deleted before it is unpacked."""
    known = [name for names in DIRECTORIES.values() for name in names]
    found = set()
    try:
        with gzip.open(path) as data, tarfile.open(fileobj=data, mode="r|") as archive:
            for member in archive:
                inside = [name for name in known if f"{member.name}/".startswith(f"{name}/")]
                if not inside:
                    fail(f"{path} is no backup of this script: it holds {member.name}")
                found.update(inside)
            while data.read(1 << 20):
                pass
    except (OSError, EOFError, zlib.error, tarfile.TarError) as error:
        fail(f"{path} cannot be read: {error}")
    return [name for name in known if name in found]


def backup(options):
    path = options.file.absolute() if options.file else new_archive("backup")
    if path.exists():
        fail(f"{path} exists")
    with Container(options.container) as container:
        container.expect_rest()
        if not save(container, path):
            fail("the container has nothing of Claude Code or Codex")
    print(f"Written to {path} ({path.stat().st_size / 1e6:.0f} MB). It holds the logins: keep it to yourself")


def restore(options):
    path = options.file or max(BACKUPS.glob("backup-*.tar.gz"), key=lambda each: each.stat().st_mtime, default=None)
    if not path:
        fail(f"there is no backup in {BACKUPS}")
    wanted = [name for agent in options.agents for name in DIRECTORIES[agent]]
    wanted = [name for name in directories_in(path) if name in wanted]
    if not wanted:
        fail(f"{path} has nothing of {' or '.join(options.agents)}")
    with Container(options.container) as container:
        container.expect_volumes(wanted)
        container.expect_rest()
        save_before(container, "restore")
        # A database left over beside the log of another would be read together with it.
        container.do("find", *wanted, "-mindepth", "1", "-delete")
        with open(path, "rb") as archive:
            container.do("tar", "-xpzf", "-", *wanted, stdin=archive)
        container.do("chmod", "700", *wanted)
    print(f"Restored {', '.join(wanted)} from {path}")


class Item(NamedTuple):
    """Something of this machine that goes into the container."""

    path: pathlib.Path
    target: str
    is_memory: bool


def project(path):
    """The name of the directory in which Claude Code keeps what belongs to a repository."""
    return re.sub(r"[^A-Za-z0-9]", "-", str(path))


def items(agents, claude_memory):
    found = []

    def settings(directory, target, names):
        paths = [path for name in names for path in sorted(directory.glob(name))]
        found.extend(Item(path, f"{target}/{path.name}", False) for path in paths)

    if "claude" in agents:
        settings(CLAUDE, ".claude", CLAUDE_SETTINGS)
        found.append(Item(claude_memory, f".claude/projects/{project(WORKSPACE)}/memory", True))
    if "codex" in agents:
        settings(CODEX, ".codex", CODEX_SETTINGS)
        found.extend(Item(CODEX / name, f".codex/{name}", True) for name in CODEX_MEMORIES)
        settings(SKILLS, ".agents/skills", ["*"])
    return [item for item in found if item.path.exists()]


def tree(path, target):
    """Everything at a path with its name in the container. Links are followed: what they lead to is only on this machine."""
    above = path.parent.resolve()
    leads_up = path.is_symlink() and path.resolve() in (above, *above.parents)
    if target in LEFT_OUT or leads_up or not (path.is_file() or path.is_dir()):
        return
    yield path, target
    if path.is_dir():
        for each in sorted(path.iterdir()):
            yield from tree(each, f"{target}/{each.name}")


def whole_path(*paths):
    """Finds these paths, and not those that only begin or end like them."""
    return re.compile(rf"(?<![\w.-])({'|'.join(map(re.escape, sorted(paths, key=len, reverse=True)))})(?![\w.-])")


def adapted(text, name):
    """A setting with the paths that are known to be elsewhere in the container."""
    moved = {str(CLAUDE): f"{HOME}/.claude", str(CODEX): f"{HOME}/.codex", str(SKILLS): f"{HOME}/.agents/skills",
             str(REPOSITORY): WORKSPACE}
    text = whole_path(*moved).sub(lambda found: moved[found[1]], text)
    if re.fullmatch(r"\.codex/([^/]+\.)?config\.toml", name):
        text = only_this_project(text)
    return text


def only_this_project(text):
    """Codex's settings without the other projects, which the container does not have.

    This one can be there twice, under its path on either side, and Codex reads no file that says the same twice.
    """
    seen = []

    def kept(table):
        seen.append(table[2])
        return table[0] if table[2] == WORKSPACE and seen.count(WORKSPACE) == 1 else ""

    return re.sub(r"""^\[projects\.(["'])(.*?)\1\].*\n?(?:(?![\[#]).*\n|(?![\[#]).+)*""", kept, text, flags=re.M)


def pack(chosen, archive):
    """Writes the items into a tar archive, and gives the places that still name the home directory of this machine."""
    left = []
    home = whole_path(str(pathlib.Path.home()))
    with tarfile.open(fileobj=archive, mode="w") as packed:
        for item in chosen:
            for path, target in tree(item.path, item.target):
                entry = tarfile.TarInfo(target)
                entry.mtime = path.stat().st_mtime
                if path.is_dir():
                    entry.type, entry.mode = tarfile.DIRTYPE, 0o700
                    packed.addfile(entry)
                    continue
                content = path.read_bytes()
                # What a memory says about this machine is no setting, and may well be meant.
                if not item.is_memory:
                    try:
                        text = adapted(content.decode(), target)
                        content = text.encode()
                        if str(pathlib.Path.home()) != HOME:
                            lines = enumerate(text.splitlines(), 1)
                            left.extend(f"{target}:{number}" for number, line in lines if home.search(line))
                    except UnicodeDecodeError:
                        pass
                entry.size, entry.mode = len(content), 0o700 if os.access(path, os.X_OK) else 0o600
                packed.addfile(entry, io.BytesIO(content))
    return left


def claude_servers():
    """The MCP servers Claude Code knows on this machine. They are in a file together with the account."""
    path = CLAUDE / ".claude.json" if os.environ.get("CLAUDE_CONFIG_DIR") else pathlib.Path.home() / ".claude.json"
    try:
        state = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return []
    here = state.get("projects", {}).get(str(REPOSITORY), {})
    return sorted({*state.get("mcpServers", {}), *here.get("mcpServers", {})})


def migrate(options):
    claude_memory = options.claude_memory or CLAUDE / "projects" / project(REPOSITORY) / "memory"
    if options.claude_memory and not claude_memory.is_dir():
        fail(f"there is no directory {claude_memory}")
    chosen = items(options.agents, claude_memory)
    if not chosen:
        fail(f"this machine has no settings of {' or '.join(options.agents)}")
    kept = []
    with Container(options.container) as container, tempfile.TemporaryFile() as archive:
        container.expect_volumes(name for agent in options.agents for name in DIRECTORIES[agent])
        container.expect_rest()
        # Two memories make no common one: each has a table of contents, which would know only its own half.
        for item in [item for item in chosen if item.is_memory]:
            if container.holds("sh", "-c", '[ -n "$(ls -A "$1" 2>/dev/null)" ]', "sh", item.target):
                kept.append(item)
        if not options.replace_memory:
            chosen = [item for item in chosen if item not in kept]
        left = pack(chosen, archive)
        archive.seek(0)
        save_before(container, "migrate")
        if kept and options.replace_memory:
            container.do("find", *(item.target for item in kept), "-mindepth", "1", "-delete")
        container.do("sh", "-c", "umask 077 && tar -xpf -", stdin=archive)

    print("Copied:", *(item.target for item in chosen), sep="\n  ")
    if kept and not options.replace_memory:
        print("Not copied, since the container has a memory of its own (--replace-memory takes this machine's instead):",
              *(item.target for item in kept), sep="\n  ")
    if "claude" in options.agents and CLAUDE.is_dir() and not claude_memory.exists():
        print(f"There is no memory of this repository in {claude_memory}. If it is in another place, give that with "
              "--claude-memory")
    if "claude" in options.agents and (servers := claude_servers()):
        print("MCP servers of Claude Code, to be added in the container with `claude mcp add`:", *servers, sep="\n  ")
    if left:
        print("These still name a place on this machine:", *left, sep="\n  ")
    print("Logins are not copied. Log in in the container, and give one of the two this request:\n\n"
          "  prompts/agent-settings.md に従って、移した設定をこのコンテナに合わせてください。\n"
          f"  移行元のホームは {pathlib.Path.home()}、リポジトリは {REPOSITORY} です。\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    common = argparse.ArgumentParser(add_help=False)
    common.add_argument("--container", metavar="ID", help="the container, if it is not found by itself")
    part = argparse.ArgumentParser(add_help=False)
    part.add_argument("--only", choices=DIRECTORIES, help="leave the other agent as it is")

    command = commands.add_parser("backup", parents=[common], help="write what the container holds into an archive")
    command.add_argument("file", nargs="?", type=pathlib.Path, metavar="FILE", help=f"if it is not to go to {BACKUPS}")
    command.set_defaults(run=backup, only=None)

    command = commands.add_parser("restore", parents=[common, part], help="put an archive back into the container")
    command.add_argument("file", nargs="?", type=pathlib.Path, metavar="FILE", help="the last backup, if left out")
    command.set_defaults(run=restore)

    command = commands.add_parser("migrate", parents=[common, part], help="copy this machine's settings and memory")
    command.add_argument("--replace-memory", action="store_true", help="also where the container has a memory of its own")
    command.add_argument("--claude-memory", type=pathlib.Path, metavar="DIRECTORY",
                         help="Claude Code's memory of this repository, if it is kept under another name")
    command.set_defaults(run=migrate)

    options = parser.parse_args()
    options.agents = [options.only] if options.only else list(DIRECTORIES)
    options.run(options)


if __name__ == "__main__":
    main()
