//! JavaScript behavior the original relied on: text lengths, white space and dates.
use chrono::{DateTime, Datelike, Local, NaiveDate, SecondsFormat, TimeZone, Utc};

/// `text.slice(0, max)`: JavaScript counts UTF-16 units.
pub fn head(text: &str, max: usize) -> &str {
    let mut units = 0;
    for (i, c) in text.char_indices() {
        units += c.len_utf16();
        if units > max {
            return &text[..i];
        }
    }
    text
}

pub fn len(text: &str) -> usize {
    text.chars().map(char::len_utf16).sum()
}

/// What `\s` and `trim()` mean in JavaScript.
pub fn is_space(c: char) -> bool {
    matches!(c, '\t'..='\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}')
}

pub fn trim(text: &str) -> &str {
    text.trim_matches(is_space)
}

pub fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(is_space).filter(|w| !w.is_empty())
}

pub fn iso(ms: i64) -> String {
    let Some(date) = DateTime::<Utc>::from_timestamp_millis(ms) else {
        return String::new();
    };
    let text = date.to_rfc3339_opts(SecondsFormat::Millis, true);
    match date.year() {
        0..=9999 => text,
        // Other years have a sign and six digits.
        year => format!("{}{:06}{}", if year < 0 { '-' } else { '+' }, year.abs(), &text[text.len() - 20..]),
    }
}

pub fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

/// `new Date(text).getTime()`. None is an invalid date.
/// The language leaves most date texts to the engine, so this follows V8's reader step by step (dateparser-inl.h).
pub fn parse_date(text: &str) -> Option<i64> {
    let mut scan = Scanner { tokens: tokens(text), at: 0 };
    let mut date = Date::default();
    let mut token = date.iso(&mut scan)?;
    while token.kind != Kind::End {
        date.read(token, &mut scan)?;
        token = scan.next();
    }
    date.time()
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Number,
    Symbol(char),
    Month,
    AmPm,
    Zone,
    /// The "T" between date and time.
    T,
    Word,
    Space,
    Other,
    End,
}

#[derive(Clone, Copy)]
struct Token {
    kind: Kind,
    value: i64,
    len: usize,
}

impl Token {
    fn is(self, symbol: char) -> bool {
        self.kind == Kind::Symbol(symbol)
    }

    fn sign(self) -> Option<i64> {
        match self.kind {
            Kind::Symbol('+') => Some(1),
            Kind::Symbol('-') => Some(-1),
            _ => None,
        }
    }

    /// A number written with exactly `len` digits.
    fn fixed(self, len: usize) -> bool {
        self.kind == Kind::Number && self.len == len
    }

    fn milliseconds(self) -> i64 {
        match self.len {
            1 => self.value * 100,
            2 => self.value * 10,
            3 => self.value,
            n => self.value / 10_i64.pow(n.min(9) as u32 - 3),
        }
    }
}

fn keyword(word: &str) -> (Kind, i64) {
    const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    let word = word.to_ascii_lowercase();
    if let Some(m) = word.get(..3).and_then(|w| MONTHS.iter().position(|m| *m == w)) {
        return (Kind::Month, m as i64 + 1);
    }
    match word.as_str() {
        "am" => (Kind::AmPm, 0),
        "pm" => (Kind::AmPm, 12),
        "ut" | "utc" | "z" | "gmt" => (Kind::Zone, 0),
        "edt" => (Kind::Zone, -4),
        "est" | "cdt" => (Kind::Zone, -5),
        "cst" | "mdt" => (Kind::Zone, -6),
        "mst" | "pdt" => (Kind::Zone, -7),
        "pst" => (Kind::Zone, -8),
        "t" => (Kind::T, 0),
        _ => (Kind::Word, 0),
    }
}

