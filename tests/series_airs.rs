//! The episode row's air time (owner's decision R7): "Airs <weekday> <HH:MM>" in the given
//! time zone. `1_798_273_800` is Sat 2026-12-26 08:30:00 UTC (`date -u -d @1798273800`).

use jiff::tz::{self, TimeZone};
use mimamori_desktop::screen::series::airs_text;

const AT: i64 = 1_798_273_800;

#[test]
fn the_air_time_is_the_local_weekday_and_time() {
    assert_eq!(airs_text(AT, &TimeZone::UTC), "Airs Sat 08:30");
    assert_eq!(
        airs_text(AT, &TimeZone::fixed(tz::offset(9))),
        "Airs Sat 17:30"
    );
    assert_eq!(
        airs_text(AT, &TimeZone::fixed(tz::offset(-10))),
        "Airs Fri 22:30",
        "the weekday follows the zone"
    );
}

#[test]
fn a_time_out_of_range_is_not_known() {
    assert_eq!(airs_text(i64::MAX, &TimeZone::UTC), "Not known yet");
}
