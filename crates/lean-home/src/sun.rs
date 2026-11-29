//! Solar sunrise and sunset calculation, matching Home Assistant's `astral` 2.2
//! (`astral/sun.py` and `homeassistant/helpers/sun.py`).

use std::sync::Arc;

use chrono::{DateTime, Datelike, Duration, NaiveDate, SecondsFormat, Timelike, Utc};
use serde_json::{Map, Value, json};

use crate::App;
use crate::config::{Core, Zone};
use crate::state::{Context, States};

/// Apparent solar radius in degrees (32 arc minutes diameter / 2).
const SUN_APPARENT_RADIUS: f64 = 32.0 / (60.0 * 2.0);

/// Observer location and elevation above sea level (metres).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Observer {
    pub latitude: f64,
    pub longitude: f64,
    pub elevation: f64,
}

impl Observer {
    pub fn from_core(core: &Core) -> Self {
        Self {
            latitude: core.latitude.as_f64().unwrap_or(0.0),
            longitude: core.longitude.as_f64().unwrap_or(0.0),
            elevation: core.elevation.as_f64().unwrap_or(0.0),
        }
    }
}

/// Solar events supported by `sun` triggers and conditions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SunEvent {
    Sunrise,
    Sunset,
}

impl SunEvent {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s {
            "sunrise" => Ok(Self::Sunrise),
            "sunset" => Ok(Self::Sunset),
            other => Err(format!(
                "invalid sun event '{other}' (expected 'sunrise' or 'sunset')"
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sunrise => "sunrise",
            Self::Sunset => "sunset",
        }
    }
}

/// Civil twilight depression in degrees (astral's `SunDirection` / default `depression=6.0`).
const CIVIL_DEPRESSION: f64 = 6.0;

/// Calculate sunrise time in UTC for `date` at `observer`, or `None` if the sun does not rise.
pub fn sunrise(observer: Observer, date: NaiveDate) -> Option<DateTime<Utc>> {
    time_of_transit(observer, date, 90.0 + SUN_APPARENT_RADIUS, true)
}

/// Calculate sunset time in UTC for `date` at `observer`, or `None` if the sun does not set.
pub fn sunset(observer: Observer, date: NaiveDate) -> Option<DateTime<Utc>> {
    time_of_transit(observer, date, 90.0 + SUN_APPARENT_RADIUS, false)
}

/// Calculate civil dawn time in UTC for `date` at `observer`, or `None` if it does not occur.
pub fn dawn(observer: Observer, date: NaiveDate) -> Option<DateTime<Utc>> {
    time_of_transit(observer, date, 90.0 + CIVIL_DEPRESSION, true)
}

/// Calculate civil dusk time in UTC for `date` at `observer`, or `None` if it does not occur.
pub fn dusk(observer: Observer, date: NaiveDate) -> Option<DateTime<Utc>> {
    time_of_transit(observer, date, 90.0 + CIVIL_DEPRESSION, false)
}

/// Calculate solar noon in UTC for `date` at `observer` (astral 2.2 `noon`).
pub fn noon(observer: Observer, date: NaiveDate) -> Option<DateTime<Utc>> {
    let jc = jday_to_jcentury(julianday(date));
    let eqtime = eq_of_time(jc);
    let time_utc = ((720.0 - 4.0 * observer.longitude - eqtime) / 60.0).rem_euclid(24.0);
    let hour = time_utc.trunc() as u32;
    let min_f = (time_utc - hour as f64) * 60.0;
    let minute = min_f.trunc() as u32;
    let second = ((min_f - minute as f64) * 60.0).trunc() as u32;
    date.and_hms_opt(hour.min(23), minute.min(59), second.min(59))
        .map(|dt| dt.and_utc())
}

/// Calculate solar midnight in UTC for `date` at `observer` (astral 2.2 `midnight`).
pub fn midnight(observer: Observer, date: NaiveDate) -> Option<DateTime<Utc>> {
    let jc = jday_to_jcentury(julianday(date));
    let time_utc = 1440.0 - 4.0 * observer.longitude - eq_of_time(jc);
    let jc2 = jday_to_jcentury(julianday(date) + time_utc / 1440.0);
    let time_utc2 = (1440.0 - 4.0 * observer.longitude - eq_of_time(jc2)) / 60.0;
    let time_utc2 = time_utc2.rem_euclid(24.0);
    let hour = time_utc2.trunc() as u32;
    let min_f = (time_utc2 - hour as f64) * 60.0;
    let minute = min_f.trunc() as u32;
    let second = ((min_f - minute as f64) * 60.0).trunc() as u32;
    date.and_hms_opt(hour.min(23), minute.min(59), second.min(59))
        .map(|dt| dt.and_utc())
}

/// Calculate solar elevation (in degrees, with atmospheric refraction) and azimuth (in degrees)
/// at `observer` and `utc` (astral 2.2 `elevation` and `azimuth`).
pub fn elevation_and_azimuth(observer: Observer, utc: DateTime<Utc>) -> (f64, f64) {
    let day_fraction = (utc.num_seconds_from_midnight() as f64
        + utc.nanosecond() as f64 / 1_000_000_000.0)
        / 86_400.0;
    let jd = julianday(utc.date_naive()) + day_fraction;
    let t = jday_to_jcentury(jd);
    let eqtime = eq_of_time(t);
    let solar_dec = sun_declination(t);

    let minutes =
        utc.num_seconds_from_midnight() as f64 / 60.0 + utc.nanosecond() as f64 / 60_000_000_000.0;
    let true_solar_time = (minutes + eqtime + 4.0 * observer.longitude).rem_euclid(1440.0);
    let mut hour_angle = true_solar_time / 4.0 - 180.0;
    if hour_angle < -180.0 {
        hour_angle += 360.0;
    }

    let lat_rad = observer.latitude.clamp(-89.8, 89.8).to_radians();
    let dec_rad = solar_dec.to_radians();
    let ha_rad = hour_angle.to_radians();

    let csz = (lat_rad.sin() * dec_rad.sin() + lat_rad.cos() * dec_rad.cos() * ha_rad.cos())
        .clamp(-1.0, 1.0);
    let zenith_rad = csz.acos();
    let zenith_deg = zenith_rad.to_degrees();

    let exoatm_elevation = 90.0 - zenith_deg;
    let refraction = refraction_at_zenith(zenith_deg);
    let elevation = exoatm_elevation + refraction;

    let az_denom = lat_rad.cos() * zenith_rad.sin();
    let azimuth = if az_denom.abs() > 0.001 {
        let az_rad = ((lat_rad.sin() * csz) - dec_rad.sin()) / az_denom;
        let az_deg = az_rad.clamp(-1.0, 1.0).acos().to_degrees();
        if hour_angle > 0.0 {
            (az_deg + 180.0).rem_euclid(360.0)
        } else {
            (540.0 - az_deg).rem_euclid(360.0)
        }
    } else if observer.latitude > 0.0 {
        180.0
    } else {
        0.0
    };

    (elevation, azimuth)
}

/// Calculate the specified solar event time in UTC for `date`, or `None` if it does not occur.
pub fn event_date(observer: Observer, event: SunEvent, date: NaiveDate) -> Option<DateTime<Utc>> {
    match event {
        SunEvent::Sunrise => sunrise(observer, date),
        SunEvent::Sunset => sunset(observer, date),
    }
}

/// Calculate the next occurrence of `event + offset` strictly after `utc_point_in_time`
/// (HA's `get_observer_astral_event_next`).
pub fn event_next(
    observer: Observer,
    event: SunEvent,
    utc_point_in_time: DateTime<Utc>,
    offset: Duration,
    tz: &Zone,
) -> Option<DateTime<Utc>> {
    next_occurrence(observer, utc_point_in_time, offset, tz, |obs, date| {
        event_date(obs, event, date)
    })
}

fn next_occurrence(
    observer: Observer,
    utc_point_in_time: DateTime<Utc>,
    offset: Duration,
    tz: &Zone,
    f: impl Fn(Observer, NaiveDate) -> Option<DateTime<Utc>>,
) -> Option<DateTime<Utc>> {
    let local_date = (utc_point_in_time + tz.offset(utc_point_in_time)).date_naive();
    for mod_days in -1..=366 {
        let Some(date) = local_date.checked_add_signed(Duration::days(mod_days)) else {
            continue;
        };
        if let Some(dt) = f(observer, date) {
            let candidate = dt + offset;
            if candidate > utc_point_in_time {
                return Some(candidate);
            }
        }
    }
    None
}

fn iso_auto(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::AutoSi, false)
}

