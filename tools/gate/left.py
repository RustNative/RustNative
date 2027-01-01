#!/usr/bin/env python3
"""Waits for the programs of a build that outlived the tests that started them.

Usage: python3 -I tools/gate/left.py <target folder> <seconds> | --self-test

On Windows a program that runs cannot be replaced, so one that a test left
behind stops the next build. Names each running program whose file lies under
<target folder> and waits until none is left. After <seconds>, on a runner of
GitHub's own, it ends those that are left by their number; anywhere else they
may be somebody's, so it ends nothing.
Exit 1 when one is left, or when the running programs cannot be read.
"""
import ctypes
import os
import pathlib
import shutil
import signal
import subprocess
import sys
import tempfile
import time

WINDOWS = (
    "$ErrorActionPreference = 'Stop'; [Console]::OutputEncoding = [Text.Encoding]::UTF8; "
    "Get-CimInstance Win32_Process | Where-Object ExecutablePath | "
    "ForEach-Object { \"$($_.ProcessId) $($_.ExecutablePath)\" }"
)


def running():
    """The number and the file of each program that runs, as far as we may see them."""
    if sys.platform == "win32":
        command = ["powershell.exe", "-NoProfile", "-NonInteractive", "-Command", WINDOWS]
        said = subprocess.run(command, check=True, stdout=subprocess.PIPE, encoding="utf-8").stdout
        found = [line.split(" ", 1) for line in said.splitlines() if line]
        return [(int(number), file) for number, file in found]
    if sys.platform == "darwin":
        path_of, room = ctypes.CDLL("/usr/lib/libproc.dylib").proc_pidpath, ctypes.create_string_buffer(4096)
        said = subprocess.run(["ps", "-axo", "pid="], check=True, stdout=subprocess.PIPE, text=True).stdout
        return [(number, os.fsdecode(room.value)) for number in map(int, said.split()) if path_of(number, room, 4096) > 0]
    found = []
    for entry in pathlib.Path("/proc").iterdir():
        if entry.name.isdigit():
            try:
                found.append((int(entry.name), os.readlink(entry / "exe").removesuffix(" (deleted)")))
            except OSError:
                pass  # It has ended, or is another user's.
    return found


def left(folder):
    """Those of them whose file lies under `folder`."""
    under = os.path.join(os.path.normcase(os.path.realpath(folder)), "")
    found = [(number, file) for number, file in running() if os.path.normcase(file).startswith(under)]
    assert all(number != os.getpid() for number, _ in found), "this program lies there itself"
    return sorted(found)


def wait(folder, seconds):
    """Waits until none is left, which it says."""
    known, begun = set(), time.monotonic()
    while found := left(folder):
        for number, file in found:
            if number not in known:
                print(f"waiting up to {seconds} s for a program of this build that still runs: {number} {file}", flush=True)
        known.update(number for number, _ in found)
        if time.monotonic() - begun >= seconds:
            return False
        time.sleep(min(2, seconds / 4))
    if known:
        print(f"none is left after {time.monotonic() - begun:.0f} s", flush=True)
    return True


def main(folder, seconds, may_end):
    """Whether none is left."""
    if wait(folder, seconds):
        return True
    if not may_end:
        print("error: still running, and ended by nobody, as this is not a runner of GitHub's:", *left(folder), flush=True)
        return False
    for number, file in left(folder):
        print(f"ending {number} {file}", flush=True)
        try:
            os.kill(number, signal.SIGTERM if sys.platform == "win32" else signal.SIGKILL)
        except ProcessLookupError:
            pass
        except OSError as error:
            print(f"error: {error}", flush=True)
    return wait(folder, 20)


def self_test():
    with tempfile.TemporaryDirectory() as scratch:
        # Its own program: macOS does not run a copy of one of the system's.
        suffix, source = ".exe" if sys.platform == "win32" else "", pathlib.Path(scratch, "waits.rs")
        source.write_text("fn main() { std::thread::sleep(std::time::Duration::from_secs(std::env::args().nth(1).unwrap().parse().unwrap())) }")
        program = pathlib.Path(scratch, "waits" + suffix)
        subprocess.run(["rustc", "--edition", "2024", "-o", program, source], check=True)
        started = []

        def start(folder, seconds):
            file = pathlib.Path(scratch, folder, program.name)
            file.parent.mkdir(parents=True, exist_ok=True)
            if not file.exists():
                shutil.copy(program, file)
            started.append(subprocess.Popen([file, str(seconds)]))
            return started[-1]

        target = os.path.join(scratch, "target")
        try:
            other = start("target-of-another", 120)
            assert main(target, 1, True), "waits for a program of another folder"
            start("target/debug", 3)
            assert left(target), "does not see a program of the folder"
            assert main(target, 60, False), "does not see that it ended"
            stays = start("target/debug", 120)
            assert not main(target, 1, False), "says that none is left"
            assert stays.poll() is None, "ends somebody's program"
            assert main(target, 1, True), "does not end it on a runner"
            stays.wait(20)
            assert other.poll() is None, "ends a program of another folder"
        finally:
            for one in started:
                one.kill()
                one.wait()
    print("left self-test: ok")


if __name__ == "__main__":
    if sys.argv[1:] == ["--self-test"]:
        self_test()
    elif len(sys.argv) == 3:
        hosted = os.environ.get("GITHUB_ACTIONS") == "true" and os.environ.get("RUNNER_ENVIRONMENT") == "github-hosted"
        sys.exit(not main(sys.argv[1], int(sys.argv[2]), hosted))
    else:
        sys.exit(__doc__)
