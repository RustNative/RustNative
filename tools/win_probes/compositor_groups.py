"""Work for Windows' compositor, one kind at a time, for `compositor.py` to
measure. Only for a runner of CI: it opens windows and desktops, and turns
Windows' own animation on. Elsewhere it refuses.

usage: python -I compositor_groups.py facts              which Windows, screen and animation; changes nothing
       python -I compositor_groups.py windows [--still]  200 windows, each shown and destroyed while shown;
                                                         --still: without Windows' animation of them
       python -I compositor_groups.py desktops [--window]  50 programs, each on a new desktop; with --window
                                                         each shows one window there
       python -I compositor_groups.py window             one window, as `desktops --window` starts it
"""
import ctypes as c
import os
import subprocess
import sys
import time
from ctypes import wintypes as w

WINDOWS, DESKTOPS = 200, 50


def api(dll, name, result, *arguments):
    function = getattr(c.WinDLL(dll, use_last_error=True), name)
    function.restype, function.argtypes = result, arguments
    return function


def must(answer, what):
    if not answer:
        raise OSError(f'{what}: {c.WinError(c.get_last_error())}')
    return answer


class Animation(c.Structure):
    _fields_ = [('size', w.UINT), ('on', c.c_int)]


class Startup(c.Structure):
    _fields_ = [('size', w.DWORD), ('reserved', w.LPWSTR), ('desktop', w.LPWSTR), ('title', w.LPWSTR), ('place', w.DWORD * 7),
                ('flags', w.DWORD), ('show', w.WORD), ('size2', w.WORD), ('reserved2', c.c_void_p), ('streams', w.HANDLE * 3)]


class Process(c.Structure):
    _fields_ = [('process', w.HANDLE), ('thread', w.HANDLE), ('pid', w.DWORD), ('tid', w.DWORD)]


Parameters = api('user32', 'SystemParametersInfoW', w.BOOL, w.UINT, w.UINT, c.c_void_p, w.UINT)


def animation():
    state = Animation(c.sizeof(Animation), 0)
    must(Parameters(0x48, state.size, c.byref(state), 0), 'SPI_GETANIMATION')
    return state.on


def facts():
    version, metric, drawn = sys.getwindowsversion(), api('user32', 'GetSystemMetrics', c.c_int, c.c_int), c.c_int()
    answer = api('dwmapi', 'DwmIsCompositionEnabled', c.c_long, c.c_void_p)(c.byref(drawn)) & 0xFFFFFFFF
    print(f'Windows {version.major}.{version.minor}.{version.build} (product type {version.product_type}); '
          f'screen {metric(0)} x {metric(1)}, {metric(80)} of them, remote session {metric(0x1000)}; '
          f'composition {drawn.value} ({answer:#x}); windows are animated: {animation()}', flush=True)


def one_window(still=False, seconds=0.05):
    create = api('user32', 'CreateWindowExW', w.HWND, w.DWORD, w.LPCWSTR, w.LPCWSTR, w.DWORD, c.c_int, c.c_int, c.c_int, c.c_int,
                 w.HWND, w.HMENU, w.HINSTANCE, c.c_void_p)
    window = must(create(0, 'STATIC', 'compositor', 0x00CF0000, 100, 100, 400, 300, None, None, None, None), 'CreateWindowExW')
    if still:
        on = w.BOOL(1)  # DWMWA_TRANSITIONS_FORCEDISABLED
        answer = api('dwmapi', 'DwmSetWindowAttribute', c.c_long, w.HWND, w.DWORD, c.c_void_p, w.DWORD)(window, 3, c.byref(on), 4)
        if answer:
            raise OSError(f'DwmSetWindowAttribute: {answer & 0xFFFFFFFF:#x}')
    api('user32', 'ShowWindow', w.BOOL, w.HWND, c.c_int)(window, 5)
    message, until = w.MSG(), time.monotonic() + seconds
    peek = api('user32', 'PeekMessageW', w.BOOL, c.c_void_p, w.HWND, w.UINT, w.UINT, w.UINT)
    dispatch = api('user32', 'DispatchMessageW', c.c_ssize_t, c.c_void_p)
    while time.monotonic() < until:
        while peek(c.byref(message), None, 0, 0, 1):
            dispatch(c.byref(message))
        time.sleep(0.002)
    must(api('user32', 'DestroyWindow', w.BOOL, w.HWND)(window), 'DestroyWindow')


def desktops(command):
    create = api('user32', 'CreateDesktopW', w.HANDLE, w.LPCWSTR, c.c_void_p, c.c_void_p, w.DWORD, w.DWORD, c.c_void_p)
    start = api('kernel32', 'CreateProcessW', w.BOOL, w.LPCWSTR, w.LPWSTR, c.c_void_p, c.c_void_p, w.BOOL, w.DWORD, c.c_void_p,
                w.LPCWSTR, c.c_void_p, c.c_void_p)
    wait = api('kernel32', 'WaitForSingleObject', w.DWORD, w.HANDLE, w.DWORD)
    ended = api('kernel32', 'GetExitCodeProcess', w.BOOL, w.HANDLE, c.c_void_p)
    close = api('kernel32', 'CloseHandle', w.BOOL, w.HANDLE)
    for number in range(DESKTOPS):
        name = f'compositor-{number}'
        desktop = must(create(name, None, None, 0, 0x1FF, None), 'CreateDesktopW')
        startup, process, code = Startup(size=c.sizeof(Startup), desktop=name), Process(), w.DWORD()
        line = c.create_unicode_buffer(subprocess.list2cmdline(command))
        must(start(None, line, None, None, False, 0x08000000, None, None, c.byref(startup), c.byref(process)), 'CreateProcessW')
        if wait(process.process, 60_000):
            raise OSError('the program on the new desktop did not end')
        must(ended(process.process, c.byref(code)), 'GetExitCodeProcess')
        close(process.thread)
        close(process.process)
        must(api('user32', 'CloseDesktop', w.BOOL, w.HANDLE)(desktop), 'CloseDesktop')
        if code.value:
            raise OSError(f'the program on the new desktop ended with {code.value:#x}')


def main():
    what, options = sys.argv[1] if len(sys.argv) > 1 else '', sys.argv[2:]
    if what == 'facts':
        return facts()
    if what not in ('windows', 'desktops', 'window'):
        sys.exit(__doc__)
    if os.environ.get('GITHUB_ACTIONS') != 'true':
        sys.exit('not started: this opens windows and desktops, and is only for a runner of CI')
    if what == 'window':
        return one_window()
    begun = time.monotonic()
    if not animation():  # a server has it off; for this session alone
        state = Animation(c.sizeof(Animation), 1)
        must(Parameters(0x49, state.size, c.byref(state), 0), 'SPI_SETANIMATION')
    facts()
    if what == 'windows':
        for _ in range(WINDOWS):
            one_window('--still' in options)
    else:
        windows = [sys.executable, '-I', os.path.abspath(__file__), 'window']
        desktops(windows if '--window' in options else ['cmd.exe', '/c', 'exit'])
    print(f'{what} {" ".join(options)}: done in {time.monotonic() - begun:.0f} s')


if __name__ == '__main__':
    main()