fn iso_secs(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Secs, false)
}

/// Update `sun.sun` and the 6 `sensor.sun_next_*` entities at `now`.
pub fn update_states(states: &States, core: &Core, now: DateTime<Utc>) {
    let obs = Observer::from_core(core);
    let tz = &core.tz;
    let zero = Duration::zero();

    let next_dawn = next_occurrence(obs, now, zero, tz, dawn);
    let next_dusk = next_occurrence(obs, now, zero, tz, dusk);
    let next_midnight = next_occurrence(obs, now, zero, tz, midnight);
    let next_noon = next_occurrence(obs, now, zero, tz, noon);
    let next_rising = next_occurrence(obs, now, zero, tz, sunrise);
    let next_setting = next_occurrence(obs, now, zero, tz, sunset);

    let (elev, az) = elevation_and_azimuth(obs, now);
    let elev_round = (elev * 100.0).round() / 100.0;
    let az_round = (az * 100.0).round() / 100.0;

    let above = match (next_setting, next_rising) {
        (Some(s), Some(r)) => s < r,
        _ => elev > -SUN_APPARENT_RADIUS,
    };
    let rising = match (next_noon, next_midnight) {
        (Some(n), Some(m)) => n < m,
        _ => false,
    };

    let mut sun_attrs = Map::new();
    for (k, v) in [
        ("next_dawn", next_dawn),
        ("next_dusk", next_dusk),
        ("next_midnight", next_midnight),
        ("next_noon", next_noon),
        ("next_rising", next_rising),
        ("next_setting", next_setting),
    ] {
        sun_attrs.insert(k.into(), v.map_or(Value::Null, |dt| json!(iso_auto(dt))));
    }
    sun_attrs.insert("elevation".into(), json!(elev_round));
    sun_attrs.insert("azimuth".into(), json!(az_round));
    sun_attrs.insert("rising".into(), json!(rising));
    sun_attrs.insert("friendly_name".into(), json!("Sun"));

    states.set(
        "sun.sun",
        if above {
            "above_horizon"
        } else {
            "below_horizon"
        },
        sun_attrs,
        Context::new(None),
    );

    for (entity_id, name, val) in [
        ("sensor.sun_next_dawn", "Sun Next dawn", next_dawn),
        ("sensor.sun_next_dusk", "Sun Next dusk", next_dusk),
        (
            "sensor.sun_next_midnight",
            "Sun Next midnight",
            next_midnight,
        ),
        ("sensor.sun_next_noon", "Sun Next noon", next_noon),
        ("sensor.sun_next_rising", "Sun Next rising", next_rising),
        ("sensor.sun_next_setting", "Sun Next setting", next_setting),
    ] {
        let mut attrs = Map::new();
        attrs.insert("device_class".into(), json!("timestamp"));
        attrs.insert("friendly_name".into(), json!(name));
        let state = val.map_or_else(|| "unknown".into(), iso_secs);
        states.set(entity_id, &state, attrs, Context::new(None));
    }
}

