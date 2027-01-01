//! What a failure in the device suite says of the device: where Android
//! refuses a touch, which windows are shown, read out of `dumpsys window -a`,
//! and what the system wrote at the refusal, read out of `logcat`; why no
//! keyboard came; and which tasks there are. Of a person's device none of it
//! names another program.

use std::ops::RangeInclusive;

/// Whose device it is, which decides what may be told of it.
#[derive(Clone, Copy)]
pub(crate) enum Device<'a> {
    Emulator,
    /// A person's, or one that did not say what it is. Which other programs
    /// are on it does not belong in a test's log: no name, package or title
    /// of theirs is told. `ours` is the package of the suite.
    Persons {
        ours: &'a str,
    },
}

/// What has the focus, whether the keyboard's window is shown, and the
/// windows that are shown, from the top: of an emulator each with its name,
/// package, kind (`ty`, a number before Android 9), bounds and flags, as one
/// without the focus may be what a touch falls on; of a person's device only
/// ours, without a name.
///
/// What Android does not say is left out, and a window of which it does not
/// say whether it is shown counts as shown.
pub(crate) fn told(dump: &str, device: Device<'_>) -> String {
    let windows = windows(dump);
    let mut told: Vec<String> = Vec::new();
    for word in ["mCurrentFocus=", "mFocusedApp="] {
        told.extend(focus(dump, word, &windows, device));
    }
    let shown: Vec<&Shown> = windows.iter().filter(|window| !window.hidden).collect();
    let keyboard = shown.iter().find(|window| window.is_keyboard());
    told.push(match (keyboard, device) {
        (None, _) => "the keyboard's window is not shown".to_owned(),
        (Some(_), Device::Persons { .. }) => "the keyboard's window is shown".to_owned(),
        (Some(Shown { frame, region, .. }), Device::Emulator) => {
            format!("the keyboard's window is shown:{frame}{region}")
        }
    });
    match device {
        Device::Emulator => {
            told.push(format!("{} windows shown, of {}", shown.len(), windows.len()));
            told.extend(shown.iter().map(|window| {
                let Shown { name, package, kind, frame, flags, .. } = window;
                format!("  {name}{package}{kind}{frame}{flags}")
            }));
        }
        Device::Persons { ours } => {
            let ours: Vec<_> = shown.iter().filter(|window| window.is_of(ours)).collect();
            told.push(format!("{} windows of ours shown", ours.len()));
            told.extend(ours.iter().map(|window| {
                let Shown { kind, frame, flags, .. } = window;
                format!(" {kind}{frame}{flags}")
            }));
        }
    }
    told.join("\n")
}

/// Whether a touch can fall on the keyboard's window, by `dump`, what
/// `dumpsys input` says: the windows as the system deals touches out to them.
pub(crate) fn touches_reach_the_keyboard(dump: &str) -> bool {
    // After them come those of the last application that did not answer.
    let now = dump.split("State at time of last ANR").next().unwrap_or_default();
    now.lines().any(|line| {
        let name = line.split_once("name=").and_then(|(_, rest)| rest.split(", ").next());
        // `'Window{1a u0 InputMethod}'`, since Android 9 `1a InputMethod`.
        let keyboards =
            name.is_some_and(|name| name.split([' ', '\'', '}']).any(|word| word == "InputMethod"));
        // `visible=` until Android 12, `inputConfig=` since.
        let passed = ["visible=false", "NOT_VISIBLE", "touchableRegion=<empty>"];
        keyboards
            && line.contains("touchableRegion=")
            && !passed.iter().any(|word| line.contains(word))
    })
}

