use std::time::{Duration, SystemTime, UNIX_EPOCH};

const UNIX_DAY: u64 = days_before_year(1970);
const SECONDS_PER_DAY: u64 = 86_400;
pub(crate) const MILLIS_PER_DAY: u64 = SECONDS_PER_DAY * 1000;

pub(crate) fn since_epoch() -> Result<Duration, String> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| format!("cannot determine today's date: {error}"))
}

pub(crate) fn today() -> Result<u64, String> {
    Ok(UNIX_DAY + since_epoch()?.as_secs() / SECONDS_PER_DAY)
}

pub(crate) fn day_from_millis(timestamp: u64) -> u64 {
    UNIX_DAY + timestamp / MILLIS_PER_DAY
}

pub(crate) fn millis_at_day(day: u64) -> u64 {
    day.saturating_sub(UNIX_DAY) * MILLIS_PER_DAY
}

pub(crate) fn parse_utc_time(stamp: &str) -> Option<u64> {
    let (day, time) = stamp.strip_suffix('Z')?.split_once('T')?;
    let day = parse_day(day)?;
    let (hour, time) = time.split_once(':')?;
    let (minute, second) = time.split_once(':')?;
    let hour = u64::from(decimal(hour, 2)?);
    let minute = u64::from(decimal(minute, 2)?);
    let (second, fraction) = second.split_once('.').unwrap_or((second, ""));
    let second = u64::from(decimal(second, 2)?);
    if !fraction.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let millis = fraction
        .bytes()
        .chain(std::iter::repeat(b'0'))
        .take(3)
        .fold(0, |value, digit| value * 10 + u64::from(digit - b'0'));
    (day >= UNIX_DAY && hour < 24 && minute < 60 && second < 60)
        .then(|| millis_at_day(day) + (hour * 3600 + minute * 60 + second) * 1000 + millis)
}

pub(crate) fn parse_day(date: &str) -> Option<u64> {
    let (year, rest) = date.split_once('-')?;
    let (month, day) = rest.split_once('-')?;
    let year = decimal(year, 4)?.into();
    let month = usize::from(decimal(month, 2)?.checked_sub(1)?);
    let day = u64::from(decimal(day, 2)?);
    let month_lengths = month_lengths(year);
    if year == 0 || day == 0 || day > *month_lengths.get(month)? {
        return None;
    }
    Some(days_before_year(year) + month_lengths[..month].iter().sum::<u64>() + day - 1)
}

fn decimal(value: &str, digits: usize) -> Option<u16> {
    if value.len() != digits || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    value.parse().ok()
}

const fn days_before_year(year: u64) -> u64 {
    let complete_years = year - 1;
    365 * complete_years + complete_years / 4 - complete_years / 100 + complete_years / 400
}

fn month_lengths(year: u64) -> [u64; 12] {
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    [
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ]
}

pub(crate) fn monday(day: u64) -> u64 {
    // The ordinal starts on Monday, 0001-01-01.
    day - day % 7
}

pub(crate) fn iso_week(day: u64) -> String {
    // The Thursday determines the ISO week-year.
    let monday = monday(day);
    let year = year_of(monday + 3);
    let week = (monday + 3 - days_before_year(year)) / 7 + 1;
    format!("{year:04}-W{week:02}")
}

pub(crate) fn iso_date(day: u64) -> String {
    let (year, month, day) = calendar(day);
    format!("{year:04}-{:02}-{day:02}", month + 1)
}

pub(crate) fn after_months(day: u64, months: usize) -> u64 {
    let (year, month, day) = calendar(day);
    let month = month + months;
    let year = year + (month / 12) as u64;
    let month = month % 12;
    let lengths = month_lengths(year);
    days_before_year(year) + lengths[..month].iter().sum::<u64>() + day.min(lengths[month]) - 1
}

fn calendar(day: u64) -> (u64, usize, u64) {
    let year = year_of(day);
    let mut offset = day - days_before_year(year);
    let mut month = 0;
    for length in month_lengths(year) {
        if offset < length {
            break;
        }
        offset -= length;
        month += 1;
    }
    (year, month, offset + 1)
}

fn year_of(day: u64) -> u64 {
    // A Gregorian 400-year cycle has exactly 146,097 days.
    let mut year = 1 + day / 146_097 * 400 + day % 146_097 / 366;
    while day >= days_before_year(year + 1) {
        year += 1;
    }
    year
}

#[cfg(test)]
mod tests {
    use super::{day_from_millis, iso_date, iso_week, monday, parse_day};

    #[test]
    fn iso_weeks_follow_the_thursday_across_year_boundaries() {
        for (date, week, start) in [
            ("2018-12-31", "2019-W01", "2018-12-31"),
            ("2020-12-28", "2020-W53", "2020-12-28"),
            ("2021-01-03", "2020-W53", "2020-12-28"),
            ("2021-01-04", "2021-W01", "2021-01-04"),
            ("2022-01-01", "2021-W52", "2021-12-27"),
            ("2000-02-29", "2000-W09", "2000-02-28"),
            ("1970-01-01", "1970-W01", "1969-12-29"),
        ] {
            let day = parse_day(date).unwrap();
            assert_eq!(iso_week(day), week);
            assert_eq!(iso_date(monday(day)), start);
            assert_eq!(iso_date(day), date);
        }
        assert_eq!(day_from_millis(0), parse_day("1970-01-01").unwrap());
    }
}