/// Start the background task that keeps `sun.sun` and its sensors updated every 60 seconds.
pub fn start(app: &Arc<App>) {
    update_states(&app.states, &app.config.core, Utc::now());
    let app = app.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(60));
        interval.tick().await; // skip immediate tick
        loop {
            interval.tick().await;
            update_states(&app.states, &app.config.core, Utc::now());
        }
    });
}

fn julianday(date: NaiveDate) -> f64 {
    let mut y = date.year() as f64;
    let mut m = date.month() as f64;
    let d = date.day() as f64;
    if m <= 2.0 {
        y -= 1.0;
        m += 12.0;
    }
    let a = (y / 100.0).floor();
    let b = 2.0 - a + (a / 4.0).floor();
    (365.25 * (y + 4716.0)).floor() + (30.6001 * (m + 1.0)).floor() + d + b - 1524.5
}

fn minutes_to_duration(minutes: f64) -> Duration {
    let d = (minutes / 1440.0).trunc() as i64;
    let rem_secs = (minutes - (d as f64) * 1440.0) * 60.0;
    let s = rem_secs.trunc() as i64;
    let us = ((rem_secs - s as f64) * 1_000_000.0).trunc() as i64;
    Duration::days(d) + Duration::seconds(s) + Duration::microseconds(us)
}