fn tokens(text: &str) -> Vec<Token> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        let run = |same: fn(char) -> bool| rest.find(|c| !same(c)).unwrap_or(rest.len());
        let (kind, value, len) = if c.is_ascii_digit() {
            let len = run(|c| c.is_ascii_digit());
            // V8 keeps nine digits and passes over the others.
            let digits = rest[..len].trim_start_matches('0');
            (Kind::Number, digits[..digits.len().min(9)].parse().unwrap_or(0), len)
        } else if c >= 'A' && !is_space(c) {
            // To V8 every character from "A" on belongs to a word, also "_" and other alphabets.
            let len = run(|c| c >= 'A' && !is_space(c));
            let (kind, value) = keyword(&rest[..len]);
            (kind, value, len)
        } else if is_space(c) {
            (Kind::Space, 0, c.len_utf8())
        } else if matches!(c, ':' | '-' | '+' | '.' | ')') {
            (Kind::Symbol(c), 0, 1)
        } else if c == '(' {
            // A remark in parentheses, which can hold others.
            let mut depth = 0;
            let end = rest.char_indices().find_map(|(i, c)| {
                depth += i32::from(c == '(') - i32::from(c == ')');
                (depth == 0).then_some(i + 1)
            });
            (Kind::Other, 0, end.unwrap_or(rest.len()))
        } else {
            (Kind::Other, 0, c.len_utf8())
        };
        out.push(Token { kind, value, len });
        rest = &rest[len..];
    }
    out
}

struct Scanner {
    tokens: Vec<Token>,
    at: usize,
}

impl Scanner {
    fn peek(&self) -> Token {
        self.tokens.get(self.at).copied().unwrap_or(Token {
            kind: Kind::End,
            value: 0,
            len: 0,
        })
    }

    fn next(&mut self) -> Token {
        let token = self.peek();
        self.at += 1;
        token
    }

    fn skip(&mut self, symbol: char) -> bool {
        let found = self.peek().is(symbol);
        self.at += usize::from(found);
        found
    }

    /// The next number if it has two digits and is in the range.
    fn two(&mut self, range: std::ops::RangeInclusive<i64>) -> Option<i64> {
        let token = self.peek();
        (token.fixed(2) && range.contains(&token.value)).then(|| self.next().value)
    }
}

/// What was read so far.
#[derive(Default)]
struct Date {
    day: Vec<i64>,
    month: Option<i64>,
    clock: Vec<i64>,
    /// 0 for AM, 12 for PM.
    half: Option<i64>,
    sign: Option<i64>,
    zone_hour: Option<i64>,
    zone_minute: Option<i64>,
    is_iso: bool,
    seen_number: bool,
}

impl Date {
    fn add_day(&mut self, n: i64) -> Option<()> {
        (self.day.len() < 3).then(|| self.day.push(n))
    }

    fn add_clock(&mut self, n: i64) -> Option<()> {
        (self.clock.len() < 4).then(|| self.clock.push(n))
    }

    fn set_zone(&mut self, hours: i64) {
        self.sign = Some(if hours < 0 { -1 } else { 1 });
        self.zone_hour = Some(hours.abs());
        self.zone_minute = Some(0);
    }

    /// The format of the standard, "2024-03-05T10:00:00.000Z". Returns the first token that is not part of it, for `read`;
    /// None is a date that is wrong after its "T".
    fn iso(&mut self, scan: &mut Scanner) -> Option<Token> {
        let first = scan.peek();
        if let Some(sign) = first.sign() {
            scan.next();
            let year = scan.peek();
            if !year.fixed(6) || (sign < 0 && year.value == 0) {
                // V8 has already passed the number of "-000000" when it gives the sign back.
                scan.at += usize::from(year.fixed(6));
                return Some(first);
            }
            self.day.push(sign * scan.next().value);
        } else if first.fixed(4) {
            self.day.push(scan.next().value);
        } else {
            return Some(scan.next());
        }
        self.seen_number = true;
        if scan.skip('-') {
            let Some(month) = scan.two(1..=12) else { return Some(scan.next()) };
            self.day.push(month);
            if scan.skip('-') {
                let Some(day) = scan.two(1..=31) else { return Some(scan.next()) };
                self.day.push(day);
            }
        }
        if scan.peek().kind == Kind::T {
            scan.next();
            self.iso_clock(scan)?;
        } else if scan.peek().kind != Kind::End {
            return Some(scan.next());
        } else {
            self.set_zone(0); // a date alone is UTC
        }
        self.is_iso = true;
        Some(scan.peek())
    }

