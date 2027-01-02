"""In which order Windows tells a window of a finger or a pen, and whether it
says that it took one away (`WM_POINTERCAPTURECHANGED`) where a person only
lifts it. Only for a runner of GitHub's: it opens windows over all others and
injects input. Elsewhere it refuses.

usage: python -I contact_order.py touch   a finger, by InjectTouchInput
       python -I contact_order.py device  a finger, by CreateSyntheticPointerDevice
       python -I contact_order.py pen     a pen, by CreateSyntheticPointerDevice

Nothing of RustNative is in it. Each case is tried five times, on new windows,
and each message about the contact is printed: when, at which window, whether
it was posted (our loop took it off the queue) or sent, and inside what. What a
loop of the system's takes off the queue, as a scroll bar's or a text field's,
counts as sent. An `up` counts from where our loop takes it off.

The taps alone decide. A contact that is held or moved may really be taken
away by a gesture, so these only have a line of their own. It ends with 0
where the question is answered, either way, and with 1 where it stays open:
the runner refuses synthetic input, a tap was not heard from its beginning to
its end, or the message was seen nowhere, also not where a contact was to be
taken away.
"""
import contextlib
import ctypes as c
import os
import sys
import threading
import time
import traceback
import uuid
from ctypes import wintypes as w

ROUNDS = 5
BUSY = 0.5  # seconds without a look at the queue
SETTLE = 0.4  # for what still comes after a contact
# The window, and the child in it; high up, as a touch keyboard opens below.
LEFT, TOP, SIDE, EDGE = 100, 20, 500, 50
X, Y = LEFT + SIDE // 2, TOP + SIDE // 2

INRANGE, INCONTACT, CANCELED, DOWN, UPDATE, UP = 0x2, 0x4, 0x8000, 0x10000, 0x20000, 0x40000
FLAGS = {0x1: 'new', INRANGE: 'in range', INCONTACT: 'in contact', 0x2000: 'primary', CANCELED: 'CANCELED',
         DOWN: 'down', UPDATE: 'update', UP: 'up', 0x200000: 'capture changed'}
POINTER = {0x241: 'NCPOINTERUPDATE', 0x242: 'NCPOINTERDOWN', 0x243: 'NCPOINTERUP', 0x245: 'POINTERUPDATE', 0x246: 'POINTERDOWN',
           0x247: 'POINTERUP', 0x249: 'POINTERENTER', 0x24A: 'POINTERLEAVE', 0x24B: 'POINTERACTIVATE',
           0x24C: 'POINTERCAPTURECHANGED', 0x251: 'POINTERROUTEDTO', 0x252: 'POINTERROUTEDAWAY', 0x253: 'POINTERROUTEDRELEASED'}
OTHER = {0x1F: 'CANCELMODE', 0x7B: 'CONTEXTMENU', 0x115: 'VSCROLL', 0x119: 'GESTURE', 0x11A: 'GESTURENOTIFY', 0x201: 'LBUTTONDOWN',
         0x202: 'LBUTTONUP', 0x204: 'RBUTTONDOWN', 0x205: 'RBUTTONUP', 0x215: 'CAPTURECHANGED', 0x240: 'TOUCH'}
LOST = 'POINTERCAPTURECHANGED'

LRESULT = c.c_ssize_t
Procedure = c.WINFUNCTYPE(LRESULT, w.HWND, w.UINT, w.WPARAM, w.LPARAM)


class PointerInfo(c.Structure):
    _fields_ = [('type', w.UINT), ('id', w.UINT), ('frame', w.UINT), ('flags', w.UINT), ('source', w.HANDLE), ('target', w.HWND),
                ('pixel', w.POINT), ('himetric', w.POINT), ('pixel_raw', w.POINT), ('himetric_raw', w.POINT), ('time', w.DWORD),
                ('history', w.UINT), ('data', c.c_int), ('keys', w.DWORD), ('counter', c.c_uint64), ('button', c.c_int)]


