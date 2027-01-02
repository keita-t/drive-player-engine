#!/usr/bin/env python3
"""Tests scripts/agent_settings.py, with a directory in place of the container and a program in place of docker."""

import io
import json
import os
import pathlib
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import unittest

SCRIPT = pathlib.Path(__file__).resolve().parent / "agent_settings.py"

# Runs the commands in the directory `home` instead of a container's home, which it takes from nowhere but the arguments: a
# command that names the real one would be seen to fail, and does no harm.
DOCKER = f"""#!{sys.executable} -IS
import json, os, sys
world = os.environ["CONTAINER_IN_ITS_PLACE"]
command, *arguments = sys.argv[1:]
with open(f"{{world}}/state.json") as file:
    state = json.load(file)
with open(f"{{world}}/commands", "a") as log:
    print(command, file=log)
if command == "ps":
    print(*(each["Id"] for each in state), sep="\\n")
elif command == "inspect":
    print(json.dumps([each for each in state if each["Id"] in arguments]))
elif command in ("start", "stop"):
    for each in state:
        if each["Id"].startswith(arguments[0]):
            each["State"]["Running"] = command == "start"
    with open(f"{{world}}/state.json", "w") as file:
        json.dump(state, file)
elif command == "exec":
    assert arguments[:5] == ["--interactive", "--user", "vscode", "--workdir", "/home/vscode"], arguments
    assert [each for each in state if each["Id"].startswith(arguments[5]) and each["State"]["Running"]]
    os.chdir(f"{{world}}/home")
    os.environ.clear()
    os.environ["PATH"] = f"{{world}}/programs:/usr/bin:/bin"
    os.execvp(arguments[6], arguments[6:])
else:
    sys.exit(f"no {{command}} here")
"""


def write(path, content="", mode=0o644):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(content)
    path.chmod(mode)


def contents(directory):
    """Every file below, with its content and its permissions."""
    return {str(path.relative_to(directory)): (path.read_bytes(), stat.S_IMODE(path.stat().st_mode))
            for path in directory.rglob("*") if path.is_file()}


