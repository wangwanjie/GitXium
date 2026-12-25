#!/usr/bin/env python3
"""Measures how long the UI thread is blocked while the history scope is switched and a branch is deleted and restored.

    scripts/ui_stalls.py <gitxium-app> <repository> <local branch>

The repository is changed, so use a disposable copy. docs/PERFORMANCE.md says how to make one and how to build the
application with the features this needs. A branch whose commits exist elsewhere is deleted without a question.
"""

import collections
import json
import os
import subprocess
import sys
import tempfile
import time

LIMIT_MS = 16
KINDS = ("task", "input", "draw")


class App:
    def __init__(self, program, repository, folder):
        self.log = os.path.join(folder, "foreground.log")
        settings = {
            "language": "en",
            "simple": False,
            "auto_fetch_minutes": 0,
            "desktop": {"updates": "off"},
        }
        with open(os.path.join(folder, "settings.json"), "w", encoding="utf-8") as file:
            json.dump(settings, file)
        env = dict(
            os.environ,
            GITXIUM_CONFIG_DIR=folder,
            GITXIUM_FOREGROUND_LOG=self.log,
            GPUI_KIT_DRIVER="stdin",
            GPUI_KIT_DRIVER_SIZE="1600x1300",
        )
        self.process = subprocess.Popen(
            [program, repository],
            env=env,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
            bufsize=1,
        )

    def send(self, command, required=True):
        self.process.stdin.write(command + "\n")
        self.process.stdin.flush()
        for line in self.process.stdout:
            if line.startswith("{"):
                answer = json.loads(line)
                if required and not answer["ok"]:
                    sys.exit(f"{command}: {answer['error'][:200]}")
                return answer
        sys.exit("the application is gone")

    def events(self):
        """Pieces of work as (milliseconds, kind, source), without those of the driver itself."""
        if not os.path.exists(self.log):
            return []
        with open(self.log, encoding="utf-8") as file:
            parts = [line.rstrip("\n").split(" ", 3) for line in file if line.endswith("\n")]
        return [(float(took), kind, source) for _, took, kind, source in parts if "/driver/" not in source]

    def cpu_seconds(self):
        command = ["ps", "-o", "cputime=", "-p", str(self.process.pid)]
        text = subprocess.run(command, capture_output=True, text=True, check=True).stdout
        seconds = 0.0
        for part in text.strip().replace("-", ":").split(":"):
            seconds = seconds * 60 + float(part)
        return seconds

    def step(self, name, commands, quiet=4.0, longest=40.0):
        """Runs commands and waits until no task has kept the thread busy for `quiet` seconds."""
        before, cpu, started = len(self.events()), self.cpu_seconds(), time.time()
        for command in commands:
            self.send(command)
        last, since = -1, time.time()
        while time.time() - since < quiet and time.time() - started < longest:
            time.sleep(0.1)
            # A blinking cursor draws for ever, so only tasks count
            count = sum(kind == "task" for _, kind, _ in self.events())
            if count != last:
                last, since = count, time.time()
        events = self.events()[before:]
        times = [took for took, kind, _ in events if kind in KINDS]
        over = sum(took > LIMIT_MS for took in times)
        cpu = self.cpu_seconds() - cpu
        print(f"{name}: worst {max(times, default=0):.0f} ms, {over} over {LIMIT_MS} ms, CPU {cpu:.1f} s")
        sources = collections.defaultdict(list)
        for took, kind, source in events:
            sources[kind, source].append(took)
        for (kind, source), all_of_it in sorted(sources.items(), key=lambda item: -sum(item[1]))[:4]:
            print(f"    {kind:6} {len(all_of_it):4} x, worst {max(all_of_it):6.1f} ms  {source[-80:]}")


def main():
    if len(sys.argv) != 4:
        sys.exit(__doc__)
    program, repository, branch = sys.argv[1:]
    row = f"refs/heads/{branch}"
    with tempfile.TemporaryDirectory() as folder:
        app = App(program, repository, folder)
        try:
            app.step("open", ["windows", "wait 2500"])
            app.step("history page", ["key secondary-2"])
            app.step("scope: current branch", ["click id:scope-current"])
            app.step("scope: all branches", ["click id:scope-current"])
            app.step("scope: six times in a row", ["click id:scope-current", "wait 150"] * 6)
            app.step("scroll", ["scroll id:history-list 0 -300"] * 40)
            for _ in range(40):
                if app.send(f"click id:{row} right", required=False)["ok"]:
                    break
                app.send("scroll id:sidebar 0 -200")
            # The last entry of the menu
            app.step("delete the branch", ["key up", "key enter"])
            app.step("undo", ["key secondary-z"])
        finally:
            app.process.kill()


if __name__ == "__main__":
    main()