/// What decides whether Android shows a keyboard: which one is set (`set`,
/// the setting), what has the focus (`window`, a dump), and what the keyboards'
/// service says (`input`, its dump), with who had one shown and hidden last,
/// where Android keeps that.
pub(crate) fn about_the_keyboard(
    set: &str,
    window: &str,
    input: &str,
    device: Device<'_>,
) -> String {
    let line = |word: &str| {
        let line = input.lines().map(str::trim).find(|line| line.contains(word));
        line.map_or_else(|| format!("no {word}"), str::to_owned)
    };
    let focus = focus(window, "mCurrentFocus=", &windows(window), device).join(", ");
    let (shown, served) = (line("mInputShown"), line("mServedView"));
    let reasons = input.lines().map(str::trim).filter(|line| line.starts_with("reason="));
    let reasons = reasons.rev().take(4);
    match device {
        Device::Emulator => {
            let reasons = reasons.collect::<Vec<_>>().join(" after ");
            format!("default_input_method {}; {focus}; {shown}; {served}; {reasons}", set.trim())
        }
        Device::Persons { .. } => {
            let set = if ["", "null"].contains(&set.trim()) { "no keyboard" } else { "a keyboard" };
            let shown = if shown.contains("mInputShown=true") { "shown" } else { "not shown" };
            // It may be a view of the program that is in front.
            let served = match served.split_once("mServedView=") {
                Some((_, view)) if !view.starts_with("null") => "a view",
                _ => "no view",
            };
            let reasons: Vec<_> = reasons.filter_map(|line| line.split(' ').next()).collect();
            let reasons = reasons.join(" after ");
            format!("{set} is set; {focus}; it is {shown}; {served} is served; {reasons}")
        }
    }
}

/// The configuration `am get-config` tells. Of a person's device only which
/// keys it has and whether they are out, which is what decides about a
/// keyboard: the rest has its language, and the country and the operator of
/// its SIM.
pub(crate) fn config(said: &str, device: Device<'_>) -> String {
    const KEYS: [&str; 12] = [
        "nokeys",
        "qwerty",
        "12key",
        "keysexposed",
        "keyshidden",
        "keyssoft",
        "navexposed",
        "navhidden",
        "nonav",
        "dpad",
        "trackball",
        "wheel",
    ];
    let Some(line) = said.lines().map(str::trim).find(|line| line.contains("config:")) else {
        return "no config:".to_owned();
    };
    match device {
        Device::Emulator => line.to_owned(),
        Device::Persons { .. } => {
            let parts = line.split(['-', ' ']).filter(|part| KEYS.contains(part));
            format!("config: {}", parts.collect::<Vec<_>>().join("-"))
        }
    }
}

/// The tasks `am stack list` tells of, one a line.
pub(crate) fn tasks(list: &str, device: Device<'_>) -> Vec<String> {
    let tasks = list.lines().filter(|line| line.contains("askId="));
    let told = |line: &str| {
        let Device::Persons { ours } = device else {
            return line.to_owned();
        };
        let mut packages = line
            .split([' ', '=', '{', '}'])
            .filter_map(|word| word.split_once('/'))
            .map(|(package, _)| package)
            .peekable();
        if packages.peek().is_some() && packages.all(|package| package == ours) {
            return line.to_owned();
        }
        let plain = line
            .split(' ')
            .filter(|word| ["bounds=", "visible="].iter().any(|start| word.starts_with(start)));
        std::iter::once("another program's").chain(plain).collect::<Vec<_>>().join(" ")
    };
    tasks.map(told).collect()
}

/// The lines of `dump` that start with `word`, which say what has the focus:
/// each once, and of a person's device only whose it is.
fn focus(dump: &str, word: &str, windows: &[Shown], device: Device<'_>) -> Vec<String> {
    let mut told: Vec<String> = Vec::new();
    for value in dump.lines().filter_map(|line| line.trim().strip_prefix(word)) {
        let line = match device {
            Device::Emulator => format!("{word}{value}"),
            Device::Persons { ours } => format!("{word}{}", whose(value, windows, ours)),
        };
        if !told.contains(&line) {
            told.push(line);
        }
    }
    if told.is_empty() {
        told.push(format!("{word}? (not told)"));
    }
    told
}

/// Whose the window or the activity is that has the focus, without its name.
fn whose(value: &str, windows: &[Shown], ours: &str) -> &'static str {
    if value == "null" {
        return "nothing";
    }
    let id = value.split(' ').next();
    let window = windows.iter().find(|window| window.name.split(' ').next() == id);
    // An activity is told as `ActivityRecord{… package/activity …}`.
    let package =
        value.split(' ').find_map(|word| word.split_once('/')).map(|(package, _)| package);
    match window {
        Some(window) if window.is_keyboard() => "the keyboard's",
        Some(window) if window.is_of(ours) => "ours",
        None if !value.starts_with("Window{") && package == Some(ours) => "ours",
        _ => "another program's",
    }
}