class TouchInfo(c.Structure):
    _fields_ = [('info', PointerInfo), ('flags', w.UINT), ('mask', w.UINT), ('contact', w.RECT), ('contact_raw', w.RECT),
                ('orientation', w.UINT), ('pressure', w.UINT)]


class PenInfo(c.Structure):
    _fields_ = [('info', PointerInfo), ('flags', w.UINT), ('mask', w.UINT), ('pressure', w.UINT), ('rotation', w.UINT),
                ('tilt_x', c.c_int), ('tilt_y', c.c_int)]


class Either(c.Union):
    _fields_ = [('touch', TouchInfo), ('pen', PenInfo)]


class TypeInfo(c.Structure):
    _fields_ = [('type', w.UINT), ('of', Either)]


class WindowClass(c.Structure):
    _fields_ = [('size', w.UINT), ('style', w.UINT), ('procedure', Procedure), ('extra', c.c_int), ('window_extra', c.c_int),
                ('instance', w.HINSTANCE), ('icon', w.HANDLE), ('cursor', w.HANDLE), ('background', w.HANDLE), ('menu', w.LPCWSTR),
                ('name', w.LPCWSTR), ('small_icon', w.HANDLE)]


class ScrollInfo(c.Structure):
    _fields_ = [('size', w.UINT), ('mask', w.UINT), ('least', c.c_int), ('most', c.c_int), ('page', w.UINT), ('at', c.c_int),
                ('track', c.c_int)]


def api(dll, name, result, *arguments):
    function = getattr(c.WinDLL(dll, use_last_error=True), name)
    function.restype, function.argtypes = result, arguments
    return function


def must(answer, what):
    if not answer:
        raise OSError(f'{what}: {c.WinError(c.get_last_error())}')
    return answer


class Windows:
    """The functions of Windows that are called."""

    def __init__(self):
        user, place = 'user32', (c.c_int,) * 4
        self.aware = api(user, 'SetProcessDpiAwarenessContext', w.BOOL, c.c_void_p)
        self.metric = api(user, 'GetSystemMetrics', c.c_int, c.c_int)
        self.register = api(user, 'RegisterClassExW', w.ATOM, c.POINTER(WindowClass))
        self.create = api(user, 'CreateWindowExW', w.HWND, w.DWORD, w.LPCWSTR, w.LPCWSTR, w.DWORD, *place, w.HWND, w.HMENU,
                          w.HINSTANCE, c.c_void_p)
        self.destroy = api(user, 'DestroyWindow', w.BOOL, w.HWND)
        self.show = api(user, 'ShowWindow', w.BOOL, w.HWND, c.c_int)
        self.at = api(user, 'WindowFromPoint', w.HWND, w.POINT)
        self.scrolls = api(user, 'SetScrollInfo', c.c_int, w.HWND, c.c_int, c.POINTER(ScrollInfo), w.BOOL)
        self.subclass = api(user, 'SetWindowLongPtrW', c.c_void_p, w.HWND, c.c_int, Procedure)
        self.default = api(user, 'DefWindowProcW', LRESULT, w.HWND, w.UINT, w.WPARAM, w.LPARAM)
        self.call = api(user, 'CallWindowProcW', LRESULT, c.c_void_p, w.HWND, w.UINT, w.WPARAM, w.LPARAM)
        self.capture = api(user, 'SetCapture', w.HWND, w.HWND)
        self.release = api(user, 'ReleaseCapture', w.BOOL)
        self.wait = api(user, 'MsgWaitForMultipleObjectsEx', w.DWORD, w.DWORD, c.c_void_p, w.DWORD, w.DWORD, w.DWORD)
        self.peek = api(user, 'PeekMessageW', w.BOOL, c.POINTER(w.MSG), w.HWND, w.UINT, w.UINT, w.UINT)
        self.dispatch = api(user, 'DispatchMessageW', LRESULT, c.POINTER(w.MSG))
        self.sender = api(user, 'InSendMessageEx', w.DWORD, c.c_void_p)
        self.pointer = api(user, 'GetPointerInfo', w.BOOL, w.UINT, c.POINTER(PointerInfo))
        self.prepare = api(user, 'InitializeTouchInjection', w.BOOL, w.UINT, w.DWORD)
        self.inject = api(user, 'InjectTouchInput', w.BOOL, w.UINT, c.POINTER(TouchInfo))
        self.device = api(user, 'CreateSyntheticPointerDevice', w.HANDLE, w.UINT, w.ULONG, w.UINT)
        self.inject_by = api(user, 'InjectSyntheticPointerInput', w.BOOL, w.HANDLE, c.POINTER(TypeInfo), w.UINT)


