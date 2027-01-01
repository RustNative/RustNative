//! What the device suite says when Android refuses a touch: which windows the
//! device shows, read out of `dumpsys window -a`, and what the system wrote
//! at the refusal, read out of `logcat`.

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
        let before = told.len();
        for value in dump.lines().filter_map(|line| line.trim().strip_prefix(word)) {
            let line = match device {
                Device::Emulator => format!("{word}{value}"),
                Device::Persons { ours } => format!("{word}{}", whose(value, &windows, ours)),
            };
            if !told.contains(&line) {
                told.push(line);
            }
        }
        if told.len() == before {
            told.push(format!("{word}? (not told)"));
        }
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
    use super::{Device, refusal, told};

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

    #[test]
    fn a_device_that_says_nothing_is_said_to() {
        let nothing = "\
mCurrentFocus=? (not told)\nmFocusedApp=? (not told)\nthe keyboard's window is not shown\n0 windows";
        assert_eq!(told("", Device::Emulator), format!("{nothing} shown, of 0"));
        assert_eq!(told("", Device::Persons { ours: "" }), format!("{nothing} of ours shown"));
    }
}