/// One window of the dump. What is told of it has a space in front.
#[derive(Default)]
struct Shown {
    hidden: bool,
    /// `Window{…}`, with its title.
    name: String,
    package: String,
    kind: String,
    frame: String,
    flags: String,
    /// Where it takes touches, if that is not all of it.
    region: String,
}

fn windows(dump: &str) -> Vec<Shown> {
    let mut windows: Vec<Shown> = Vec::new();
    // How far the lines of the window that is being read are set in at least.
    let mut within = None;
    for line in dump.lines() {
        let text = line.trim_start();
        let indent = line.len() - text.len();
        let name = text
            .strip_prefix("Window #")
            .and_then(|text| text.split_once(' '))
            .map(|(_, name)| name.trim_end().trim_end_matches(':'))
            .filter(|name| name.starts_with("Window{"));
        if let Some(name) = name {
            let known = windows.iter().any(|window| window.name == name);
            within = (!known).then_some(indent);
            if !known {
                windows.push(Shown { name: name.to_owned(), ..Shown::default() });
            }
            continue;
        }
        if within.is_some_and(|name| indent <= name) {
            within = None;
        }
        if let (Some(_), Some(window)) = (within, windows.last_mut()) {
            window.read(text);
        }
    }
    windows
}

impl Shown {
    fn is_keyboard(&self) -> bool {
        // `TYPE_INPUT_METHOD`.
        [" ty=2011", " ty=INPUT_METHOD"].contains(&self.kind.as_str())
    }

    fn is_of(&self, package: &str) -> bool {
        self.package.strip_prefix(" package=") == Some(package)
    }

    fn read(&mut self, line: &str) {
        let mut words = line.split_whitespace().peekable();
        while let Some(word) = words.next() {
            self.hidden |= word == "isReadyForDisplay()=false";
            // `mFrame` until Android 9, `frame` among `Frames:` on newer ones.
            let word = word
                .strip_prefix('m')
                .filter(|_| word.starts_with("mFrame="))
                .map_or_else(|| word.to_owned(), |frame| frame.replacen("Frame", "frame", 1));
            let is_flags = word.starts_with("fl=");
            let said = match word.split_once('=') {
                Some(("package", _)) => &mut self.package,
                Some(("ty", _)) => &mut self.kind,
                Some(("frame", _)) => &mut self.frame,
                Some(("fl", _)) => &mut self.flags,
                // `touchable region=`.
                Some(("region", _)) => &mut self.region,
                _ => continue,
            };
            if !said.is_empty() {
                continue;
            }
            *said = format!(" {}", word.trim_end_matches('}'));
            // The flags by name, each a word, up to the next value.
            while let Some(flag) = words.next_if(|next| is_flags && !next.contains('=')) {
                said.extend([" ", flag.trim_end_matches('}')]);
            }
        }
    }
}

/// What the system wrote as it refused the touch sent in the time `during`,
/// in milliseconds since 1970: which window would have taken it, by name.
/// `log` is what `logcat -v epoch` says. Not for a person's device.
///
/// One from another time is an earlier touch's, and is not told.
pub(crate) fn refusal(log: &str, during: &RangeInclusive<u128>) -> Option<String> {
    log.lines().rev().find_map(|line| {
        let (head, said) = line.split_once(" InputDispatcher: ")?;
        let (seconds, rest) = head.split_whitespace().next()?.split_once('.')?;
        let at = seconds.parse::<u128>().ok()? * 1000 + rest.parse::<u128>().ok()?;
        // The words of Android 8, and those of Android 17.
        let refused = ["Permission denied: injecting event", "Dropping injected touch event"]
            .iter()
            .any(|words| said.starts_with(words));
        (refused && during.contains(&at)).then(|| said.trim_end().to_owned())
    })
}

#[cfg(test)]
mod tests {
    use super::{
        Device, about_the_keyboard, config, refusal, tasks, told, touches_reach_the_keyboard,
    };