    fn iso_clock(&mut self, scan: &mut Scanner) -> Option<()> {
        let hour = scan.two(0..=24)?;
        // 24:00 is the end of the day.
        let most = if hour == 24 { 0 } else { 59 };
        self.clock.push(hour);
        scan.skip(':').then_some(())?;
        self.clock.push(scan.two(0..=most)?);
        if scan.skip(':') {
            self.clock.push(scan.two(0..=most)?);
            if scan.skip('.') {
                let part = scan.next();
                (part.kind == Kind::Number && (hour < 24 || part.value == 0)).then_some(())?;
                self.clock.push(part.milliseconds());
            }
        }
        let zone = scan.peek();
        if let Some(sign) = zone.sign() {
            scan.next();
            let (h, m) = if scan.peek().fixed(4) {
                let n = scan.next().value;
                (n / 100, n % 100)
            } else {
                let h = scan.two(0..=23)?;
                scan.skip(':').then_some(())?;
                (h, scan.two(0..=59)?)
            };
            (h < 24 && m < 60).then_some(())?;
            (self.sign, self.zone_hour, self.zone_minute) = (Some(sign), Some(h), Some(m));
        } else if zone.kind == Kind::Zone && zone.len == 1 {
            scan.next();
            self.set_zone(0);
        }
        (scan.peek().kind == Kind::End).then_some(())
    }

    /// One token of any other format. None makes the date invalid.
    fn read(&mut self, token: Token, scan: &mut Scanner) -> Option<()> {
        let n = token.value;
        match token.kind {
            Kind::Number => {
                self.seen_number = true;
                let next_of_clock = match self.clock.len() {
                    1 | 2 => n < 60,
                    3 => n < 1000,
                    _ => false,
                };
                if scan.skip(':') {
                    if scan.skip(':') {
                        self.clock.is_empty().then_some(())?;
                        self.clock.extend([n, 0]);
                    } else {
                        self.add_clock(n)?;
                        scan.skip('.');
                    }
                } else if scan.peek().is('.') && next_of_clock {
                    scan.next();
                    self.clock.push(n);
                    let part = scan.next();
                    (part.kind == Kind::Number).then_some(())?;
                    self.end_clock(part.milliseconds());
                } else {
                    // A point after any other number is passed over.
                    scan.skip('.');
                    if self.zone_hour.is_some() && self.zone_minute.is_none() && n < 60 {
                        self.zone_minute = Some(n);
                    } else if next_of_clock {
                        self.end_clock(n);
                        let after = scan.peek();
                        let ends = matches!(after.kind, Kind::End | Kind::Space) || (after.kind == Kind::Zone && after.len == 1) || after.sign().is_some();
                        ends.then_some(())?;
                    } else {
                        self.add_day(n)?;
                        scan.skip('-');
                    }
                }
            }
            Kind::AmPm if !self.clock.is_empty() => self.half = Some(n),
            Kind::Month => {
                self.month = Some(n);
                scan.skip('-');
            }
            Kind::Zone if self.seen_number => self.set_zone(n),
            // Other words can only come before the first number, and not right before it.
            Kind::AmPm | Kind::Zone | Kind::T | Kind::Word => (!self.seen_number && scan.peek().kind != Kind::Number).then_some(())?,
            Kind::Symbol('+' | '-') if !self.clock.is_empty() || (self.zone_hour == Some(0) && self.zone_minute == Some(0)) => {
                self.sign = token.sign();
                let number = scan.peek();
                let (n, len) = if number.kind == Kind::Number {
                    (scan.next().value, number.len)
                } else {
                    (0, 0)
                };
                self.seen_number = true;
                (self.zone_hour, self.zone_minute) = match len {
                    _ if scan.peek().is(':') => (Some(n), None),
                    1 | 2 => (Some(n), Some(0)),
                    3 | 4 => (Some(n / 100), Some(n % 100)),
                    _ => return None,
                };
            }
            Kind::Symbol('+' | '-' | ')') if self.seen_number => return None,
            _ => {}
        }
        Some(())
    }

