//! Ages in words.

/// How many `seconds` ago something was, in the largest unit that says it well,
/// such as `3 days ago`.
pub fn ago(seconds: i64) -> String {
    const MINUTE: i64 = 60;
    const HOUR: i64 = 60 * MINUTE;
    const DAY: i64 = 24 * HOUR;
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
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} {unit}{plural} ago")
}

#[cfg(test)]
mod tests {
    use super::*;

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
