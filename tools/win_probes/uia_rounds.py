"""The tests that ask a window by UI Automation, in rounds, on a commit of
master, with a patch over it or without. Only for a runner of GitHub's: a
client's call sends real input. Elsewhere it refuses.

usage: python -I uia_rounds.py leg          one runner's rounds; the workflow sets TESTED_REF, TESTED_PATCH, LEG
       python -I uia_rounds.py sum LOG...   counts the rounds in the logs of the legs, each arm by itself
       python -I uia_rounds.py pack COMMIT  the patch for TESTED_PATCH, of what COMMIT changes; its sha256 goes to stderr

Twice many of these tests were red in one run, from one of them on: the client
got no element for a window (0x80131505) or heard nothing. Both runs had "Let
a screen reader act on no other row of a list on Windows" in them, which is on
no branch, and the harness of the tests could lose messages of COM's then. Is
it the harness, the commit, or both? "Answer COM's waiting calls as a test's
windows go" mended the harness: 18c116e0d27e69cb338e26caa77318b9ef5e6842, whose
parent is f2aad9ad781574a00ac15623e02360fc655a3c43. Four arms, one dispatch each:

  (d) f2aad9ad7, with the commit in question as the patch: what was red
  (c) 18c116e0d, with the patch
  (a) f2aad9ad7
  (b) 18c116e0d

(d) is the first to be started. All that differs between (a) and (b), and
between (d) and (c), is the mend; each log names what it tested.

Decided before the first run. A round is the 25 tests in TESTS, in one program,
24 at once as in the red runs. With a patch there is a second kind of round,
"with own": the 25 and the tests the patch brings, in one program, as one test
can spoil the process for those after it. A leg has up to 40 rounds of each
kind, by turns, and an arm has six legs; how many there really were is said. Of
240 green rounds in a row a fault that comes in more than one round of 80 is
excluded, at 95 %.

A round that ended is green or red, whichever test was red. One that was killed
after eight minutes, or ended without a result, is "unfinished", and may well
be this very fault, as it makes calls wait. An arm has NONE where no round was
red and none was unfinished. It has MANY where six rounds or more had a red
test, whether they ended or not: six in one arm and none in as many rounds of
the other come by chance once in 64. What is between the two is OPEN. NONE
counts against MANY of another arm only if it has at least as many rounds that
ended; else OPEN. Fewer than 240 lines of a kind: look at why.

Only rounds of the same kind are compared. An arm has MANY where one of its
kinds has, and is then compared in that kind. If (d) has MANY only "with own",
its partner is (c) alone: (a) has no such rounds, and what was needed is in the
patch's own tests or what they start.

  (d) has not MANY: OPEN, whatever the others say. The runner does not bring it about.
  (d) has MANY, (c) NONE: the old harness was needed for it. Was the patch needed,
      too? Yes if (a) has NONE, no if (a) has MANY.
  (c) has a round with a red test: the patch is held back until it is shown otherwise.
  (b) has MANY: what is wrong is not in the patch, or not in it alone.

A red test that is not one of RED_THEN is OPEN until its message was read, which
is done for (d) before the other three are started. One that is red for a reason
of its own is wrong itself: to be mended, and (d) begun again.

After its rounds each leg runs the shared guarantee suites three times, alone.
That is no round and says nothing of the fault: it shows whether the patch keeps
what the suites ask for, in (c), beside (b). In (a) and (d) the suites are known
to fail now and then by the old harness.

In each arm the harness gets a few lines more, which note what is for COM's
window as a harness empties its queue: lost in (a) and (d), answered in (b) and
(c). `sum` says how many red rounds and how many others had one, which is direct
evidence. For each message left there one more question is asked (its window's
class), and for one of COM's a line is written to a file, after it was taken and
before it is answered. What is lost where a thread ends is not seen.
"""
import base64
import collections
import gzip
import hashlib
import json
import os
import re
import subprocess
import sys
import time
import zlib