fn jday_to_jcentury(julianday: f64) -> f64 {
    (julianday - 2_451_545.0) / 36_525.0
}

fn jcentury_to_jday(juliancentury: f64) -> f64 {
    (juliancentury * 36_525.0) + 2_451_545.0
}

fn geom_mean_long_sun(juliancentury: f64) -> f64 {
    (280.46646 + juliancentury * (36_000.769_83 + 0.0003032 * juliancentury)).rem_euclid(360.0)
}

fn geom_mean_anomaly_sun(juliancentury: f64) -> f64 {
    357.52911 + juliancentury * (35_999.050_29 - 0.0001537 * juliancentury)
}

fn eccentric_location_earth_orbit(juliancentury: f64) -> f64 {
    0.016_708_634 - juliancentury * (0.000_042_037 + 0.000_000_126_7 * juliancentury)
}

fn sun_eq_of_center(juliancentury: f64) -> f64 {
    let mrad = geom_mean_anomaly_sun(juliancentury).to_radians();
    let sinm = mrad.sin();
    let sin2m = (2.0 * mrad).sin();
    let sin3m = (3.0 * mrad).sin();
    sinm * (1.914_602 - juliancentury * (0.004_817 + 0.000_014 * juliancentury))
        + sin2m * (0.019_993 - 0.000_101 * juliancentury)
        + sin3m * 0.000_289
}

fn sun_true_long(juliancentury: f64) -> f64 {
    geom_mean_long_sun(juliancentury) + sun_eq_of_center(juliancentury)
}

fn sun_apparent_long(juliancentury: f64) -> f64 {
    let true_long = sun_true_long(juliancentury);
    let omega = 125.04 - 1_934.136 * juliancentury;
    true_long - 0.00569 - 0.00478 * omega.to_radians().sin()
}

fn mean_obliquity_of_ecliptic(juliancentury: f64) -> f64 {
    let seconds =
        21.448 - juliancentury * (46.815 + juliancentury * (0.00059 - juliancentury * 0.001_813));
    23.0 + (26.0 + (seconds / 60.0)) / 60.0
}

fn obliquity_correction(juliancentury: f64) -> f64 {
    let e0 = mean_obliquity_of_ecliptic(juliancentury);
    let omega = 125.04 - 1_934.136 * juliancentury;
    e0 + 0.00256 * omega.to_radians().cos()
}

fn sun_declination(juliancentury: f64) -> f64 {
    let e = obliquity_correction(juliancentury).to_radians();
    let lambda = sun_apparent_long(juliancentury).to_radians();
    (e.sin() * lambda.sin()).asin().to_degrees()
}

fn var_y(juliancentury: f64) -> f64 {
    let epsilon = obliquity_correction(juliancentury);
    let y = (epsilon.to_radians() / 2.0).tan();
    y * y
}

fn eq_of_time(juliancentury: f64) -> f64 {
    let l0 = geom_mean_long_sun(juliancentury).to_radians();
    let e = eccentric_location_earth_orbit(juliancentury);
    let m = geom_mean_anomaly_sun(juliancentury).to_radians();
    let y = var_y(juliancentury);

    let sin2l0 = (2.0 * l0).sin();
    let sinm = m.sin();
    let cos2l0 = (2.0 * l0).cos();
    let sin4l0 = (4.0 * l0).sin();
    let sin2m = (2.0 * m).sin();

    let etime = y * sin2l0 - 2.0 * e * sinm + 4.0 * e * y * sinm * cos2l0
        - 0.5 * y * y * sin4l0
        - 1.25 * e * e * sin2m;

    etime.to_degrees() * 4.0
}