class Hand:
    """One finger or pen. Windows takes a contact away by itself that says
    nothing for a while, so each rest says where it is."""

    def __init__(self, windows, kind):
        self.windows, self.pen, self.device = windows, kind == 'pen', None
        if kind == 'touch':
            must(windows.prepare(1, 3), 'InitializeTouchInjection')  # without a picture of the touch
        else:
            self.device = must(windows.device(3 if self.pen else 2, 1, 3), 'CreateSyntheticPointerDevice')
        self.place = X, Y

    def say(self, flags):
        one, (x, y) = TypeInfo(), self.place
        one.type = 3 if self.pen else 2
        part = one.of.pen if self.pen else one.of.touch
        part.info.type, part.info.flags = one.type, flags
        part.info.pixel.x, part.info.pixel.y = x, y
        if self.pen:
            part.mask, part.pressure = 0x1, 512 if flags & INCONTACT else 0
        else:
            part.mask, part.orientation, part.pressure = 0x7, 90, 32000
            part.contact = w.RECT(x - 2, y - 2, x + 2, y + 2)
        for _ in range(3):
            if self.device is None:
                said = self.windows.inject(1, c.byref(one.of.touch))
            else:
                said = self.windows.inject_by(self.device, c.byref(one), 1)
            if said or c.get_last_error() != 21:  # ERROR_NOT_READY: too soon after the last
                break
            time.sleep(0.002)
        must(said, f'injecting {words(flags)}')

    def down(self):
        self.place = X, Y
        if self.pen:  # it comes near first
            self.say(INRANGE | UPDATE)
            time.sleep(0.03)
        self.say(INRANGE | INCONTACT | DOWN)

    def rest(self, seconds):
        until = time.perf_counter() + seconds
        while time.perf_counter() < until:
            time.sleep(0.015)
            self.say(INRANGE | INCONTACT | UPDATE)

    def move(self, distance):
        for _ in range(0, distance, 6):
            self.place = self.place[0], self.place[1] - 6
            time.sleep(0.015)
            self.say(INRANGE | INCONTACT | UPDATE)

    def up(self):
        if self.pen:
            self.say(INRANGE | UP)
            time.sleep(0.03)
            self.say(UPDATE)
        else:
            self.say(UP)


def tap(hand):
    hand.down()
    hand.rest(0.08)
    hand.up()


def hold(hand):
    hand.down()
    hand.rest(1.3)
    hand.up()


def linger(hand):
    hand.down()
    hand.rest(0.4)
    hand.up()


def drag(hand):
    hand.down()
    hand.rest(0.05)
    hand.move(150)
    hand.rest(0.05)
    hand.up()


def cancel(hand):
    hand.down()
    hand.rest(0.08)
    hand.say(UP | CANCELED)


def silent(hand):
    hand.down()
    hand.rest(0.08)
    time.sleep(1.5)
    with contextlib.suppress(OSError):  # as it should be: it is down no more
        hand.up()


class Case:
    def __init__(self, name, kind, act, *, sort='taken', busy=None, later=None, manipulated=False):
        self.name, self.kind, self.act, self.sort = name, kind, act, sort
        self.busy, self.later, self.manipulated = busy, later, manipulated