    /// The last part of the clock. V8 passes over one that is too many.
    fn end_clock(&mut self, n: i64) {
        self.clock.push(n);
        self.clock.resize(4, 0);
    }

    fn time(mut self) -> Option<i64> {
        if self.day.is_empty() {
            return None;
        }
        self.day.resize(3, 1);
        let is_day = |n: i64| (1..=31).contains(&n);
        let [a, b, c] = self.day[..] else { return None };
        let (year, month, day) = match self.month {
            None if self.is_iso || !is_day(a) => (a, b, c),
            None => (c, a, b),
            Some(m) if !is_day(a) => (a, m, b),
            Some(m) => (b, m, a),
        };
        let year = match year {
            0..50 if !self.is_iso => 2000 + year,
            50..100 if !self.is_iso => 1900 + year,
            _ => year,
        };
        self.clock.resize(4, 0);
        let [mut h, mi, s, ms] = self.clock[..] else { return None };
        if let Some(half) = self.half {
            (0..=12).contains(&h).then_some(())?;
            h = h % 12 + half;
        }
        let in_day = h < 24 && mi < 60 && s < 60 && ms < 1000;
        if !(1..=12).contains(&month) || !is_day(day) || !(in_day || (h == 24 && mi + s + ms == 0)) {
            return None;
        }
        // Like JavaScript, February 31 runs on into March.
        let date = NaiveDate::from_ymd_opt(i32::try_from(year).ok()?, month as u32, 1)? + chrono::Duration::days(day - 1);
        let at = date.and_hms_opt(0, 0, 0)? + chrono::Duration::milliseconds(((h * 60 + mi) * 60 + s) * 1000 + ms);
        let ms = match self.sign {
            Some(sign) => {
                // V8 counts in 32 bits.
                let seconds = (self.zone_hour.unwrap_or(0) * 3600 + self.zone_minute.unwrap_or(0) * 60) as u32;
                at.and_utc().timestamp_millis() - sign * i64::from(i32::try_from(seconds).ok()?) * 1000
            }
            None => Local
                .from_local_datetime(&at)
                .earliest()
                .or_else(|| Local.from_local_datetime(&(at + chrono::Duration::hours(1))).earliest())?
                .timestamp_millis(),
        };
        (ms.abs() <= 8_640_000_000_000_000).then_some(ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_of_feeds() {
        for (text, want) in [
            ("Tue, 05 Mar 2024 10:00:00 +0100", "2024-03-05T09:00:00.000Z"),
            ("Tue, 5 Mar 2024 10:00:00 GMT", "2024-03-05T10:00:00.000Z"),
            ("05 Mar 24 10:00 EST", "2024-03-05T15:00:00.000Z"),
            ("2024-03-05T10:00:00.12Z", "2024-03-05T10:00:00.120Z"),
            ("2024-03-05T10:00:00+05:30", "2024-03-05T04:30:00.000Z"),
            ("2024-03-05", "2024-03-05T00:00:00.000Z"),
            ("March 5, 2024 3:04 PM PDT", "2024-03-05T22:04:00.000Z"),
            ("Mon, 01 Jan 0001 00:00:00 +0000", "2001-01-01T00:00:00.000Z"),
            ("Tue, 5 Mar 2024 10:00:00 +0-00", "2024-03-05T10:00:00.000Z"),
            ("1 Jan 12024 00:00 GMT", "+012024-01-01T00:00:00.000Z"),
        ] {
            assert_eq!(parse_date(text).map(iso).as_deref(), Some(want), "{text}");
        }
        assert_eq!(parse_date("soon"), None);
        assert_eq!(parse_date(""), None);
        assert_eq!(parse_date("1/2/2024 \u{e9}"), None);
        assert_eq!(parse_date("2024-03-05T\u{e9}0:00:00+05:30"), None);
    }

    #[test]
    fn text_is_cut_like_javascript() {
        assert_eq!(head("a😀b", 3), "a😀");
        assert_eq!(len("a😀b"), 4);
    }
}