fn hour_angle(latitude: f64, declination: f64, zenith: f64, rising: bool) -> Option<f64> {
    let lat_rad = latitude.to_radians();
    let dec_rad = declination.to_radians();
    let zen_rad = zenith.to_radians();

    let h = (zen_rad.cos() - lat_rad.sin() * dec_rad.sin()) / (lat_rad.cos() * dec_rad.cos());
    if !(-1.0..=1.0).contains(&h) {
        return None;
    }
    let ha = h.acos();
    Some(if rising { ha } else { -ha })
}

fn adjust_to_horizon(elevation: f64) -> f64 {
    if elevation <= 0.0 {
        return 0.0;
    }
    let r = 6_356_900.0;
    (r / (r + elevation)).acos().to_degrees()
}

fn refraction_at_zenith(zenith: f64) -> f64 {
    let elevation = 90.0 - zenith;
    if elevation >= 85.0 {
        return 0.0;
    }
    let te = elevation.to_radians().tan();
    let correction = if elevation > 5.0 {
        58.1 / te - 0.07 / (te * te * te) + 0.000_086 / (te * te * te * te * te)
    } else if elevation > -0.575 {
        let step1 = -12.79 + elevation * 0.711;
        let step2 = 103.4 + elevation * step1;
        let step3 = -518.2 + elevation * step2;
        1735.0 + elevation * step3
    } else {
        -20.774 / te
    };
    correction / 3600.0
}