# The child the contact goes down in: a window of our own class, the same with
# a scroll bar, or a control of the system's with a procedure before its own.
CASES = [
    Case('a tap on a window', 'window', tap, sort='tap'),
    Case('a tap on a window that scrolls', 'scrolls', tap, sort='tap'),
    Case('a tap on a button', 'button', tap, sort='tap'),
    Case('held for long on a window, and lifted', 'window', hold, sort='lifted'),
    Case('held for long on a button, and lifted', 'button', hold, sort='lifted'),
    Case('moved over a window that does not scroll, and lifted', 'window', drag, sort='lifted'),
    Case('moved on a button, and lifted', 'button', drag, sort='lifted'),
    Case('a tap while the program is busy', 'window', tap, sort='tap', busy='all of it'),
    Case('a tap, the program busy in its answer to the down', 'window', tap, sort='tap', busy='down'),
    Case('the same on a window that scrolls', 'scrolls', tap, sort='tap', busy='down'),
    Case('a tap while the program looks only for other messages', 'window', tap, sort='tap', busy='looks'),
    Case('TAKEN? drawn over a window that scrolls', 'scrolls', drag),
    Case('TAKEN? drawn where DirectManipulation pans', 'window', drag, manipulated=True),
    Case('TAKEN? the window is hidden', 'window', linger, later='hide'),
    Case('TAKEN? the window is destroyed', 'window', linger, later='destroy'),
    Case('TAKEN? another window captures the mouse', 'window', linger, later='capture'),
    Case('TAKEN? the device says the contact is cancelled', 'window', cancel),
    Case('TAKEN? the device says nothing more', 'window', silent),
    # Last, as it may open the touch keyboard over the others.
    Case('a tap on a text field', 'field', tap, sort='tap'),
]


class Manipulation:
    """Direct Manipulation, which takes a contact over once it pans."""

    def __init__(self, top, child):
        ole = c.WinDLL('ole32')
        create = ole.CoCreateInstance
        create.restype, create.argtypes = c.HRESULT, [c.c_char_p, c.c_void_p, w.DWORD, c.c_char_p, c.POINTER(c.c_void_p)]
        ole.CoInitializeEx(None, 2)
        self.top, self.manager, self.viewport, content = top, c.c_void_p(), c.c_void_p(), c.c_void_p()
        create(self.id('54E211B6-3650-4F75-8334-FA359598E1C5'), None, 1, self.id('FBF5D3B4-70C7-4163-9322-5A6F660D6FBC'),
               c.byref(self.manager))
        out, side = c.POINTER(c.c_void_p), SIDE - 2 * EDGE
        # By their places in directmanipulation.idl, after the three of IUnknown.
        self.ask(self.manager, 8, (c.c_void_p, w.HWND, c.c_char_p, out), None, child,
                 self.id('28b85a3d-60a0-48bd-9ba1-5ce8d9ea3a6d'), c.byref(self.viewport))  # CreateViewport
        self.ask(self.viewport, 22, (c.c_int,), 0x1 | 0x4 | 0x20)  # ActivateConfiguration: up and down, with inertia
        self.ask(self.viewport, 19, (c.c_int,), 0x2)  # SetViewportOptions: updated by hand
        self.ask(self.viewport, 12, (c.POINTER(w.RECT),), c.byref(w.RECT(0, 0, side, side)))  # SetViewportRect
        self.ask(self.viewport, 16, (c.c_char_p, out), self.id('B89962CB-3D89-442B-BB58-5098FA0F9F16'),
                 c.byref(content))  # GetPrimaryContent
        self.ask(content, 4, (c.POINTER(w.RECT),), c.byref(w.RECT(0, 0, side, 4 * side)))  # SetContentRect
        self.ask(self.manager, 3, (w.HWND,), top)  # Activate
        self.ask(self.viewport, 3, ())  # Enable

    @staticmethod
    def id(text):
        return uuid.UUID(text).bytes_le

    @staticmethod
    def ask(this, place, types, *values):
        table = c.cast(this, c.POINTER(c.POINTER(c.c_void_p)))[0]
        return c.WINFUNCTYPE(c.HRESULT, c.c_void_p, *types)(table[place])(this, *values)

    def contact(self, pointer):
        self.ask(self.viewport, 5, (w.UINT,), pointer)  # SetContact

    def end(self):
        self.ask(self.viewport, 30, ())  # Abandon
        self.ask(self.manager, 4, (w.HWND,), self.top)  # Deactivate