    // Cut down from what Android 17 says with the notification shade open.
    const NEW: &str = "\
WINDOW MANAGER ANIMATOR STATE (dumpsys window animator)
      Window #5: WindowStateAnimator{378b7ae NotificationShade}
  mCurrentFocus=Window{73dd1fa u0 NotificationShade}
  mFocusedApp=ActivityRecord{45312598 u0 com.example/.Main t2}
WINDOW MANAGER WINDOWS (dumpsys window windows)
  Window #2 Window{5e30bbc u0 DisplayBackGestureHandler 0}:
    mOwnerUid=10199 showForAllUsers=true package=com.android.systemui appop=NONE
    mAttrs={(0,0)(276x704) sim={adjust=pan} ty=NAVIGATION_BAR_PANEL fmt=TRANSLUCENT
      fl=NOT_FOCUSABLE NOT_TOUCHABLE LAYOUT_IN_SCREEN
      pfl=SHOW_FOR_ALL_USERS TRUSTED_OVERLAY}
    mHasSurface=false isReadyForDisplay()=false mWindowRemovalAllowed=false
    Frames: parent=[0,0][1080,2400] display=[0,0][1080,2400] frame=[402,848][678,1552] last=[402,848][678,1552]
  Window #4 Window{73dd1fa u0 NotificationShade}:
    mOwnerUid=10199 showForAllUsers=true package=com.android.systemui appop=NONE
    mAttrs={(0,0)(fillxfill) gr=TOP CENTER_VERTICAL ty=NOTIFICATION_SHADE fmt=TRANSLUCENT
      fl=TOUCHABLE_WHEN_WAKING ALT_FOCUSABLE_IM WATCH_OUTSIDE_TOUCH
      pfl=OPTIMIZE_MEASURE}
    mToken=WindowToken{ad872fc type=2040 android.os.BinderProxy@a6c89d0}
    mHasSurface=true isReadyForDisplay()=true mWindowRemovalAllowed=false
    Frames: parent=[0,0][1080,2400] display=[0,0][1080,2400] frame=[0,0][1080,2400] last=[0,0][1080,2400]

 mSnapshotEnabled=true frame=[9,9][9,9]
";

