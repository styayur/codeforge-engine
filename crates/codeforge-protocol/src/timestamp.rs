use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use time::{Date, Month, OffsetDateTime, Time};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Timestamp {
    seconds: i64,
    // Leap seconds retain the preceding second with nanoseconds in 1_000_000_000..2_000_000_000.
    nanoseconds: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("invalid UTC timestamp")]
pub struct TimestampParseError;

impl Timestamp {
    pub fn now() -> Self {
        let now = OffsetDateTime::now_utc();
        Self {
            seconds: now.unix_timestamp(),
            nanoseconds: now.nanosecond(),
        }
    }

    pub fn to_rfc3339(&self) -> String {
        format!("{}+00:00", TimestampFormat(self, ""))
    }
}

impl FromStr for Timestamp {
    type Err = TimestampParseError;

    fn from_str(mut input: &str) -> Result<Self, Self::Err> {
        input = input.trim_start();
        let sign = if let Some(rest) = input.strip_prefix('-') {
            input = rest;
            -1
        } else if let Some(rest) = input.strip_prefix('+') {
            input = rest;
            1
        } else {
            0
        };
        let year = number(&mut input, if sign == 0 { 4 } else { usize::MAX }, false)?
            * if sign == -1 { -1 } else { 1 };
        if !(-262_143..=262_142).contains(&year) {
            return Err(TimestampParseError);
        }
        separator(&mut input, '-')?;
        let month = number(&mut input, 2, true)? as u8;
        separator(&mut input, '-')?;
        let day = number(&mut input, 2, true)? as u8;
        input = input
            .strip_prefix(['T', 't', ' '])
            .ok_or(TimestampParseError)?;
        let hour = number(&mut input, 2, true)? as u8;
        separator(&mut input, ':')?;
        let minute = number(&mut input, 2, true)? as u8;
        separator(&mut input, ':')?;
        let second = number(&mut input, 2, true)? as u8;
        if second > 60 {
            return Err(TimestampParseError);
        }
        let mut nanoseconds = 0;
        if let Some(rest) = input.strip_prefix('.') {
            let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
            if digits == 0 {
                return Err(TimestampParseError);
            }
            for (index, digit) in rest.bytes().take(digits.min(9)).enumerate() {
                nanoseconds += u32::from(digit - b'0') * 10u32.pow(8 - index as u32);
            }
            input = &rest[digits..];
        }
        let offset = offset(input.trim_start())?;
        let date = Date::from_calendar_date(
            year,
            Month::try_from(month).map_err(|_| TimestampParseError)?,
            day,
        )
        .map_err(|_| TimestampParseError)?;
        let clock =
            Time::from_hms(hour, minute, second.min(59)).map_err(|_| TimestampParseError)?;
        let seconds = date.with_time(clock).assume_utc().unix_timestamp() - i64::from(offset);
        let utc = OffsetDateTime::from_unix_timestamp(seconds).map_err(|_| TimestampParseError)?;
        if !(-262_143..=262_142).contains(&utc.year()) {
            return Err(TimestampParseError);
        }
        Ok(Self {
            seconds,
            nanoseconds: nanoseconds + if second == 60 { 1_000_000_000 } else { 0 },
        })
    }
}

fn number(input: &mut &str, width: usize, trim: bool) -> Result<i32, TimestampParseError> {
    if trim {
        *input = input.trim_start();
    }
    let digits = input
        .bytes()
        .take(width)
        .take_while(u8::is_ascii_digit)
        .count();
    let value = input[..digits].parse().map_err(|_| TimestampParseError)?;
    *input = &input[digits..];
    Ok(value)
}

fn separator(input: &mut &str, separator: char) -> Result<(), TimestampParseError> {
    *input = input
        .trim_start()
        .strip_prefix(separator)
        .ok_or(TimestampParseError)?;
    Ok(())
}

fn offset(mut input: &str) -> Result<i32, TimestampParseError> {
    if let Some(rest) = input.strip_prefix(['Z', 'z']) {
        return rest
            .trim()
            .is_empty()
            .then_some(0)
            .ok_or(TimestampParseError);
    }
    if input
        .get(..3)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("UTC"))
    {
        return input[3..]
            .trim()
            .is_empty()
            .then_some(0)
            .ok_or(TimestampParseError);
    }
    let negative = if let Some(rest) = input.strip_prefix(['-', '−']) {
        input = rest;
        true
    } else {
        input = input.strip_prefix('+').ok_or(TimestampParseError)?;
        false
    };
    let hours = offset_number(&mut input)?;
    input =
        input.trim_start_matches(|character: char| character == ':' || character.is_whitespace());
    let minutes = offset_number(&mut input)?;
    if hours > 23 || minutes > 59 || !input.trim().is_empty() {
        return Err(TimestampParseError);
    }
    let seconds = hours * 3600 + minutes * 60;
    Ok(if negative { -seconds } else { seconds })
}

fn offset_number(input: &mut &str) -> Result<i32, TimestampParseError> {
    let digits = input.get(..2).ok_or(TimestampParseError)?;
    if !digits.bytes().all(|digit| digit.is_ascii_digit()) {
        return Err(TimestampParseError);
    }
    let value = digits.parse().map_err(|_| TimestampParseError)?;
    *input = &input[2..];
    Ok(value)
}

struct TimestampFormat<'a>(&'a Timestamp, &'a str);

