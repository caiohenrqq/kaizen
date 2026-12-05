use std::time::{Duration, SystemTime, UNIX_EPOCH};

const UNIX_DAY: u64 = days_before_year(1970);
const SECONDS_PER_DAY: u64 = 86_400;

pub(crate) fn since_epoch() -> Result<Duration, String> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| format!("cannot determine today's date: {error}"))
}

pub(crate) fn today() -> Result<u64, String> {
    Ok(UNIX_DAY + since_epoch()?.as_secs() / SECONDS_PER_DAY)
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