class AgentSettings(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        root = pathlib.Path(temporary.name).resolve()
        # The machine outside, with a name for the repository that Claude Code has to write in another way.
        self.host = root / "host"
        self.repository = self.host / "src/my_repo"
        self.script = self.repository / "scripts" / SCRIPT.name
        self.script.parent.mkdir(parents=True)
        shutil.copy(SCRIPT, self.script)
        write(root / "programs/docker", DOCKER, 0o755)
        self.backups = self.host / ".local/share/drive-player-engine/agent-settings"
        # The container.
        self.world = root / "container"
        self.home = self.world / "home"
        for directory in (".claude", ".codex", ".agents/skills"):
            (self.home / directory).mkdir(parents=True, mode=0o700)
        self.containers(self.container())
        self.agents_run(False)
        self.environment = {"PATH": f"{root / 'programs'}:{os.environ['PATH']}", "HOME": str(self.host),
                            "CONTAINER_IN_ITS_PLACE": str(self.world)}

    def container(self, name="c0ffee0000001234", folder=None, running=True, volumes=(".claude", ".codex", ".agents/skills")):
        return {"Id": name, "State": {"Running": running},
                "Config": {"Labels": {"devcontainer.local_folder": str(folder or self.repository)}},
                "Mounts": [{"Type": "volume", "Destination": f"/home/vscode/{each}"} for each in volumes]}

    def containers(self, *containers):
        write(self.world / "state.json", json.dumps(containers))

    def agents_run(self, running):
        write(self.world / "programs/pgrep", f"#!/bin/sh\nexit {0 if running else 1}\n", 0o755)

    def run_script(self, *arguments, fails=False, **environment):
        result = subprocess.run([sys.executable, self.script, *arguments], env={**self.environment, **environment},
                                stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        self.assertEqual(result.returncode != 0, fails, result.stdout)
        self.assertNotIn("Traceback", result.stdout)
        return result.stdout

    def archives(self, kind):
        return sorted(self.backups.glob(f"{kind}-*"))

    def fill_container(self):
        write(self.home / ".claude/settings.json", "{}")
        write(self.home / ".claude/.credentials.json", "claude's login", 0o600)
        write(self.home / ".claude/hooks/hook.py", "#!/bin/sh", 0o755)
        write(self.home / ".codex/auth.json", "codex's login", 0o600)
        write(self.home / ".codex/state.sqlite", "the old state")
        write(self.home / ".agents/skills/one/SKILL.md", "a skill")

    # Backup and restore

    def test_a_restored_container_is_as_it_was(self):
        self.fill_container()
        before = contents(self.home)
        self.run_script("backup")
        write(self.home / ".claude/settings.json", "changed")
        write(self.home / ".codex/state.sqlite-wal", "belongs to a newer state")
        shutil.rmtree(self.home / ".agents/skills/one")
        self.run_script("restore")
        self.assertEqual(contents(self.home), before)

    def test_what_a_restore_replaces_can_be_had_back(self):
        self.fill_container()
        self.run_script("backup")
        write(self.home / ".claude/settings.json", "newer")
        newer = contents(self.home)
        self.run_script("restore")
        [saved] = self.archives("before-restore")
        # The last backup is still the one that was asked for, and not this.
        self.run_script("restore")
        self.assertEqual((self.home / ".claude/settings.json").read_text(), "{}")
        self.run_script("restore", str(saved))
        self.assertEqual(contents(self.home), newer)

    def test_restore_leaves_alone_what_the_backup_does_not_have(self):
        write(self.home / ".claude/settings.json", "{}")
        self.run_script("backup")
        write(self.home / ".codex/auth.json", "logged in since")
        self.run_script("restore")
        self.assertEqual((self.home / ".codex/auth.json").read_text(), "logged in since")

    def test_restore_of_one_agent(self):
        self.fill_container()
        self.run_script("backup")
        write(self.home / ".claude/settings.json", "changed")
        write(self.home / ".codex/state.sqlite", "changed")
        self.run_script("restore", "--only", "codex")
        self.assertEqual((self.home / ".claude/settings.json").read_text(), "changed")
        self.assertEqual((self.home / ".codex/state.sqlite").read_text(), "the old state")

    def test_only_the_owner_can_read_a_backup(self):
        self.fill_container()
        self.run_script("backup")
        [path] = self.archives("backup")
        self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o600)
        self.assertEqual(stat.S_IMODE(path.parent.stat().st_mode), 0o700)
        chosen = self.host / "elsewhere.tar.gz"
        self.run_script("backup", str(chosen))
        self.assertEqual(stat.S_IMODE(chosen.stat().st_mode), 0o600)
        self.run_script("backup", str(chosen), fails=True)

    def test_a_failed_backup_leaves_nothing_that_looks_like_one(self):
        self.fill_container()
        write(self.world / "programs/tar", "#!/bin/sh\necho half; exit 2\n", 0o755)
        self.run_script("backup", fails=True)
        self.assertEqual(list(self.backups.iterdir()), [])

    def test_an_empty_container_gives_no_backup(self):
        self.assertIn("nothing", self.run_script("backup", fails=True))
        self.assertEqual(list(self.backups.iterdir()), [])
        self.assertIn("no backup", self.run_script("restore", fails=True))

    def test_codex_temporary_files_stay_out(self):
        write(self.home / ".codex/config.toml")
        write(self.home / ".codex/.tmp/plugins/large")
        write(self.home / ".codex/tmp/link")
        self.run_script("backup")
        with tarfile.open(self.archives("backup")[0]) as archive:
            self.assertEqual([name for name in archive.getnames() if "tmp" in name], [])

    def test_a_container_from_before_the_volumes(self):
        self.containers(self.container(volumes=()))
        write(self.home / ".claude/settings.json", "{}")
        (self.home / ".claude").chmod(0o755)
        write(self.home / ".claude.json", "the account")
        self.run_script("backup")
        self.assertIn("volume", self.run_script("restore", fails=True))
        self.assertEqual(self.archives("before-restore"), [])
        # Rebuilt.
        (self.home / ".claude.json").unlink()
        shutil.rmtree(self.home / ".claude")
        (self.home / ".claude").mkdir(mode=0o700)
        self.containers(self.container())
        self.run_script("restore")
        self.assertEqual((self.home / ".claude/.claude.json").read_text(), "the account")
        self.assertEqual(stat.S_IMODE((self.home / ".claude").stat().st_mode), 0o700)

    def test_nothing_is_deleted_for_an_archive_that_is_no_good(self):
        self.fill_container()
        self.run_script("backup")
        before = contents(self.home)
        whole = self.archives("backup")[0].read_bytes()
        broken = self.host / "broken.tar.gz"
        for damaged in (whole[:len(whole) // 2], whole[:-4], b"", b"no archive"):
            broken.write_bytes(damaged)
            self.run_script("restore", str(broken), fails=True)
        foreign = io.BytesIO()
        with tarfile.open(fileobj=foreign, mode="w:gz") as archive:
            for name in (".claude/settings.json", ".claude-of-another/settings.json"):
                archive.addfile(tarfile.TarInfo(name))
        broken.write_bytes(foreign.getvalue())
        self.assertIn(".claude-of-another", self.run_script("restore", str(broken), fails=True))
        self.run_script("restore", str(self.host / "missing.tar.gz"), fails=True)
        self.assertEqual(contents(self.home), before)
        # Not even begun.
        self.assertEqual(self.archives("before-restore"), [])

    # The container

    def test_nothing_happens_while_an_agent_runs(self):
        self.fill_container()
        write(self.host / ".claude/settings.json", "the host's")
        self.run_script("backup")
        before = contents(self.home)
        self.agents_run(True)
        for command in ("backup", "restore", "migrate"):
            self.assertIn("running in the container", self.run_script(command, fails=True))
        self.assertEqual(contents(self.home), before)
        self.assertEqual(len(list(self.backups.iterdir())), 1)

    def test_a_stopped_container_is_stopped_again(self):
        self.fill_container()
        self.containers(self.container(running=False))
        self.run_script("backup")
        self.agents_run(True)
        self.run_script("backup", fails=True)
        commands = (self.world / "commands").read_text().split()
        self.assertEqual([each for each in commands if each in ("start", "stop")], ["start", "stop"] * 2)
        self.containers(self.container())
        self.agents_run(False)
        self.run_script("backup")
        self.assertEqual((self.world / "commands").read_text().split().count("stop"), 2)

    def test_the_container_of_this_repository_is_found(self):
        self.fill_container()
        link = self.host / "link"
        link.symlink_to(self.repository)
        other = self.container("0ther00000000000", self.host / "src/my_repo-android")
        mine, left_over = self.container(folder=link), self.container("01d0000000000000", running=False)
        self.containers(other, mine, left_over)
        self.run_script("backup")
        self.containers(other)
        self.assertIn("no container", self.run_script("backup", fails=True))
        self.run_script("backup", "--container", other["Id"])
        twice = self.container("7w1ce00000000000")
        self.containers(mine, twice)
        said = self.run_script("backup", fails=True)
        self.assertIn(mine["Id"][:12], said)
        self.assertIn(twice["Id"][:12], said)

    def test_without_docker(self):
        # As in the container itself.
        said = self.run_script("backup", fails=True, PATH="/nowhere")
        self.assertIn("not in the container", said)

    # Migration

    def fill_host(self):
        write(self.host / ".claude/settings.json", json.dumps({
            "hooks": [f"{self.host}/.claude/hooks/hook.py", f"{self.repository}/tool", f"{self.host}/bin/other"],
            "permissions": [f"Read(/{self.host}/.claude/**)", f"Read(/{self.repository}-android/**)",
                            f"Read(//mnt{self.host}/.claude/**)"]}, indent=1))
        write(self.host / ".claude/hooks/hook.py", f"#!/bin/sh\ncat {self.host}/.claude/CLAUDE.md", 0o755)
        write(self.host / ".claude/skills/mine/SKILL.md", "a skill")
        write(self.host / "dotfiles/CLAUDE.md", "what I want")
        (self.host / ".claude/CLAUDE.md").symlink_to(self.host / "dotfiles/CLAUDE.md")
        self.claude_memory = self.host / ".claude/projects" / f"{self.repository}".translate({ord(c): "-" for c in "/_."})
        self.claude_memory /= "memory"
        write(self.claude_memory / "MEMORY.md", f"on the PC it is in {self.host}/.claude")
        write(self.host / ".codex/config.toml", "\n".join([
            'model = "one"', f'[projects."{self.repository}"]', 'trust_level = "trusted"', "",
            f'[projects."{self.host}/src/other"]', 'trust_level = "trusted"', "", "# Kept.", "[features]",
            "memories = true", '[projects."/workspaces/my_repo"]', 'trust_level = "trusted"']))
        for name in ("MEMORY.md", "skills/one/SKILL.md", "raw_memories.md", "rollout_summaries/one.md", ".git/HEAD"):
            write(self.host / ".codex/memories" / name, name)
        write(self.host / ".agents/skills/two/SKILL.md", "another skill")
        # Not to be taken.
        write(self.host / ".claude/.credentials.json", "a login")
        write(self.host / ".claude/projects/elsewhere/memory/MEMORY.md", "of another repository")
        write(self.claude_memory.parent / "conversation.jsonl", "a conversation")
        write(self.host / ".claude/skills/synced/theirs/SKILL.md", "of the account")
        write(self.host / ".codex/auth.json", "a login")
        write(self.host / ".codex/sessions/one.jsonl", "a conversation")

    def test_settings_and_memory_come_over(self):
        self.fill_host()
        said = self.run_script("migrate")
        memory = ".claude/projects/-workspaces-my-repo/memory/MEMORY.md"
        self.assertEqual(set(contents(self.home)), {
            ".claude/settings.json", ".claude/CLAUDE.md", ".claude/hooks/hook.py", ".claude/skills/mine/SKILL.md", memory,
            ".codex/config.toml", ".codex/memories/MEMORY.md", ".codex/memories/skills/one/SKILL.md",
            ".agents/skills/two/SKILL.md"})
        self.assertEqual({mode for _, mode in contents(self.home).values()}, {0o600, 0o700})
        self.assertTrue(os.access(self.home / ".claude/hooks/hook.py", os.X_OK))
        self.assertFalse((self.home / ".claude/CLAUDE.md").is_symlink())
        self.assertEqual((self.home / memory).read_text(), f"on the PC it is in {self.host}/.claude")
        self.assertEqual((self.home / memory).stat().st_mtime, (self.claude_memory / "MEMORY.md").stat().st_mtime)
        self.assertIn(f"移行元のホームは {self.host}、リポジトリは {self.repository}", said)

    def test_known_paths_are_changed_and_others_reported(self):
        self.fill_host()
        said = self.run_script("migrate")
        settings = json.loads((self.home / ".claude/settings.json").read_text())
        self.assertEqual(settings["hooks"], ["/home/vscode/.claude/hooks/hook.py", "/workspaces/my_repo/tool",
                                             f"{self.host}/bin/other"])
        self.assertEqual(settings["permissions"], ["Read(//home/vscode/.claude/**)", f"Read(/{self.repository}-android/**)",
                                                   f"Read(//mnt{self.host}/.claude/**)"])
        self.assertEqual((self.home / ".claude/hooks/hook.py").read_text(), "#!/bin/sh\ncat /home/vscode/.claude/CLAUDE.md")
        reported = [line.strip() for line in said.splitlines() if line.startswith("  .claude/settings.json:")]
        self.assertEqual(reported, [".claude/settings.json:5", ".claude/settings.json:9"])

    def test_codex_can_read_its_settings_with_this_project_alone(self):
        self.fill_host()
        self.run_script("migrate")
        text = (self.home / ".codex/config.toml").read_text()
        self.assertEqual(tomllib.loads(text), {
            "model": "one", "features": {"memories": True},
            "projects": {"/workspaces/my_repo": {"trust_level": "trusted"}}})
        self.assertIn("# Kept.", text)

    def test_the_container_keeps_its_memory_unless_told(self):
        self.fill_host()
        memory = self.home / ".claude/projects/-workspaces-my-repo/memory"
        write(memory / "MEMORY.md", "learnt in here")
        write(memory / "fact.md", "a fact")
        write(self.home / ".claude/settings.json", "the container's")
        self.assertIn("--replace-memory", self.run_script("migrate"))
        self.assertEqual((memory / "MEMORY.md").read_text(), "learnt in here")
        self.assertNotEqual((self.home / ".claude/settings.json").read_text(), "the container's")
        self.assertEqual((self.home / ".codex/memories/MEMORY.md").read_text(), "MEMORY.md")
        self.run_script("migrate", "--replace-memory")
        self.assertEqual(set(contents(memory)), {"MEMORY.md"})
        self.assertIn("on the PC", (memory / "MEMORY.md").read_text())
        # Both are still to be had.
        self.run_script("restore", str(self.archives("before-migrate")[0]))
        self.assertEqual((memory / "fact.md").read_text(), "a fact")
        self.assertEqual((self.home / ".claude/settings.json").read_text(), "the container's")

    def test_what_is_only_in_the_container_stays(self):
        self.fill_host()
        self.fill_container()
        self.run_script("migrate")
        self.assertEqual((self.home / ".claude/.credentials.json").read_text(), "claude's login")
        self.assertEqual((self.home / ".agents/skills/one/SKILL.md").read_text(), "a skill")

    def test_migration_of_one_agent(self):
        self.fill_host()
        self.run_script("migrate", "--only", "codex")
        self.assertEqual(contents(self.home / ".claude"), {})
        self.assertTrue((self.home / ".codex/config.toml").exists())

    def test_directories_named_by_the_environment(self):
        self.fill_host()
        (self.host / ".claude").rename(self.host / "claude")
        (self.host / ".codex").rename(self.host / "codex")
        write(self.host / "claude/.claude.json", json.dumps({
            "mcpServers": {"everywhere": {}}, "projects": {str(self.repository): {"mcpServers": {"here": {}}}}}))
        said = self.run_script("migrate", CLAUDE_CONFIG_DIR=str(self.host / "claude"), CODEX_HOME=str(self.host / "codex"))
        self.assertTrue((self.home / ".claude/projects/-workspaces-my-repo/memory/MEMORY.md").exists())
        self.assertTrue((self.home / ".codex/config.toml").exists())
        self.assertIn("\n  everywhere\n  here\n", said)

    def test_memory_kept_under_another_name(self):
        self.fill_host()
        moved = self.claude_memory.parent.with_name("-former-place")
        self.claude_memory.parent.rename(moved)
        self.assertIn("--claude-memory", self.run_script("migrate"))
        self.run_script("migrate", "--claude-memory", str(moved / "memory"))
        self.assertTrue((self.home / ".claude/projects/-workspaces-my-repo/memory/MEMORY.md").exists())
        self.run_script("migrate", "--claude-memory", str(moved / "nothing"), fails=True)

    def test_links_that_lead_nowhere_or_in_circles(self):
        write(self.host / ".claude/skills/mine/SKILL.md", "a skill")
        (self.host / ".claude/skills/mine/up").symlink_to(self.host / ".claude")
        (self.host / ".claude/skills/gone").symlink_to(self.host / "gone")
        self.run_script("migrate")
        self.assertEqual(set(contents(self.home)), {".claude/skills/mine/SKILL.md"})

    def test_nothing_to_migrate(self):
        self.assertIn("no settings", self.run_script("migrate", fails=True))


if __name__ == "__main__":
    unittest.main()
