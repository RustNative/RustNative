# Accessibility on Android

The portable accessibility model (`docs/accessibility.md`) reaches
TalkBack, Switch Access, Voice Access, and every other accessibility
service as the `AccessibilityNodeInfo` tree. Each realized view carries an
`AccessibilityDelegate` the backend drives from the portable
`AccessibilityTree` after every render, for what changed only; a canvas's
virtual elements are virtual views of an `AccessibilityNodeProvider`.

| Portable | Android |
|---|---|
| role | the class name services read (`android.widget.Button`, `CheckBox`, `SeekBar`, `ProgressBar`, `EditText`, `ImageView`, `TabWidget`, …), or a role description where no widget class says it |
| name, description | `contentDescription` (when it is not the visible text), hint text |
| range value | `RangeInfo`, with `ACTION_SET_PROGRESS` and scroll forward/backward |
| text value | `stateDescription` (API 30+) |
| checked, selected, expanded, busy, required | checkable/checked, selected, expand/collapse actions, the state description |
| heading | `setHeading` (API 28+) |
| read-only | not editable |
| position in set | `CollectionItemInfo` |
| level in a tree | not told: `AccessibilityNodeInfo` has no place for it |
| labelled-by | `setLabeledBy` |
| automation id | `setViewIdResourceName`, the node's key (what UI Automator and Espresso find it by) |
| live region | an announcement when what it says (value, else name, else the text in it) changes or it appears; polite ones at most three at a time and once a second, and not one that comes with its container or as a row of a virtual list; assertive ones each at most once a second (`LiveAnnouncements`); the first assertive one of a render interrupts what the service is saying, an earlier assertive one too. Not `accessibilityLiveRegion`, which has the service speak every change |
| hidden | `IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS` |
| virtual elements | an `AccessibilityNodeProvider`'s virtual views, explored by touch; each keeps its id while its key is there, and an element inside another is found inside it |
| a masked text input | Android's password field: a service hears that it is one, not what it holds |
| actions a service performs | the native control's own action first (a `SeekBar` sets its progress), else `Event::AccessibilityAction` |

## Verified how

The device suite (`device_tests/accessibility.rs`) reads the application's
own window through `UiAutomation` — the same `AccessibilityNodeInfo`s
TalkBack reads — and compares roles, names, states, ranges, relations, and
virtual children with the portable tree; it performs actions as a service
does and checks they reach the component; and it runs again with TalkBack
itself started (`enabled_accessibility_services`), restoring the device's
setting afterwards. The automation connects with
`FLAG_DONT_SUPPRESS_ACCESSIBILITY_SERVICES`, so a running TalkBack is not
stopped while the suite reads.

On HyperOS, TalkBack's first start shows a tutorial over the application;
the suite reads the application's window by package rather than "the
active window", so the tutorial does not hide it.