    // By Android 8.0's source (`WindowState.dump`, `WindowManager.LayoutParams`).
    const OLD: &str = "\
WINDOW MANAGER WINDOWS (dumpsys window windows)
  Window #0 Window{a1b2c3 u0 Toast}:
    mDisplayId=0 mSession=Session{1 2:u0a10013} mClient=android.os.BinderProxy@4
    mOwnerUid=10013 mShowToOwnerOnly=true package=com.example.other appop=TOAST_WINDOW
    mAttrs=WM.LayoutParams{(0,64)(wrapxwrap) gr=#51 sim=#20 ty=2005 fl=#1000098 fmt=-3 wanim=0x1030004}
    Requested w=300 h=80 mLayoutSeq=71
    mHasSurface=true mShownPosition=[0,0] isReadyForDisplay()=true hasSavedSurface()=false mWindowRemovalAllowed=false
    mFrame=[90,500][230,580] last=[90,500][230,580]
    Frames: containing=[0,0][320,640] parent=[0,0][320,640]
  Window #1 Window{d4e5f6 u0 InputMethod}:
    mDisplayId=0 mSession=Session{3 4:u0a10020} mClient=android.os.BinderProxy@5
    mOwnerUid=10020 mShowToOwnerOnly=true package=com.example.keyboard appop=NONE
    mAttrs=WM.LayoutParams{(0,0)(fillxfill) gr=#50 sim=#120 ty=2011 fl=#81800108 fmt=-2 wanim=0x1030056}
    mGivenContentInsets=[0,347][0,0] mGivenVisibleInsets=[0,347][0,0]
    mTouchableInsets=3 mGivenInsetsPending=false
    touchable region=SkRegion((0,347,320,592))
    mHasSurface=true mShownPosition=[0,0] isReadyForDisplay()=true hasSavedSurface()=false mWindowRemovalAllowed=false
    mFrame=[0,24][320,592] last=[0,24][320,592]
  Window #2 Window{77aa88 u0 com.example.app/com.example.app.Main}:
    mOwnerUid=10030 mShowToOwnerOnly=true package=com.example.app appop=NONE
    mAttrs=WM.LayoutParams{(0,0)(fillxfill) sim=#110 ty=1 fl=#81810100}
    mHasSurface=true mShownPosition=[0,0] isReadyForDisplay()=true hasSavedSurface()=false mWindowRemovalAllowed=false
    mFrame=[0,0][320,640] last=[0,0][320,640]

  mGlobalConfiguration={1.0}
  mCurrentFocus=Window{77aa88 u0 com.example.app/com.example.app.Main}
  mFocusedApp=AppWindowToken{1f token=Token{2e ActivityRecord{3d u0 com.example.app/.Main t7}}}
";

    #[test]
    fn the_windows_that_are_shown_are_told_with_their_bounds() {
        assert_eq!(
            told(NEW, Device::Emulator),
            "\
mCurrentFocus=Window{73dd1fa u0 NotificationShade}
mFocusedApp=ActivityRecord{45312598 u0 com.example/.Main t2}
the keyboard's window is not shown
1 windows shown, of 2
  Window{73dd1fa u0 NotificationShade} package=com.android.systemui ty=NOTIFICATION_SHADE \
frame=[0,0][1080,2400] fl=TOUCHABLE_WHEN_WAKING ALT_FOCUSABLE_IM WATCH_OUTSIDE_TOUCH"
        );
    }

    #[test]
    fn android_8_writes_the_same_in_other_words() {
        assert_eq!(
            told(OLD, Device::Emulator),
            "\
mCurrentFocus=Window{77aa88 u0 com.example.app/com.example.app.Main}
mFocusedApp=AppWindowToken{1f token=Token{2e ActivityRecord{3d u0 com.example.app/.Main t7}}}
the keyboard's window is shown: frame=[0,24][320,592] region=SkRegion((0,347,320,592))
3 windows shown, of 3
  Window{a1b2c3 u0 Toast} package=com.example.other ty=2005 frame=[90,500][230,580] fl=#1000098
  Window{d4e5f6 u0 InputMethod} package=com.example.keyboard ty=2011 frame=[0,24][320,592] \
fl=#81800108
  Window{77aa88 u0 com.example.app/com.example.app.Main} package=com.example.app ty=1 \
frame=[0,0][320,640] fl=#81810100"
        );
    }

    #[test]
    fn of_a_persons_device_only_our_windows_are_told() {
        assert_eq!(
            told(OLD, Device::Persons { ours: "com.example.app" }),
            "\
mCurrentFocus=ours
mFocusedApp=ours
the keyboard's window is shown
1 windows of ours shown
  ty=1 frame=[0,0][320,640] fl=#81810100"
        );
        let keyboard = OLD.replace("mCurrentFocus=Window{77aa88", "mCurrentFocus=Window{d4e5f6");
        let told_of_it = told(&keyboard, Device::Persons { ours: "com.example.app" });
        assert!(told_of_it.starts_with("mCurrentFocus=the keyboard's\n"), "{told_of_it}");
        let none = told("  mCurrentFocus=null\n", Device::Persons { ours: "com.example.app" });
        assert!(none.starts_with("mCurrentFocus=nothing\n"), "{none}");
    }

    // Also where nobody said which package is ours, and where a package only
    // begins as ours does.
    #[test]
    fn no_other_programs_name_is_told_of_a_persons_device() {
        for dump in [NEW, OLD] {
            for ours in ["com.example.another", "", "com"] {
                assert_eq!(
                    told(dump, Device::Persons { ours }),
                    format!(
                        "\
mCurrentFocus=another program's
mFocusedApp=another program's
the keyboard's window is {}
0 windows of ours shown",
                        if dump == OLD { "shown" } else { "not shown" }
                    )
                );
            }
        }
    }

    // The words of Android 8 by its source (`InputDispatcher.cpp`), those of
    // Android 17 as it wrote them.
    const LOG: &str = "\
--------- beginning of main
         1798780124.100   615   722 W InputDispatcher: Permission denied: injecting event from pid 9 uid 10030 to window Window{1 u0 Early} owned by uid 10013
         1798780200.500   615   722 W InputDispatcher: Permission denied: injecting event from pid 9 uid 10030 to window Window{2 u0 InputMethod} owned by uid 10020
         1798780200.501   615   722 W InputDispatcher: channel 'x' ~ Consumer closed input channel or an error occurred.  events=0x9
         1798780300.000   615   722 W InputDispatcher: Dropping injected touch event: Injected event targeted at uid 10030 would be dispatched to window '3 NotificationShade' owned by uid 10199.
";

    #[test]
    fn what_the_system_wrote_at_this_refusal_is_told() {
        assert_eq!(
            refusal(LOG, &(1_798_780_200_499..=1_798_780_200_502)).as_deref(),
            Some(
                "Permission denied: injecting event from pid 9 uid 10030 to window \
                 Window{2 u0 InputMethod} owned by uid 10020"
            )
        );
        assert_eq!(
            refusal(LOG, &(1_798_780_300_000..=1_798_780_300_000)).as_deref(),
            Some(
                "Dropping injected touch event: Injected event targeted at uid 10030 would be \
                 dispatched to window '3 NotificationShade' owned by uid 10199."
            )
        );
    }

    // The suite's first touches are refused too, until its window is there.
    // A clock that was set back leaves older lines with a later time.
    #[test]
    fn an_earlier_refusal_is_not_taken_for_this_one() {
        for during in [
            1_798_780_124_101..=1_798_780_200_499,
            1_798_780_200_501..=1_798_780_299_999,
            1_798_780_300_001..=1_798_780_400_000,
            1_798_780_000_000..=1_798_780_100_000,
        ] {
            assert_eq!(refusal(LOG, &during), None, "{during:?}");
        }
        assert_eq!(refusal("", &(0..=u128::MAX)), None);
    }

    // Cut down from what Android 17 says.
    const INPUT: &str = "\
  mInputShown=false
      mFallbackInputConnection=RemoteInputConnectionImpl{mServedView=com.example.other.Note{1 VFE}}
     reason=SHOW_SOFT_INPUT PHASE_CLIENT_VIEW_SERVED
     reason=HIDE_SOFT_INPUT PHASE_IME_NOTIFY_IME_VISIBILITY_CHANGED
";

    #[test]
    fn why_no_keyboard_came_names_no_program_of_a_persons_device() {
        let set = "com.example.keyboard/.Keys\n";
        assert_eq!(
            about_the_keyboard(set, OLD, INPUT, Device::Emulator),
            "default_input_method com.example.keyboard/.Keys; \
             mCurrentFocus=Window{77aa88 u0 com.example.app/com.example.app.Main}; \
             mInputShown=false; \
             mFallbackInputConnection=RemoteInputConnectionImpl{mServedView=com.example.other.Note{1 VFE}}; \
             reason=HIDE_SOFT_INPUT PHASE_IME_NOTIFY_IME_VISIBILITY_CHANGED after \
             reason=SHOW_SOFT_INPUT PHASE_CLIENT_VIEW_SERVED"
        );
        assert_eq!(
            about_the_keyboard(set, OLD, INPUT, Device::Persons { ours: "com.example.app" }),
            "a keyboard is set; mCurrentFocus=ours; it is not shown; a view is served; \
             reason=HIDE_SOFT_INPUT after reason=SHOW_SOFT_INPUT"
        );
        let (shown, none) = ("mInputShown=true\nmServedView=null", Device::Persons { ours: "" });
        assert_eq!(
            about_the_keyboard("null\n", NEW, shown, none),
            "no keyboard is set; mCurrentFocus=another program's; it is shown; no view is served; "
        );
    }

    // The keyboard's window that took a touch in CI on Android 8, after the
    // system said that no keyboard was shown: its name, kind, flags, bounds and
    // region are from that failure, the rest of the line by Android 8's source.
    const TOUCHES: &str = "\
Input Dispatcher State:
  FocusedWindow: name='Window{c49e903 u0 com.example.app/com.example.app.Main}'
  Windows:
    1: name='Window{e6ab46a u0 InputMethod}', displayId=0, paused=false, hasFocus=false, hasWallpaper=false, visible=true, canReceiveKeys=false, flags=0x00800108, type=0x000007db, layer=141000, frame=[0,24][320,640], scale=1.000000, touchableRegion=[0,391][320,640], inputFeatures=0x00000000, ownerPid=1811, ownerUid=10056, dispatchingTimeout=5000.000ms
    2: name='Window{c49e903 u0 com.example.app/com.example.app.Main}', displayId=0, paused=false, hasFocus=true, hasWallpaper=false, visible=true, canReceiveKeys=true, flags=0x81810100, type=0x00000001, layer=21005, frame=[0,0][320,640], scale=1.000000, touchableRegion=[0,0][320,640], inputFeatures=0x00000000, ownerPid=5276, ownerUid=10077, dispatchingTimeout=5000.000ms
";

    #[test]
    fn a_keyboard_that_has_not_gone_yet_takes_touches() {
        assert!(touches_reach_the_keyboard(TOUCHES), "it stands");
        // On its way out it takes none there, though it is still seen.
        let gone = TOUCHES
            .replace("InputMethod}', displayId=0", "InputMethod EXITING}', displayId=0")
            .replacen("visible=true", "visible=false", 1);
        assert!(!touches_reach_the_keyboard(&gone), "it goes");
        let before = format!("{gone}\nInput Dispatcher State at time of last ANR:\n{TOUCHES}");
        assert!(!touches_reach_the_keyboard(&before), "it took them then");
        assert!(!touches_reach_the_keyboard(&TOUCHES.replace("InputMethod", "Toast")), "another");
        assert!(!touches_reach_the_keyboard(""), "nothing is said");
        // As Android 17 wrote it of a keyboard that had gone.
        let newer = "      6: name=1aad0f2 InputMethod, id=114, displayId=0, \
                     inputConfig=NOT_VISIBLE | NOT_FOCUSABLE | TRUSTED_OVERLAY, alpha=1, \
                     frame=[0,120][1080,2199], globalScale=1, applicationInfo.name=, \
                     applicationInfo.token=<null>, touchableRegion=[0,1244][1080,2199]";
        assert!(!touches_reach_the_keyboard(newer), "it has gone");
        assert!(touches_reach_the_keyboard(&newer.replace("NOT_VISIBLE | ", "")), "it stands");
    }

    #[test]
    fn of_a_persons_configuration_only_the_keys_are_told() {
        // As Android 17 says it, with a second language.
        let said = "abi: arm64-v8a\nconfig: mcc310-mnc260-en-rUS,b+sr+Latn-ldltr-sw411dp-port-\
                    notnight-420dpi-finger-keysexposed-qwerty-navhidden-nonav-2400x1080-v37\n";
        let persons = Device::Persons { ours: "com.example.app" };
        assert_eq!(config(said, Device::Emulator), said.lines().nth(1).unwrap_or_default());
        assert_eq!(config(said, persons), "config: keysexposed-qwerty-navhidden-nonav");
        for device in [Device::Emulator, persons] {
            assert_eq!(config("", device), "no config:");
        }
    }

    #[test]
    fn of_a_persons_tasks_only_ours_are_named() {
        let list = "\
RootTask id=1 bounds=[0,0][320,640] displayId=0 userId=0
  taskId=7: com.example.app/com.example.app.Main bounds=[0,0][320,640] userId=0 visible=true topActivity=ComponentInfo{com.example.app/com.example.app.Main}
  taskId=8: com.example.app/com.example.app.Main bounds=[0,0][320,640] userId=0 visible=false topActivity=ComponentInfo{com.example.other/.Secret}
  taskId=9: com.example.other/.Secret bounds=[0,0][320,640] userId=0 visible=false
  taskId=10: unknown bounds=[0,0][320,640] userId=0 visible=false
";
        let all: Vec<&str> = list.lines().skip(1).collect();
        assert_eq!(tasks(list, Device::Emulator), all);
        let other = "another program's bounds=[0,0][320,640] visible=false";
        assert_eq!(
            tasks(list, Device::Persons { ours: "com.example.app" }),
            [all[0], other, other, other]
        );
    }

    #[test]
    fn a_device_that_says_nothing_is_said_to() {
        let nothing = "\
mCurrentFocus=? (not told)\nmFocusedApp=? (not told)\nthe keyboard's window is not shown\n0 windows";
        assert_eq!(told("", Device::Emulator), format!("{nothing} shown, of 0"));
        assert_eq!(told("", Device::Persons { ours: "" }), format!("{nothing} of ours shown"));
    }
}
