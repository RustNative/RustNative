"""What Windows' compositor does beside a test run. Reads only: it sends no
input, opens no window and ends no process.

usage: python -I compositor.py begin FILE [SECONDS]  starts the samples in the background
       python -I compositor.py end FILE [SECONDS]    lets them stop, and prints them
SECONDS go by without tests after the begin and before the end. With
COMPOSITOR_FLUSH=0 no `DwmFlush` is asked for.

Every window of a session goes through its one `dwm.exe`. On one PC it
used one to two processor cores for a while after runs of these tests; why is
not known. A line each ten seconds: the time in UTC; the cores that `dwm.exe`
used since the line before, its handles, GDI and USER objects and working set;
the handles of all `csrss.exe`; how long a `DwmFlush` took; and the test
programs that ran. The cores are what counts: a `DwmFlush` can wait for minutes
where nothing on the screen changes, with nothing wrong (144 s once).

It never makes a job fail: what cannot be read is a `-`, and it ends with 0.
"""
import ctypes as c
import os
import re
import subprocess
import sys
import threading
import time
import traceback

EVERY = 10  # seconds
PATIENCE = 5  # for an answer of the compositor
BEFORE, AFTER = 30, 60  # without tests, to compare with, unless SECONDS are given
LONGEST = 110 * 60
A_TEST = re.compile(r'-[0-9a-f]{16}\.exe$')
HEAD = 'UTC       cores  handles  GDI  USER     MB  csrss  DwmFlush        test programs'


def processes():
    """Every process: its name, id, processor seconds, handles, working set."""
    ask = c.WinDLL('ntdll').NtQuerySystemInformation
    size, needed = 1 << 20, c.c_ulong()
    while True:
        data = c.create_string_buffer(size)
        # SystemProcessInformation. Of 64-bit Windows are the places below.
        status = ask(5, data, size, c.byref(needed)) & 0xFFFFFFFF
        if status == 0:
            break
        if status != 0xC0000004 or size > 1 << 26:  # STATUS_INFO_LENGTH_MISMATCH
            raise OSError(f'NtQuerySystemInformation: {status:#x}')
        size *= 2

    def number(at, kind):
        return kind.from_buffer(data, at).value

    at, found = 0, []
    while True:
        length, name = number(at + 56, c.c_uint16), number(at + 64, c.c_void_p)
        name = c.wstring_at(name, length // 2) if name else ''
        spent = (number(at + 40, c.c_int64) + number(at + 48, c.c_int64)) / 1e7
        found.append((name, number(at + 80, c.c_size_t), spent, number(at + 96, c.c_uint32), number(at + 144, c.c_size_t)))
        step = number(at, c.c_uint32)
        if not step:
            return found
        at += step


def objects(pid):
    """Its GDI and USER objects, where this account may ask."""
    kernel, user = c.WinDLL('kernel32'), c.WinDLL('user32')
    kernel.OpenProcess.restype, kernel.CloseHandle.argtypes = c.c_void_p, [c.c_void_p]
    user.GetGuiResources.argtypes = [c.c_void_p, c.c_uint32]
    process = kernel.OpenProcess(0x400, False, pid)  # PROCESS_QUERY_INFORMATION
    if not process:
        return '-', '-'
    try:
        return user.GetGuiResources(process, 0), user.GetGuiResources(process, 1)
    finally:
        kernel.CloseHandle(process)


class Flush:
    """One question at a time: while one waits no other is asked."""

    def __init__(self):
        self.thread, self.begun, self.said = None, 0.0, ''

    def ask(self):
        begun = time.monotonic()
        result = c.WinDLL('dwmapi').DwmFlush() & 0xFFFFFFFF
        took = (time.monotonic() - begun) * 1000
        self.said = f'{took:.0f} ms' if result == 0 else f'{result:#x}'

    def answer(self):
        late = self.thread is not None
        if not late:
            self.begun, self.thread = time.monotonic(), threading.Thread(target=self.ask, daemon=True)
            self.thread.start()
            self.thread.join(PATIENCE)
        if self.thread.is_alive():
            return f'waits {time.monotonic() - self.begun:.0f} s'
        self.thread = None
        return f'late, {self.said}' if late else self.said


def sample(path):
    flush, last, until = Flush(), None, time.monotonic() + LONGEST
    with open(path, 'w', encoding='utf-8', buffering=1) as file:
        file.write(HEAD + '\n')
        while time.monotonic() < until and not os.path.exists(path + '.stop'):
            begun = time.monotonic()
            try:
                every = processes()
                dwm = [one for one in every if one[0].lower() == 'dwm.exe']
                # Of several sessions the busiest: a service's has no windows.
                name, pid, spent, handles, memory = max(dwm, key=lambda one: one[2]) if dwm else ('', 0, 0.0, 0, 0)
                cores = f'{(spent - last[1]) / (begun - last[2]):.2f}' if last and last[0] == pid and pid else '-'
                last = pid, spent, begun
                csrss = sum(one[3] for one in every if one[0].lower() == 'csrss.exe')
                tests = ' '.join(sorted({one[0] for one in every if A_TEST.search(one[0])}))
                gdi, user = objects(pid) if pid else ('-', '-')
                took = flush.answer() if os.environ.get('COMPOSITOR_FLUSH') != '0' else '-'
                now = time.strftime('%H:%M:%S', time.gmtime())
                if pid:
                    line = (f'{now}  {cores:>5}  {handles:>7}  {gdi!s:>3}  {user!s:>4}  {memory >> 20:>5}  {csrss:>5}  {took:<14}  {tests}')
                    file.write(line.rstrip() + '\n')
                else:
                    file.write(f'{now}  no dwm.exe here; DwmFlush: {took}  {tests}\n')
            except Exception as error:  # what it cannot read is no reason to stop the next line
                file.write(f'not read: {error!r}\n')
            while time.monotonic() < begun + EVERY and not os.path.exists(path + '.stop'):
                time.sleep(0.5)
        file.write('ended\n')


def main():
    what, path = sys.argv[1], os.path.abspath(sys.argv[2])
    seconds = int(sys.argv[3]) if len(sys.argv) > 3 else None
    if what == 'sample':
        sample(path)
    elif what == 'begin':
        alone = 0x00000008 | 0x00000200  # DETACHED_PROCESS, CREATE_NEW_PROCESS_GROUP
        quiet = subprocess.DEVNULL
        subprocess.Popen([sys.executable, '-I', os.path.abspath(__file__), 'sample', path],
                         creationflags=alone, stdin=quiet, stdout=quiet, stderr=quiet, close_fds=True)
        time.sleep(BEFORE if seconds is None else seconds)
        print(f'samples go to {path}')
    elif what == 'end':
        time.sleep(AFTER if seconds is None else seconds)
        open(path + '.stop', 'w').close()
        time.sleep(PATIENCE + 2)
        with open(path, encoding='utf-8') as file:
            print(file.read())
    else:
        print(__doc__)


if __name__ == '__main__':
    try:
        main()
    except Exception:
        # A measurement beside the tests is never what makes them red.
        print('the compositor was not watched:')
        traceback.print_exc(file=sys.stdout)
    sys.stdout.flush()
    os._exit(0)  # not held up by a question that still waits