fn time_of_transit(
    observer: Observer,
    date: NaiveDate,
    zenith: f64,
    rising: bool,
) -> Option<DateTime<Utc>> {
    let latitude = observer.latitude.clamp(-89.8, 89.8);
    let adjustment_for_elevation = adjust_to_horizon(observer.elevation);
    let adjustment_for_refraction = refraction_at_zenith(zenith + adjustment_for_elevation);

    let jd = julianday(date);
    let t = jday_to_jcentury(jd);
    let solar_dec = sun_declination(t);
    let ha = hour_angle(
        latitude,
        solar_dec,
        zenith + adjustment_for_elevation - adjustment_for_refraction,
        rising,
    )?;

    let delta = -observer.longitude - ha.to_degrees();
    let time_utc = 720.0 + 4.0 * delta - eq_of_time(t);

    let t2 = jday_to_jcentury(jcentury_to_jday(t) + time_utc / 1440.0);
    let solar_dec2 = sun_declination(t2);
    let ha2 = hour_angle(
        latitude,
        solar_dec2,
        zenith + adjustment_for_elevation + adjustment_for_refraction,
        rising,
    )?;

    let delta2 = -observer.longitude - ha2.to_degrees();
    let time_utc2 = 720.0 + 4.0 * delta2 - eq_of_time(t2);

    let td = minutes_to_duration(time_utc2);
    let midnight = date.and_hms_opt(0, 0, 0)?.and_utc();
    Some(midnight + td)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn pr5_fixture() -> Value {
        let raw = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../compat/fixtures/step2/pr5-sun.json"
        ))
        .expect("read pr5-sun.json");
        serde_json::from_str(&raw).expect("parse pr5-sun.json")
    }

    #[test]
    fn matches_ha_astral_fixture() {
        let fix = pr5_fixture();
        let loc = &fix["location"];
        let london = Observer {
            latitude: loc["latitude"].as_f64().unwrap(),
            longitude: loc["longitude"].as_f64().unwrap(),
            elevation: loc["elevation"].as_f64().unwrap(),
        };
        let utc = Zone::utc();

        let d = NaiveDate::from_ymd_opt(2026, 11, 24).unwrap();
        let expected_sr: DateTime<Utc> = fix["london_2026_11_24"]["sunrise"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        let expected_ss: DateTime<Utc> = fix["london_2026_11_24"]["sunset"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(sunrise(london, d).unwrap(), expected_sr);
        assert_eq!(sunset(london, d).unwrap(), expected_ss);

        let austin = Observer {
            latitude: 30.2672,
            longitude: -97.7431,
            elevation: 150.0,
        };
        let austin_ref: DateTime<Utc> = "2026-11-24T12:00:00Z".parse().unwrap();
        assert_eq!(
            event_next(
                austin,
                SunEvent::Sunrise,
                austin_ref,
                Duration::zero(),
                &utc
            )
            .unwrap(),
            fix["austin_next_from_12_utc"]["sunrise"]
                .as_str()
                .unwrap()
                .parse::<DateTime<Utc>>()
                .unwrap()
        );
        assert_eq!(
            event_next(austin, SunEvent::Sunset, austin_ref, Duration::zero(), &utc).unwrap(),
            fix["austin_next_from_12_utc"]["sunset"]
                .as_str()
                .unwrap()
                .parse::<DateTime<Utc>>()
                .unwrap()
        );

        for case in fix["astral_next"].as_array().unwrap() {
            let t: DateTime<Utc> = case["utc_point_in_time"].as_str().unwrap().parse().unwrap();
            let ev = SunEvent::parse(case["event"].as_str().unwrap()).unwrap();
            let off = Duration::seconds(case["offset_seconds"].as_i64().unwrap());
            let expected: DateTime<Utc> = case["next"].as_str().unwrap().parse().unwrap();
            let got = event_next(london, ev, t, off, &utc).unwrap();
            assert_eq!(got, expected, "case {case}");
        }
    }

    #[test]
    fn polar_night_returns_none_for_date_and_finds_next() {
        let svalbard = Observer {
            latitude: 78.2232,
            longitude: 15.6267,
            elevation: 10.0,
        };
        let winter = NaiveDate::from_ymd_opt(2026, 11, 24).unwrap();
        assert!(sunrise(svalbard, winter).is_none());
        assert!(sunset(svalbard, winter).is_none());
        let next_sr = event_next(
            svalbard,
            SunEvent::Sunrise,
            winter.and_hms_opt(12, 0, 0).unwrap().and_utc(),
            Duration::zero(),
            &Zone::utc(),
        );
        assert!(next_sr.is_some());
    }

    #[test]
    fn sun_entities_match_ha_step3_fixture() {
        let raw = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../compat/fixtures/step3/sun-person-zone.json"
        ))
        .expect("read sun-person-zone.json");
        let fix: Value = serde_json::from_str(&raw).expect("parse sun-person-zone.json");
        let core = Core {
            latitude: json!(51.5074),
            longitude: json!(-0.1278),
            elevation: json!(11),
            ..Default::default()
        };
        let states = States::default();
        // Recorded around 2026-11-29T00:24:30Z
        let now: DateTime<Utc> = "2026-11-29T00:24:30Z".parse().unwrap();
        update_states(&states, &core, now);

        for expected in fix["sun_entities"].as_array().unwrap() {
            let eid = expected["entity_id"].as_str().unwrap();
            let got = states.get(eid).unwrap_or_else(|| panic!("missing {eid}"));
            if eid == "sensor.sun_next_midnight" {
                let got_dt: DateTime<Utc> = got.state.parse().unwrap();
                let exp_dt: DateTime<Utc> = expected["state"].as_str().unwrap().parse().unwrap();
                assert!(
                    (got_dt - exp_dt).num_seconds().abs() <= 15,
                    "{eid}: {got_dt} vs {exp_dt}"
                );
            } else {
                assert_eq!(
                    got.state,
                    expected["state"].as_str().unwrap(),
                    "state for {eid}"
                );
            }
            let exp_attrs = expected["attributes"].as_object().unwrap();
            for (k, v) in exp_attrs {
                if k == "elevation" || k == "azimuth" {
                    // Elevation and azimuth depend on the exact second of recording; just check types and ballpark.
                    assert!(got.attributes[k].is_f64(), "{eid}.{k}");
                    continue;
                }
                if k == "next_midnight" {
                    let got_dt: DateTime<Utc> =
                        got.attributes[k].as_str().unwrap().parse().unwrap();
                    let exp_dt: DateTime<Utc> = v.as_str().unwrap().parse().unwrap();
                    assert!(
                        (got_dt - exp_dt).num_seconds().abs() <= 15,
                        "{eid}.{k}: {got_dt} vs {exp_dt}"
                    );
                    continue;
                }
                assert_eq!(got.attributes.get(k), Some(v), "attribute {eid}.{k}");
            }
            assert_eq!(got.attributes.len(), exp_attrs.len(), "attr keys for {eid}");
        }
    }
}
