//! The calendar: what a tick count means as a time of day and a season.
//!
//! Time is the tick count and nothing else, so everything here is a pure
//! function of it and every part of the engine (and every mod) agrees on
//! the date without exchanging a message.

use serde::{Deserialize, Serialize};

/// A day lasts twenty minutes at twenty ticks a second.
pub const TICKS_PER_DAY: u64 = 24_000;
pub const DAYS_PER_SEASON: u64 = 8;
pub const DAYS_PER_YEAR: u64 = DAYS_PER_SEASON * 4;
/// A new world starts at this tick: the morning of a day in late spring.
pub const START_TICK: u64 = (DAYS_PER_SEASON - 2) * TICKS_PER_DAY + TICKS_PER_DAY / 4;

/// How far the warmest day of the year is above the yearly mean, in °C.
const SEASONAL_SWING: f32 = 12.0;
/// How far mid-afternoon is above the daily mean, in °C.
const DAILY_SWING: f32 = 3.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Season {
    Spring,
    Summer,
    Autumn,
    Winter,
}

impl Season {
    pub fn name(self) -> &'static str {
        match self {
            Season::Spring => "spring",
            Season::Summer => "summer",
            Season::Autumn => "autumn",
            Season::Winter => "winter",
        }
    }
}

/// A moment, counted in ticks since the world's calendar began.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Date(pub u64);

impl Date {
    /// Days since the calendar began.
    pub fn day(self) -> u64 {
        self.0 / TICKS_PER_DAY
    }

    pub fn year(self) -> u64 {
        self.day() / DAYS_PER_YEAR
    }

    /// Day of the year, from 0.
    pub fn day_of_year(self) -> u64 {
        self.day() % DAYS_PER_YEAR
    }

    pub fn season(self) -> Season {
        match self.day_of_year() / DAYS_PER_SEASON {
            0 => Season::Spring,
            1 => Season::Summer,
            2 => Season::Autumn,
            _ => Season::Winter,
        }
    }

    /// Time of day, from 0.0 at midnight to just under 24.0.
    pub fn hour(self) -> f32 {
        (self.0 % TICKS_PER_DAY) as f32 * 24.0 / TICKS_PER_DAY as f32
    }

    /// How much warmer or colder than the local mean it is at this moment,
    /// in °C. Warmest in the middle of summer and the middle of the
    /// afternoon.
    pub fn temperature_offset(self) -> f32 {
        let year = (self.0 % (DAYS_PER_YEAR * TICKS_PER_DAY)) as f32 / (DAYS_PER_YEAR * TICKS_PER_DAY) as f32;
        // Midsummer is three eighths of the way through the year.
        let seasonal = wave(year - 0.375 + 0.5);
        let daily = wave(self.hour() / 24.0 - 15.0 / 24.0 + 0.5);
        SEASONAL_SWING * seasonal + DAILY_SWING * daily
    }

    /// Brightness of daylight, from 0.0 in the dead of night to 1.0.
    pub fn daylight(self) -> f32 {
        let height = wave(self.hour() / 24.0);
        // The sun is up for a little more than half the day.
        (height * 2.5 + 0.6).clamp(0.0, 1.0)
    }
}

/// A smooth wave with period 1: -1 at 0, 1 at one half. (`f32::sin` is not
/// available in `core`.)
fn wave(t: f32) -> f32 {
    let t = t - floor(t);
    // A parabola per half period is within a few percent of a sine.
    let x = if t < 0.5 { t * 4.0 - 1.0 } else { 3.0 - t * 4.0 };
    x * (2.0 - if x < 0.0 { -x } else { x })
}

fn floor(v: f32) -> f32 {
    let t = v as i64 as f32;
    if t > v { t - 1.0 } else { t }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_world_starts_on_a_spring_morning() {
        let date = Date(START_TICK);
        assert_eq!(date.season(), Season::Spring);
        assert_eq!(date.hour(), 6.0);
        assert!(date.daylight() > 0.5);
    }

    #[test]
    fn summer_afternoons_are_warm_and_winter_nights_cold() {
        let midsummer = DAYS_PER_SEASON + DAYS_PER_SEASON / 2;
        let afternoon = Date(midsummer * TICKS_PER_DAY + TICKS_PER_DAY * 15 / 24);
        assert_eq!(afternoon.season(), Season::Summer);
        assert!(afternoon.temperature_offset() > 14.0);
        let midwinter = 3 * DAYS_PER_SEASON + DAYS_PER_SEASON / 2;
        let night = Date(midwinter * TICKS_PER_DAY + TICKS_PER_DAY * 3 / 24);
        assert_eq!(night.season(), Season::Winter);
        assert!(night.temperature_offset() < -14.0);
        assert_eq!(night.daylight(), 0.0);
    }

    #[test]
    fn the_calendar_repeats_every_year() {
        let a = Date(12_345);
        let b = Date(12_345 + DAYS_PER_YEAR * TICKS_PER_DAY);
        assert_eq!(a.season(), b.season());
        assert_eq!(a.hour(), b.hour());
        assert_eq!(b.year(), 1);
    }
}