def words(flags):
    return ', '.join(name for flag, name in FLAGS.items() if flags & flag) or f'{flags:#x}'


class Watch:
    """The windows of one round, the loop, and what was told."""

    def __init__(self, windows):
        self.windows, self.case, self.begun = windows, None, 0.0
        self.heard, self.names, self.old, self.inside = [], {}, {}, []
        self.taken = self.went_down = self.manipulation = None
        self.procedure = Procedure(self.told)  # kept here, as Windows keeps only its address
        kind = WindowClass(size=c.sizeof(WindowClass), procedure=self.procedure, background=6, name='contact-order')
        must(windows.register(c.byref(kind)), 'RegisterClassExW')

    def open(self, case):
        create, self.case, self.heard, self.names, self.old = self.windows.create, case, [], {}, {}
        self.taken = self.went_down = self.manipulation = self.top = None
        self.top = must(create(0x8, 'contact-order', 'contact order', 0x90000000, LEFT, TOP, SIDE, SIDE, None, None, None, None),
                        'CreateWindowExW')  # topmost; a pop-up, visible
        self.names[self.top] = 'top'
        name, style = {'window': ('contact-order', 0), 'scrolls': ('contact-order', 0x200000), 'button': ('BUTTON', 0),
                       'field': ('EDIT', 0)}[case.kind]
        side = SIDE - 2 * EDGE
        self.child = must(create(0, name, 'child', 0x50000000 | style, EDGE, EDGE, side, side, self.top, None, None, None),
                          'CreateWindowExW')
        self.names[self.child] = case.kind
        if name != 'contact-order':
            self.old[self.child] = must(self.windows.subclass(self.child, -4, self.procedure), 'SetWindowLongPtrW')
        if case.kind == 'scrolls':
            bar = ScrollInfo(size=c.sizeof(ScrollInfo), mask=0x7, least=0, most=4 * side, page=side, at=side)
            self.windows.scrolls(self.child, 1, c.byref(bar), True)
        if case.manipulated:
            self.manipulation = Manipulation(self.top, self.child)

    def close(self):
        self.windows.release()
        try:
            if self.manipulation:
                self.manipulation.end()
        finally:
            if self.top:
                must(self.windows.destroy(self.top), 'DestroyWindow')

    def note(self, window, message, wparam, lparam, how):
        name, pointer, more = POINTER.get(message) or OTHER.get(message), None, ''
        if name is None:
            return
        if message in POINTER:
            pointer, more = wparam & 0xFFFF, f'says {words(wparam >> 16)}'
            if name in (LOST, 'POINTERDOWN', 'POINTERUP'):
                info = PointerInfo()
                asked = self.windows.pointer(pointer, c.byref(info))
                more += f'; GetPointerInfo: {words(info.flags) if asked else c.WinError(c.get_last_error())}'
            if name == LOST:
                more += f'; now with {self.names.get(lparam, lparam)}'
        if how != 'posted' and self.inside:
            how += f' inside {" < ".join(reversed(self.inside))}'
        self.heard.append((time.perf_counter() - self.begun, self.names.get(window, window), name, pointer, how, more, wparam >> 16))

    def told(self, window, message, wparam, lparam):
        """The procedure of all our windows, before the system's."""
        try:
            if self.taken == (window, message, wparam, lparam):
                self.taken = None  # noted as the loop took it
            else:
                sent = 'sent by another thread' if self.windows.sender(None) & 0x1 else 'sent'
                self.note(window, message, wparam, lparam, sent)
            self.inside.append(POINTER.get(message) or OTHER.get(message) or f'{message:#x}')
            try:
                if message == 0x246 and self.went_down is None:
                    self.went_down = time.perf_counter()
                    if self.manipulation:
                        self.manipulation.contact(wparam & 0xFFFF)
                        return 0
                    if self.case.busy == 'down':
                        time.sleep(BUSY)
                if window in self.old:
                    return self.windows.call(self.old[window], window, message, wparam, lparam)
                return self.windows.default(window, message, wparam, lparam)
            finally:
                self.inside.pop()
        except Exception:
            traceback.print_exc(file=sys.stdout)
            return 0

    def loop(self, goes_on):
        message = w.MSG()
        while goes_on():
            self.windows.wait(0, None, 10, 0x1CFF, 0x4)  # any input, also what came already
            self.inside.append('PeekMessageW')
            got = self.windows.peek(c.byref(message), None, 0, 0, 1)
            self.inside.pop()
            if got:
                one = message.hWnd, message.message, message.wParam, message.lParam
                self.note(*one, 'posted')
                self.taken = one
                self.inside.append('DispatchMessageW')
                self.windows.dispatch(c.byref(message))
                self.inside.pop()
                self.taken = None
            later = self.case.later
            if later and self.went_down and time.perf_counter() > self.went_down + 0.15:
                self.case = Case(self.case.name, self.case.kind, self.case.act)  # once
                self.heard.append((time.perf_counter() - self.begun, self.case.kind, f'-- {later}', None, 'done by us', '', 0))
                if later == 'hide':
                    self.windows.show(self.child, 0)
                elif later == 'destroy':
                    must(self.windows.destroy(self.child), 'DestroyWindow')
                else:
                    self.windows.capture(self.top)

    def until(self, moment):
        self.loop(lambda: time.perf_counter() < moment)

    def round(self, case, hand):
        failed = []

        def act():
            try:
                case.act(hand)
            except Exception as error:
                failed.append(str(error))
                with contextlib.suppress(OSError):  # not left down for the next round
                    hand.say(UP)

        try:
            self.open(case)
            self.until(time.perf_counter() + 0.2)
            there = self.windows.at(w.POINT(X, Y))
            if there != self.child:
                return f'not tried: another window is at that place ({self.names.get(there, there)})'
            self.heard.clear()
            self.begun = time.perf_counter()
            moves = threading.Thread(target=act, daemon=True)
            moves.start()
            if case.busy == 'all of it':
                time.sleep(BUSY)
            elif case.busy == 'looks':
                # As code does that waits for one message of its own: what is
                # sent is answered meanwhile, and what is posted waits.
                message = w.MSG()
                self.inside.append('a look for other messages')
                while time.perf_counter() < self.begun + BUSY:
                    self.windows.peek(c.byref(message), None, 0x8001, 0x8001, 0)
                    time.sleep(0.005)
                self.inside.pop()
            limit = time.perf_counter() + 10
            self.loop(lambda: moves.is_alive() and time.perf_counter() < limit)
            self.until(time.perf_counter() + SETTLE)
            if failed:
                return f'refused: {failed[0]}'
            return judge(self.heard)
        finally:
            self.close()