ROUNDS, LEGS = 40, 6  # of each kind in a leg, and the workflow's legs
MANY = 6  # red rounds
LIMIT, END = 8 * 60, 54 * 60  # seconds for a round, and for a whole leg with its build
AT_ONCE, WITH_OWN = 24, 'with own'
# What is run after the rounds, how often, and the seconds kept for it: one took 29 on a runner.
SUITES, SUITES_ROUNDS, SUITES_TIME = 'native::guarantees_integration::the_shared_guarantee_suites_hold_on_windows', 3, 5 * 60
MODULES = {
    'controls_integration': ['lines_that_a_client_sets_end_for_the_application_as_on_every_host'],
    'queued_press_integration': ['invocations_of_a_button_that_goes_count_once'],
    'resting_rows_integration': ['finds_no_row_that_rests'],
    'told_integration': ['a_choice_in_a_combo_box_is_told_once', 'a_choice_in_a_list_box_is_told_once', 'a_choice_of_a_tab_is_told_once'],
    'uia_integration': [
        'a_busy_live_region_is_announced_once_an_interval', 'a_panic_in_any_pattern_follows_the_panic_policy',
        'an_action_that_panics_follows_the_panic_policy', 'live_region_change_is_announced', 'nothing_waits_in_a_window_that_closed',
        'patterns_round_trip_through_the_component', 'reads_names_types_relationships_and_positions',
        'regions_that_appear_are_announced_with_what_is_in_them', 'virtual_elements_are_navigable_invokable_and_disconnected'],
    'uia_kinds_integration': [
        'a_spinners_field_is_read_by_character', 'actions_are_refused_out_of_reach', 'every_native_kind_can_be_inspected',
        'every_native_kind_offers_what_it_promises', 'no_client_reaches_a_component_behind_a_dialog',
        'what_says_it_is_enabled_takes_a_value_and_nothing_else_does'],
    'uia_text_integration': [
        'a_field_says_where_its_caret_is_and_what_is_selected', 'a_field_whose_label_goes_has_its_name_no_more',
        'an_error_that_appears_is_told_at_the_field_that_has_the_keyboard',
        'every_edit_is_read_by_character_and_says_what_its_node_says'],
}
TESTS = [f'native::{module}::native_uia_{name}' for module, names in MODULES.items() for name in names]
RED_THEN = [test for test in TESTS if re.search('::(told|queued_press|uia_text)_integration::', test)]
RED_THEN += ['native::uia_text_integration::native_uia_what_is_on_or_off_says_once_that_it_changed']  # the patch's own

SOURCES = 'crates/rustnative-windows/src'
HARNESS = SOURCES + '/native/harness.rs'
ANCHOR = '''        while unsafe { PeekMessageW(&raw mut message, std::ptr::null_mut(), 0, 0, PM_REMOVE) } != 0
        {
'''
NOTED = '''            let mut class = [0_u16; 64];
            // SAFETY: a writable buffer of the length given; any handle value.
            let length = unsafe {
                windows_sys::Win32::UI::WindowsAndMessaging::GetClassNameW(message.hwnd, class.as_mut_ptr(), 64)
            };
            let class = String::from_utf16_lossy(&class[..usize::try_from(length).unwrap_or_default()]);
            if let (true, Some(path)) = (class.starts_with("Ole"), std::env::var_os("UIA_ROUNDS_NOTES")) {
                use std::io::Write as _;
                let file = std::fs::OpenOptions::new().create(true).append(true).open(path);
                let line = format!("{class} {:#x} {:?}\\n", message.message, std::thread::current().name());
                file.and_then(|mut file| file.write_all(line.as_bytes())).expect("a note");
            }
'''


def git(*arguments, folder=None):
    return subprocess.run(['git', '-c', 'core.autocrlf=false', *arguments], cwd=folder, check=True, capture_output=True, text=True,
                          encoding='utf-8').stdout


def unpacked(packed):
    """The patch: gzip, and base64 over it. An environment variable of Windows
    holds 32,767 characters."""
    packed = ''.join(packed.split())
    if not packed:
        return b''
    if len(packed) > 32_000:
        sys.exit(f'the patch has {len(packed)} characters, and 32,000 are the most')
    unpack = zlib.decompressobj(31)
    patch = unpack.decompress(base64.b64decode(packed, validate=True), 1 << 20)
    if not unpack.eof or unpack.unused_data:
        sys.exit('the patch is cut off, too large, or has something behind it')
    if not patch.strip():
        sys.exit('the patch is empty, which is another arm than one with a patch')
    return patch


def pack(commit):
    """What `commit` changes in the sources of rustnative-windows, the same whoever asks and for `unpacked`."""
    plain = ['-c', 'diff.algorithm=histogram', '-c', 'diff.indentHeuristic=true', '-c', 'diff.interHunkContext=0', 'diff']
    plain += ['--no-ext-diff', '--no-textconv', '--no-color', '--no-renames', '--full-index', '--unified=3']
    plain += ['--src-prefix=a/', '--dst-prefix=b/']
    command = ['git', *plain, f'{commit}^', commit, '--', SOURCES]
    patch = subprocess.run(command, check=True, stdout=subprocess.PIPE).stdout
    packed = base64.b64encode(gzip.compress(patch, 9, mtime=0)).decode()
    unpacked(packed)
    print(f'{len(packed)} characters, sha256 {hashlib.sha256(patch).hexdigest()}', file=sys.stderr)
    print(packed)


