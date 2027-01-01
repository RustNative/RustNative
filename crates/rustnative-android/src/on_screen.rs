//! Which windows a device shows, for the device suite to say when Android
//! refuses a touch: read out of `dumpsys window -a`.

/// What has the focus, and each window that is shown, from the top: its name,
/// package, kind (`ty`, a number before Android 9), bounds and flags. One
/// without the focus is told too, as it may be what a touch falls on.
///
/// What Android does not say is left out, and a window of which it does not
/// say whether it is shown is told.
pub(crate) fn told(dump: &str) -> String {
    let mut told: Vec<String> = Vec::new();
    for word in ["mCurrentFocus=", "mFocusedApp="] {
        let before = told.len();
        for line in dump.lines().map(str::trim).filter(|line| line.starts_with(word)) {
            if !told.iter().any(|told| told == line) {
                told.push(line.to_owned());
            }
        }
        if told.len() == before {
            told.push(format!("{word}? (not told)"));
        }
    }
    let windows = windows(dump);
    let shown: Vec<&Shown> = windows.iter().filter(|window| !window.hidden).collect();
    told.push(format!("{} windows shown, of {}", shown.len(), windows.len()));
    told.extend(shown.iter().map(|window| window.said.concat()));
    told.join("\n")
}

/// One window of the dump.
struct Shown {
    hidden: bool,
    /// Its name, then its package, kind, bounds and flags.
    said: [String; 5],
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
            .and_then(|(_, name)| name.strip_prefix("Window{"));
        if let Some(name) = name {
            let name = format!("  Window{{{}", name.trim_end().trim_end_matches(':'));
            let known = windows.iter().any(|window| window.said[0] == name);
            within = (!known).then_some(indent);
            if !known {
                let said = [name, String::new(), String::new(), String::new(), String::new()];
                windows.push(Shown { hidden: false, said });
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
    fn read(&mut self, line: &str) {
        let mut words = line.split_whitespace().peekable();
        while let Some(word) = words.next() {
            self.hidden |= word == "isReadyForDisplay()=false";
            // `mFrame` until Android 9, `frame` among `Frames:` on newer ones.
            let word = word
                .strip_prefix('m')
                .filter(|_| word.starts_with("mFrame="))
                .map_or_else(|| word.to_owned(), |frame| frame.replacen("Frame", "frame", 1));
            let place = ["package=", "ty=", "frame=", "fl="]
                .iter()
                .position(|start| word.starts_with(start));
            let Some(said) = place.and_then(|place| self.said.get_mut(place + 1)) else {
                continue;
            };
            if !said.is_empty() {
                continue;
            }
            *said = format!(" {}", word.trim_end_matches('}'));
            // The flags by name, each a word, up to the next value.
            while let Some(flag) = words.next_if(|next| place == Some(3) && !next.contains('=')) {
                said.extend([" ", flag.trim_end_matches('}')]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::told;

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

  mGlobalConfiguration={1.0}
  mCurrentFocus=null
";

    #[test]
    fn the_windows_that_are_shown_are_told_with_their_bounds() {
        assert_eq!(
            told(NEW),
            "\
mCurrentFocus=Window{73dd1fa u0 NotificationShade}
mFocusedApp=ActivityRecord{45312598 u0 com.example/.Main t2}
1 windows shown, of 2
  Window{73dd1fa u0 NotificationShade} package=com.android.systemui ty=NOTIFICATION_SHADE \
frame=[0,0][1080,2400] fl=TOUCHABLE_WHEN_WAKING ALT_FOCUSABLE_IM WATCH_OUTSIDE_TOUCH"
        );
    }

    #[test]
    fn android_8_writes_the_same_in_other_words() {
        assert_eq!(
            told(OLD),
            "\
mCurrentFocus=null
mFocusedApp=? (not told)
1 windows shown, of 1
  Window{a1b2c3 u0 Toast} package=com.example.other ty=2005 frame=[90,500][230,580] fl=#1000098"
        );
    }

    #[test]
    fn a_device_that_says_nothing_is_said_to() {
        assert_eq!(
            told(""),
            "mCurrentFocus=? (not told)\nmFocusedApp=? (not told)\n0 windows shown, of 0"
        );
    }
}