COMES = ('lost BEFORE the up', 'lost, and NO up came')
EARLY, AFTER, NEVER = 'lost BEFORE its down was seen', 'lost after the up', 'up, never lost'
HEARD = (*COMES, EARLY, AFTER, NEVER)


def judge(heard):
    """What became of the contact that went down first."""
    downs = [at for at, one in enumerate(heard) if one[2] == 'POINTERDOWN']
    if not downs:
        return 'not heard'
    down, pointer = downs[0], heard[downs[0]][3]
    early = any(one[2] == LOST and one[3] == pointer for one in heard[:down])
    rest = [one for one in heard[down:] if one[3] == pointer]
    ups = [at for at, one in enumerate(rest) if one[2] == 'POINTERUP']
    lost = [at for at, one in enumerate(rest) if one[2] == LOST]
    if lost and not ups:
        return COMES[1]
    if lost and lost[0] < ups[0]:
        return COMES[0]
    if not ups:
        return 'down, and no end'
    if rest[ups[0]][6] & CANCELED:
        return 'an up that says cancelled'
    return EARLY if early else AFTER if lost else NEVER


def show(heard):
    """Updates that say the same as the one before become one line."""
    lines = []
    for at, window, name, pointer, how, more, _ in heard:
        text = f'{window:<8} {name:<22} {"" if pointer is None else pointer!s:<5} {how}{"; " if more else ""}{more}'
        if lines and lines[-1][1] == text and 'UPDATE' in name:
            lines[-1][2:] = [lines[-1][2] + 1, at]
        else:
            lines.append([at, text, 1, at])
    for first, text, count, last in lines:
        print(f'    {first * 1000:7.1f} ms  {text}{f"  ({count} times, to {last * 1000:.1f} ms)" if count > 1 else ""}')