def prepared(ref, patch, folder):
    """A tree of `ref` in `folder`, with `patch` and the notes in it; the tests the patch brings."""
    if not re.fullmatch('[0-9a-f]{40}', ref):
        sys.exit('TESTED_REF is not the full id of a commit')
    if subprocess.run(['git', 'merge-base', '--is-ancestor', ref, 'origin/master']).returncode:
        sys.exit(f'{ref} is not on master')
    git('worktree', 'add', '--detach', folder, ref)
    print(f'TESTED {ref}, with {"the patch of sha256 " + hashlib.sha256(patch).hexdigest() if patch else "no patch"}', flush=True)
    if patch:
        file = folder + '.patch'
        with open(file, 'wb') as out:
            out.write(patch)
        git('apply', '--check', file, folder=folder)
        git('apply', '--index', file, folder=folder)
        # Nobody's script, manifest or workflow, and not what the arms compare: the sources of one crate.
        changed = git('diff', '--cached', '--name-status', '--no-renames', '-z', folder=folder).split('\0')[:-1]
        for how, path in zip(changed[::2], changed[1::2], strict=True):
            if how not in ('A', 'M') or not re.fullmatch(SOURCES + r'/[\w/]+\.rs', path) or path == HARNESS:
                sys.exit(f'the patch changes something else: {how} {path}')
        print(git('diff', '--cached', '--stat', folder=folder), flush=True)
    path = os.path.join(folder, HARNESS)
    with open(path, encoding='utf-8', newline='') as file:
        text = file.read()
    if text.count(ANCHOR) != 1:
        sys.exit('the harness is not as it was: the notes have no place in it')
    with open(path, 'w', encoding='utf-8', newline='') as file:
        file.write(text.replace(ANCHOR, ANCHOR + NOTED))
    return re.findall(r'^\+\s*fn (native_uia_\w+)\(\)', patch.decode('utf-8'), re.MULTILINE)


def built(folder):
    """The test program of the tree in `folder`."""
    said = subprocess.run(['cargo', 'test', '--locked', '-p', 'rustnative-windows', '--lib', '--no-run', '--message-format=json'],
                          cwd=folder, check=True, stdout=subprocess.PIPE, text=True, encoding='utf-8').stdout
    programs = [one['executable'] for one in map(json.loads, said.splitlines()) if one.get('executable')]
    if len(programs) != 1:
        sys.exit(f'one test program was wanted: {programs}')
    return programs[0]


def judge(code, said, tests):
    """What a round was, its red tests, and those without an end."""
    ends = dict(re.findall(r'^test (\S+) \.\.\. (ok|FAILED)', said, re.MULTILINE))
    red = [test for test in tests if ends.get(test) == 'FAILED']
    endless = [test for test in tests if test not in ends]
    if code == 0 and not red and not endless and f'test result: ok. {len(tests)} passed; 0 failed' in said:
        return 'green', red, endless
    if code == 101 and red and not endless and 'test result: FAILED.' in said:
        return 'red', red, endless
    return 'unfinished', red, endless


def tried(command, tests, folder, notes, limit=LIMIT):
    """One round: what it was, its red tests, those without an end, its seconds, the notes, and what it said."""
    if os.path.exists(notes):
        os.remove(notes)
    begun = time.monotonic()
    with open(notes + '.said', 'w+b') as said:
        program = subprocess.Popen([*command, *tests, '--exact', '--include-ignored', f'--test-threads={AT_ONCE}'], cwd=folder,
                                   stdout=said, stderr=subprocess.STDOUT, env={**os.environ, 'UIA_ROUNDS_NOTES': notes})
        try:
            code = program.wait(limit)
        except subprocess.TimeoutExpired:
            code = None
            subprocess.run(['taskkill', '/F', '/T', '/PID', str(program.pid)], capture_output=True)  # with those it started
            program.wait()
        said.seek(0)
        text = said.read().decode('utf-8', 'replace').replace('\r\n', '\n')
    found = []
    if os.path.exists(notes):
        with open(notes, encoding='utf-8') as file:
            found = file.read().splitlines()
    return *judge(code, text, tests), round(time.monotonic() - begun), found, text


