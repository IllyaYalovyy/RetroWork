//! Amounts and ages in words.

/// `count` with its noun, which is in the plural unless it is one, such as
/// `1 file` or `1,204 matches`.
pub fn counted(count: usize, noun: &str) -> String {
    let mut number = count.to_string();
    let digits = number.len();
    for behind in (3..digits).step_by(3) {
        number.insert(digits - behind, ',');
    }
    let plural = match noun {
        _ if count == 1 => "",
        noun if noun.ends_with("ch") => "es",
        _ => "s",
    };
    format!("{number} {noun}{plural}")
}

/// An amount of `bytes`, in whole MiB if it is as much.
pub fn size(bytes: u64) -> String {
    match bytes >> 20 {
        0 => counted(bytes as usize, "byte"),
        mebibytes => format!("{mebibytes} MiB"),
    }
}

/// How many `seconds` ago something was, in the largest unit that says it well,
/// such as `3 days ago`.
pub fn ago(seconds: i64) -> String {
    const MINUTE: usize = 60;
    const HOUR: usize = 60 * MINUTE;
    const DAY: usize = 24 * HOUR;
    let seconds = usize::try_from(seconds).unwrap_or_default();
    let (count, unit) = match seconds {
        ..MINUTE => return "just now".into(),
        MINUTE..HOUR => (seconds / MINUTE, "minute"),
        HOUR..DAY => (seconds / HOUR, "hour"),
        _ => match seconds / DAY {
            days @ ..14 => (days, "day"),
            days @ 14..61 => (days / 7, "week"),
            days @ 61..730 => (days * 12 / 365, "month"),
            days => (days / 365, "year"),
        },
    };
    format!("{} ago", counted(count, unit))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn amounts_have_their_noun_in_the_plural_unless_it_is_one() {
        let told = [(0, "file"), (1, "match"), (2, "match"), (1_204, "line")];
        assert_eq!(
            told.map(|(count, noun)| counted(count, noun)),
            ["0 files", "1 match", "2 matches", "1,204 lines"]
        );
        assert_eq!(size(1_023_567), "1,023,567 bytes");
        assert_eq!(size(4 << 20), "4 MiB");
    }

    #[test]
    fn times_are_told_in_the_unit_that_fits() {
        const DAY: i64 = 86_400;
        let told = [-5, 59, 60, 7_300, DAY, 20 * DAY, 100 * DAY, 800 * DAY].map(ago);
        assert_eq!(
            told,
            [
                "just now",
                "just now",
                "1 minute ago",
                "2 hours ago",
                "1 day ago",
                "2 weeks ago",
                "3 months ago",
                "2 years ago",
            ]
        );
    }
}
