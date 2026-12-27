//! How the device suite puts back what it changes on somebody's phone
//! (L6-F48), decided from what the device answered.

/// The command that puts setting `key` of `table` back, from what
/// `settings get` printed before it was changed. `None` when it printed
/// nothing: the device did not answer, and what is not known must not be
/// changed.
///
/// A setting that is there and empty is an empty line. No shell reads the
/// suite's commands, so an empty value cannot be given to `settings put`:
/// it is removed here, and `tools/android-device-test.sh`, which saved it
/// too, puts it back at the end of the run.
pub(crate) fn setting(table: &str, key: &str, printed: &str) -> Option<String> {
    if printed.is_empty() {
        return None;
    }
    Some(match printed.trim() {
        "" | "null" => format!("settings delete {table} {key}"),
        value => format!("settings put {table} {key} {value}"),
    })
}

/// The command that puts night mode back, from what `cmd uimode night`
/// printed: `Night mode: ` and the word the same command takes (`yes`,
/// `no`, `auto`, `custom_schedule`, …). `None` when it printed no such line.
pub(crate) fn night(printed: &str) -> Option<String> {
    let word = printed.trim().strip_prefix("Night mode: ")?;
    Some(format!("cmd uimode night {word}"))
}

#[cfg(test)]
mod tests {
    use super::{night, setting};

    #[test]
    fn a_device_that_does_not_answer_is_not_one_without_the_setting() {
        assert_eq!(setting("system", "font_scale", ""), None);
        let delete = Some("settings delete system font_scale".to_owned());
        assert_eq!(setting("system", "font_scale", "null\n"), delete);
        assert_eq!(setting("system", "font_scale", "\n"), delete);
        assert_eq!(
            setting("system", "font_scale", "1.15\n").as_deref(),
            Some("settings put system font_scale 1.15")
        );
    }

    #[test]
    fn a_schedule_of_the_persons_own_is_put_back_too() {
        for word in ["yes", "no", "auto", "custom", "custom_schedule", "custom_bedtime"] {
            assert_eq!(
                night(&format!("Night mode: {word}\n")),
                Some(format!("cmd uimode night {word}"))
            );
        }
        assert_eq!(night(""), None);
        assert_eq!(night("Can't find service: uimode"), None);
    }
}
