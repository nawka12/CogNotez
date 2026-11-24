//! Hybrid logical clock, ported from desktop-v5/src/main/hlc.ts.
//! Rev format: `${ms(13)}-${counter(base36, 4)}-${deviceId}`. Plain string comparison orders revs by (ms, counter, deviceId).
//! The wall clock is passed in per call (milliseconds) so tests can drive it backwards.
use anyhow::{Result, anyhow};
use regex::Regex;
use std::sync::LazyLock;

static REV_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^([0-9]{13})-([0-9a-z]{4})-(.+)$").unwrap());
const COUNTER_MAX: i64 = 36 * 36 * 36 * 36 - 1;
/// Edit revs stay below 9 000 000 000 000 ms (year 2255), so merge-rev carries can never need a 14th digit.
pub const MAX_MS: i64 = 8_999_999_999_999;
/// How far ahead of the wall clock another device's rev may pull this clock.
pub const MAX_DRIFT_MS: i64 = 24 * 60 * 60_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedRev {
    pub ms: i64,
    pub counter: i64,
    pub device_id: String,
}

pub fn parse_rev(rev: &str) -> Option<ParsedRev> {
    let m = REV_RE.captures(rev)?;
    Some(ParsedRev {
        ms: m[1].parse().ok()?,
        counter: i64::from_str_radix(&m[2], 36).ok()?,
        device_id: m[3].to_string(),
    })
}

pub struct Hlc {
    device_id: String,
    ms: i64,
    counter: i64,
}

impl Hlc {
    pub fn new(device_id: &str) -> Self {
        Hlc { device_id: device_id.to_string(), ms: 0, counter: 0 }
    }

    /// A new rev for a local event. Strictly greater than any rev returned or received before.
    pub fn now(&mut self, wall: i64) -> String {
        let w = wall.min(MAX_MS);
        if w > self.ms {
            self.ms = w;
            self.counter = 0;
        } else {
            self.counter += 1;
        }
        self.stamp()
    }

    /// Merge a remote rev (sync) and return a rev that is greater than everything local and than the remote rev, unless
    /// that rev is from another device and more than MAX_DRIFT_MS ahead of the wall clock: then it counts as wall +
    /// MAX_DRIFT_MS, so one device with a wrong clock can't move every clock forward for good. This device's own revs
    /// always count in full, so its revs stay unique (the device id is part of every rev).
    pub fn receive(&mut self, remote_rev: &str, wall: i64) -> Result<String> {
        let mut r = parse_rev(remote_rev).ok_or_else(|| anyhow!("invalid rev"))?;
        let w = wall.min(MAX_MS);
        let cap = if r.device_id == self.device_id { MAX_MS } else { (w + MAX_DRIFT_MS).min(MAX_MS) };
        if r.ms > cap {
            r.ms = cap;
            r.counter = 0;
        }
        let ms = self.ms.max(r.ms).max(w);
        let counter = if ms == self.ms && ms == r.ms {
            self.counter.max(r.counter) + 1
        } else if ms == self.ms {
            self.counter + 1
        } else if ms == r.ms {
            r.counter + 1
        } else {
            0
        };
        self.ms = ms;
        self.counter = counter;
        Ok(self.stamp())
    }

    fn stamp(&mut self) -> String {
        if self.counter > COUNTER_MAX {
            self.ms += 1;
            self.counter = 0;
        }
        format!("{:013}-{}-{}", self.ms, base36_4(self.counter), self.device_id)
    }
}

fn base36_4(mut n: i64) -> String {
    let mut out = Vec::new();
    while n > 0 {
        out.push(b"0123456789abcdefghijklmnopqrstuvwxyz"[(n % 36) as usize]);
        n /= 36;
    }
    while out.len() < 4 {
        out.push(b'0');
    }
    out.reverse();
    String::from_utf8(out).unwrap()
}