def conclude(results):
    """Prints the table and the answer; 0 if there is one."""
    print('\n== each case, and what became of its contacts')
    for case, ends in results:
        counted = ', '.join(f'{ends.count(end)} x {end}' for end in dict.fromkeys(ends))
        print(f'  {case.name:<58} {counted}')

    def among(sorts, wanted):
        """How many of their contacts ended so, and in which cases."""
        found = [(case.name, sum(end in wanted for end in ends), len(ends)) for case, ends in results if case.sort in sorts]
        cases = '; '.join(f'{name}: {count} of {tried}' for name, count, tried in found if count)
        return sum(one[1] for one in found), f'{sum(one[1] for one in found)} of {sum(one[2] for one in found)}', cases

    came, often, where = among(['tap'], COMES)
    early, early_often, early_where = among(['tap'], [EARLY])
    heard, heard_often, _ = among(['tap'], HEARD)
    seen, seen_often, _ = among(['taken', 'lifted'], COMES)
    print(f'\nWM_POINTERCAPTURECHANGED before the up, or with none\n  of a tap: {often}{where and f" ({where})"}')
    for sort, what in (('lifted', 'held or moved, and lifted'), ('taken', 'to be taken away')):
        _, count, cases = among([sort], COMES)
        print(f'  of a contact {what}: {count}{cases and f" ({cases})"}')
    print(f'taps heard to their end: {heard_often}')
    if early:
        print(f'Before the down of a tap was taken off the queue: {early_often} ({early_where}). '
              'Who remembers a contact only from its down has nothing to cancel then.')
    if came:
        print(f'ANSWER: it comes before the up of a tap, too: {often} ({where}).')
        return 0
    if heard < sum(len(ends) for case, ends in results if case.sort == 'tap'):
        print('OPEN: not every tap was heard to its end, and nothing is to be concluded from that.')
        return 1
    if not seen:
        print('OPEN: it was seen nowhere, also not where a contact was to be taken away.')
        return 1
    print(f'ANSWER: it never came between the down and the up of a tap here, and it does come elsewhere: {seen_often}.')
    return 0


def main():
    kind = sys.argv[1] if len(sys.argv) > 1 else ''
    if kind not in ('touch', 'device', 'pen'):
        sys.exit(__doc__)
    if os.environ.get('GITHUB_ACTIONS') != 'true' or os.environ.get('RUNNER_ENVIRONMENT') != 'github-hosted':
        sys.exit('not started: this opens windows and injects input, and is only for a runner of GitHub\'s')
    windows, version = Windows(), sys.getwindowsversion()
    windows.aware(-4)  # a place on the screen is the same for all
    metric = windows.metric
    print(f'Windows {version.major}.{version.minor}.{version.build} (product type {version.product_type}); screen {metric(0)} x '
          f'{metric(1)}, remote session {metric(0x1000)}; touch and pen {metric(94):#x}, contacts {metric(95)}')
    try:
        hand = Hand(windows, kind)
    except OSError as error:
        print(f'REFUSED: {error}\nOPEN: this runner takes no synthetic {kind}, and nothing is to be concluded from that.')
        return 1
    print(f'with the injection ready: touch and pen {metric(94):#x}, contacts {metric(95)}')
    watch, results = Watch(windows), []
    for case in CASES:
        ends = []
        for number in range(1, ROUNDS + 1):
            try:
                end = watch.round(case, hand)
            except Exception as error:  # one that cannot be brought about leaves the others
                end = f'not brought about: {error}'
            ends.append(end)
            print(f'\n-- {case.name}, {number}: {end}')
            show(watch.heard)
            sys.stdout.flush()
        results.append((case, ends))
    return conclude(results)


if __name__ == '__main__':
    sys.exit(main())