def leg(ref, patch, number, base, begun):
    folder = os.path.join(base, 'tested')
    brought = prepared(ref, patch, folder)
    program, crate = built(folder), os.path.join(folder, 'crates', 'rustnative-windows')
    there = re.findall(r'^(\S+): test$', subprocess.run([program, '--list'], check=True, capture_output=True, text=True).stdout,
                       re.MULTILINE)
    own = [test for test in there if test.rsplit('::', 1)[-1] in brought and test not in TESTS]
    missing = [test for test in (*TESTS, SUITES) if test not in there]
    if missing or len(own) != len(set(brought)):
        sys.exit(f'not in the program: {missing}; the patch brings {brought}, and there is {own}')
    print(f'built after {time.monotonic() - begun:.0f} s; {len(TESTS)} tests, and {len(own)} of the patch\'s own', flush=True)
    arm = f'{ref[:9]}+{hashlib.sha256(patch).hexdigest()[:9]}' if patch else ref[:9]
    parts = ((WITH_OWN, [*TESTS, *own]), ('the 25', TESTS))[not own:]
    turns = [(turn, part, tests) for turn in range(1, ROUNDS + 1) for part, tests in parts]
    for turn, part, tests in turns + [(turn, 'suites', [SUITES]) for turn in range(1, SUITES_ROUNDS + 1)]:
        kind, red, endless, seconds, notes, said = 'not begun', [], [], 0, [], ''
        left = END - (time.monotonic() - begun)
        limit, needed = (left, SUITES_TIME / SUITES_ROUNDS) if part == 'suites' else (LIMIT, LIMIT + SUITES_TIME)
        if left >= needed:
            kind, red, endless, seconds, notes, said = tried([program], tests, crate, os.path.join(base, 'notes'), limit)
        line = {'arm': arm, 'leg': number, 'turn': turn, 'part': part, 'kind': kind, 'red': red, 'endless': endless,
                'seconds': seconds, 'for_com': notes}
        print('ROUND ' + json.dumps(line), flush=True)
        if kind in ('red', 'unfinished'):
            print(f'::group::what it said\n{said}\n::endgroup::', flush=True)


def total(lines):
    """Prints each arm's rounds by kind, their red tests, and what green ones exclude."""
    arms = collections.defaultdict(list)
    for line in lines:
        found = re.search(r'\bROUND (\{.*\})', line)
        if found:
            one = json.loads(found[1])
            arms[one['arm'], one['part']].append(one)
    for (arm, part), rounds in arms.items():
        kinds = collections.Counter(one['kind'] for one in rounds)
        suites = part == 'suites'
        print(f'{arm}, {part}: {len(rounds)} of {(SUITES_ROUNDS if suites else ROUNDS) * LEGS}: {dict(kinds)}')
        for kind in ('green', 'red', 'unfinished'):
            of = [one for one in rounds if one['kind'] == kind]
            print(f'  {kind}: {sum(bool(one["for_com"]) for one in of)} of {len(of)} had a message for COM as a harness ended')
            for what in ('red', 'endless'):
                for test, count in collections.Counter(test for one in of for test in one[what]).most_common():
                    print(f'    {what} {count} x {test}{" (red then)" if test in RED_THEN else ""}')
        if suites:
            print('  no round, and outside the verdict')
        elif kinds['red'] or kinds['unfinished']:
            red = sum(bool(one['red']) for one in rounds)
            rest = kinds['red'] + kinds['unfinished'] - red
            print(f'  {"MANY" if red >= MANY else "OPEN"}: {red} with a red test, and {rest} without one that did not end')
        elif kinds['green']:
            most = int(1 / (1 - 0.05 ** (1 / kinds['green'])))
            print(f'  NONE, which excludes a fault in more than one round of {most}, at 95 %, if no round changes the next')


def main():
    begun, what = time.monotonic(), sys.argv[1] if len(sys.argv) > 1 else ''
    if what == 'sum' and len(sys.argv) > 2:
        lines = []
        for path in sys.argv[2:]:
            with open(path, encoding='utf-8', errors='replace') as file:
                lines += file
        return total(lines)
    if what == 'pack' and len(sys.argv) == 3:
        return pack(sys.argv[2])
    if what != 'leg':
        sys.exit(__doc__)
    if os.environ.get('GITHUB_ACTIONS') != 'true' or os.environ.get('RUNNER_ENVIRONMENT') != 'github-hosted':
        sys.exit('not started: these tests send real input, and are only for a runner of GitHub\'s')
    patch = unpacked(os.environ.pop('TESTED_PATCH', ''))
    leg(os.environ['TESTED_REF'].strip(), patch, int(os.environ['LEG']), os.environ['RUNNER_TEMP'], begun)


if __name__ == '__main__':
    main()