impl fmt::Display for TimestampFormat<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let date = OffsetDateTime::from_unix_timestamp(self.0.seconds).map_err(|_| fmt::Error)?;
        let year = date.year();
        if (0..=9999).contains(&year) {
            write!(formatter, "{year:04}")?;
        } else {
            write!(formatter, "{year:+05}")?;
        }
        let leap = self.0.nanoseconds >= 1_000_000_000;
        write!(
            formatter,
            "-{:02}-{:02}T{:02}:{:02}:{:02}",
            u8::from(date.month()),
            date.day(),
            date.hour(),
            date.minute(),
            date.second() + u8::from(leap),
        )?;
        let fraction = self.0.nanoseconds % 1_000_000_000;
        if fraction != 0 {
            if fraction.is_multiple_of(1_000_000) {
                write!(formatter, ".{:03}", fraction / 1_000_000)?;
            } else if fraction.is_multiple_of(1_000) {
                write!(formatter, ".{:06}", fraction / 1_000)?;
            } else {
                write!(formatter, ".{fraction:09}")?;
            }
        }
        formatter.write_str(self.1)
    }
}

impl Serialize for Timestamp {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&TimestampFormat(self, "Z"))
    }
}

impl<'de> Deserialize<'de> for Timestamp {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct TimestampVisitor;
        impl de::Visitor<'_> for TimestampVisitor {
            type Value = Timestamp;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an RFC 3339 date and time string")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<Timestamp, E> {
                value.parse().map_err(E::custom)
            }
        }
        deserializer.deserialize_str(TimestampVisitor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{DateTime, Utc};

    #[test]
    fn legacy_timestamp_spellings_match_chrono_without_losing_leap_seconds() {
        for input in [
            "2026-12-16T12:34:56Z",
            "2026-12-16t12:34:56z",
            "2026-12-16 12:34:56 UTC",
            "2026-1-6T2:4:6+0800",
            " 2026 - 1 - 6T 2 : 4 : 6 +08 : 00 ",
            "2026-12-16T12:34:56−05:00",
            "2026-12-16T12:34:56.123456789999Z",
            "2016-12-31T23:59:60.12Z",
            "2017-01-01T07:59:60.123456789+08:00",
            "2026-12-16T12:34:60.1Z",
            "-0001-01-01T00:00:00Z",
            "+10000-01-01T00:00:00Z",
            "-262143-01-01T00:00:00Z",
            "+262142-12-31T23:59:59.999999999Z",
            "2026-12-16X12:34:56Z",
            "2026-12-16T24:00:00Z",
            "2026-02-29T12:34:56Z",
            "2026-12-16T12:34:61Z",
            "2026-12-16T12:34:56+00:60",
            "2026-12-16T12:34:56+24:00",
            "2026-12-16T12:34:56.Z",
            "2026-12-16T12:34:56Z junk",
            "2026-12-16T12:34:56+08",
            "10000-01-01T00:00:00Z",
            "+262143-01-01T00:00:00Z",
            "-262144-12-31T23:59:59Z",
            "2026-12-16T12:34:56時",
            "",
            "2026-12-16T12:34:56+時",
        ] {
            let old = serde_json::from_value::<DateTime<Utc>>(serde_json::json!(input));
            let new = serde_json::from_value::<Timestamp>(serde_json::json!(input));
            assert_eq!(old.is_ok(), new.is_ok(), "input: {input}");
            if let (Ok(old), Ok(new)) = (old, new) {
                assert_eq!(
                    serde_json::to_string(&old).unwrap(),
                    serde_json::to_string(&new).unwrap(),
                    "input: {input}"
                );
                assert_eq!(old.to_rfc3339(), new.to_rfc3339(), "input: {input}");
            }
        }
    }

    #[test]
    fn legacy_calendar_offsets_and_precision_match_chrono() {
        for year in [
            "-262143", "-10000", "-0001", "0000", "0001", "2000", "2026", "9999", "+10000",
            "+262142",
        ] {
            for date in ["01-01", "02-29", "12-31"] {
                for clock in ["00:00:00", "12:34:56", "23:59:60"] {
                    for fraction in ["", ".0", ".1", ".12", ".1234", ".1234567", ".123456789999"] {
                        for offset in ["Z", "+08:00", "-05:30", "+23:59", "-23:59"] {
                            let input = format!("{year}-{date}T{clock}{fraction}{offset}");
                            let old =
                                serde_json::from_value::<DateTime<Utc>>(serde_json::json!(input));
                            let new = serde_json::from_value::<Timestamp>(serde_json::json!(input));
                            assert_eq!(old.is_ok(), new.is_ok(), "input: {input}");
                            if let (Ok(old), Ok(new)) = (old, new) {
                                assert_eq!(
                                    serde_json::to_string(&old).unwrap(),
                                    serde_json::to_string(&new).unwrap(),
                                    "input: {input}"
                                );
                                assert_eq!(old.to_rfc3339(), new.to_rfc3339(), "input: {input}");
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn timestamp_order_retains_nanoseconds_and_the_leap_second() {
        let inputs = [
            "2016-12-31T23:59:59.999999999Z",
            "2016-12-31T23:59:60Z",
            "2016-12-31T23:59:60.000000001Z",
            "2016-12-31T23:59:60.999999999Z",
            "2017-01-01T00:00:00Z",
        ];
        let timestamps: Vec<Timestamp> =
            inputs.iter().map(|input| input.parse().unwrap()).collect();
        assert!(timestamps.windows(2).all(|pair| pair[0] < pair[1]));
        assert_eq!(
            timestamps[2],
            "2017-01-01T07:59:60.000000001+08:00".parse().unwrap()
        );
    }

    #[test]
    fn snapshot_default_uses_a_bounded_utc_clock() {
        let before = Timestamp::now();
        let snapshot = crate::ToolchainSnapshot::default();
        let after = Timestamp::now();
        assert!((before..=after).contains(&snapshot.captured_at));
        assert!(
            serde_json::to_value(snapshot).unwrap()["captured_at"]
                .as_str()
                .unwrap()
                .ends_with('Z')
        );
    }
}
