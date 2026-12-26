//! Current weather and today's sunrise/sunset for the bar and launcher, and a
//! fuller forecast for the weather popout. The location is the configured
//! place (looked up by name) or else the IP address's city (ip-api.com);
//! conditions come from Open-Meteo. Fetched with curl: one forecast every 15
//! minutes, which the current reading is taken from, so the popout always has
//! one to show at once. A failed fetch (no network yet, say) is retried soon.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use gtk::{gio, glib};
use gtk4 as gtk;
use serde::Deserialize;

use crate::config;

const REFRESH: Duration = Duration::from_secs(15 * 60);
/// The first retry after a failed fetch; each further one waits twice as long, up to `REFRESH`.
const RETRY: Duration = Duration::from_secs(10);
const FORECAST_FRESH: Duration = Duration::from_secs(10 * 60);
const HOURS: usize = 12;

#[derive(Clone, Debug)]
pub struct Weather {
    /// e.g. "12°C".
    pub temp: String,
    pub condition: &'static str,
    pub glyph: Glyph,
    pub city: String,
    /// Seconds after local midnight.
    pub sunrise: i32,
    pub sunset: i32,
    /// Today's high and low, rounded, in the same unit as `temp`.
    pub high: i32,
    pub low: i32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Glyph {
    Sun,
    Cloud,
    Rain,
    Snow,
    Fog,
    Storm,
}

impl Glyph {
    /// The Material Symbols name for the condition by day or night.
    pub fn symbol_at(self, day: bool) -> &'static str {
        match self {
            Glyph::Sun if !day => "clear_night",
            Glyph::Cloud if !day => "partly_cloudy_night",
            _ => self.symbol(),
        }
    }

    /// The Material Symbols name for the condition.
    pub fn symbol(self) -> &'static str {
        match self {
            Glyph::Sun => "clear_day",
            Glyph::Cloud => "cloud",
            Glyph::Fog => "foggy",
            Glyph::Rain => "rainy",
            Glyph::Snow => "weather_snowy",
            Glyph::Storm => "thunderstorm",
        }
    }
}

/// The fuller picture the weather popout shows.
#[derive(Clone, Debug)]
pub struct Forecast {
    pub city: String,
    /// "°C" or "°F".
    pub unit: &'static str,
    /// "km/h" or "mph".
    pub wind_unit: &'static str,
    pub now: Now,
    /// The next hours, this one first.
    pub hours: Vec<Hour>,
    /// Today first.
    pub days: Vec<Day>,
}

#[derive(Clone, Debug)]
pub struct Now {
    pub temp: f64,
    pub feels_like: f64,
    pub condition: &'static str,
    pub glyph: Glyph,
    pub day: bool,
    pub humidity: f64,
    pub wind: f64,
    /// Degrees the wind comes from.
    pub wind_from: f64,
    /// Seconds after local midnight.
    pub seconds: i32,
}

#[derive(Clone, Debug)]
pub struct Hour {
    /// 0 to 23.
    pub hour: u32,
    pub temp: f64,
    pub glyph: Glyph,
    pub day: bool,
    /// Chance of rain, 0 to 100.
    pub rain: f64,
}

#[derive(Clone, Debug)]
pub struct Day {
    /// 0 is Monday.
    pub weekday: u32,
    pub high: f64,
    pub low: f64,
    pub glyph: Glyph,
    pub rain: f64,
    pub uv: f64,
    /// Seconds after local midnight.
    pub sunrise: i32,
    pub sunset: i32,
}

/// The settings a forecast was fetched for: the location setting and Fahrenheit.
type Settings = (String, bool);

fn settings() -> Settings {
    (config::get().weather_location.clone(), uses_fahrenheit())
}

thread_local! {
    /// Looked up for the location setting it's keyed by.
    static LOCATION: RefCell<Option<(String, Location)>> = RefCell::default();
    static FORECAST: RefCell<Option<(Instant, Settings, Forecast)>> = RefCell::default();
    static CURRENT: RefCell<Option<Weather>> = RefCell::default();
    static LISTENERS: RefCell<Vec<Box<dyn Fn()>>> = RefCell::default();
}

pub fn current() -> Option<Weather> {
    CURRENT.with(|c| c.borrow().clone())
}

pub fn on_change(f: impl Fn() + 'static) {
    LISTENERS.with(|l| l.borrow_mut().push(Box::new(f)));
}

/// Starts fetching now and then on a timer, sooner after a failure.
pub fn start() {
    glib::spawn_future_local(async {
        let mut retry = RETRY;
        loop {
            let wait = match refresh().await {
                Ok(_) => {
                    retry = RETRY;
                    REFRESH
                }
                Err(err) => {
                    eprintln!("eclipse-shell: weather unavailable: {err}");
                    let wait = retry;
                    retry = (retry * 2).min(REFRESH);
                    wait
                }
            };
            glib::timeout_future(wait).await;
        }
    });
}

/// The last forecast for the current settings, however old, and whether it's
/// still fresh; to show at once while [`refresh`] fetches a newer one.
pub fn cached_forecast() -> Option<(Forecast, bool)> {
    let settings = settings();
    FORECAST.with(|f| {
        f.borrow().as_ref().filter(|(_, fetched_for, _)| *fetched_for == settings).map(|(at, _, f)| (f.clone(), at.elapsed() < FORECAST_FRESH))
    })
}

#[derive(Clone, Deserialize)]
struct Location {
    city: String,
    lat: f64,
    lon: f64,
}

async fn curl(url: &str) -> Result<String, glib::Error> {
    let process = gio::Subprocess::newv(
        &["curl".as_ref(), "-s".as_ref(), "--max-time".as_ref(), "10".as_ref(), url.as_ref()],
        gio::SubprocessFlags::STDOUT_PIPE | gio::SubprocessFlags::STDERR_SILENCE,
    )?;
    let (stdout, _) = process.communicate_utf8_future(None).await?;
    Ok(stdout.map(String::from).unwrap_or_default())
}

#[derive(Deserialize)]
struct Places {
    #[serde(default)]
    results: Vec<Place>,
}

#[derive(Deserialize)]
struct Place {
    name: String,
    admin1: Option<String>,
    country: Option<String>,
    latitude: f64,
    longitude: f64,
}

/// Looks up "Town, Region" by name, preferring a match on the region (state,
/// province or country) when one is given. Results come most populous first.
async fn geocode(query: &str) -> Result<Location, Box<dyn std::error::Error>> {
    let (town, region) = match query.split_once(',') {
        Some((town, region)) => (town.trim(), Some(region.trim().to_lowercase())),
        None => (query.trim(), None),
    };
    let url = format!("https://geocoding-api.open-meteo.com/v1/search?count=10&format=json&name={}", glib::Uri::escape_string(town, None, false));
    let places: Places = serde_json::from_str(&curl(&url).await?)?;
    let in_region = |p: &&Place| {
        region.as_ref().is_none_or(|r| [&p.admin1, &p.country].iter().any(|field| field.as_ref().is_some_and(|f| f.to_lowercase() == *r)))
    };
    let place = places.results.iter().find(in_region).or(places.results.first()).ok_or("place not found")?;
    Ok(Location { city: place.name.clone(), lat: place.latitude, lon: place.longitude })
}

/// Where to forecast for, looked up once for each location setting.
async fn location(place: &str) -> Result<Location, Box<dyn std::error::Error>> {
    if let Some(known) = LOCATION.with(|l| l.borrow().as_ref().filter(|(key, _)| key == place).map(|(_, l)| l.clone())) {
        return Ok(known);
    }
    let location: Location = match place {
        "" => serde_json::from_str(&curl("http://ip-api.com/json/?fields=city,lat,lon").await?)?,
        place => geocode(place).await?,
    };
    LOCATION.with(|l| *l.borrow_mut() = Some((place.to_string(), location.clone())));
    Ok(location)
}

/// The bar's reading, taken from the forecast.
fn reading(f: &Forecast) -> Option<Weather> {
    let today = f.days.first()?;
    Some(Weather {
        temp: format!("{}{}", f.now.temp.round(), f.unit),
        condition: f.now.condition,
        glyph: f.now.glyph,
        city: f.city.clone(),
        sunrise: today.sunrise,
        sunset: today.sunset,
        high: today.high.round() as i32,
        low: today.low.round() as i32,
    })
}

#[derive(Deserialize)]
struct FullForecast {
    current: FullCurrent,
    hourly: Hourly,
    daily: FullDaily,
}

#[derive(Deserialize)]
struct FullCurrent {
    time: String,
    temperature_2m: f64,
    apparent_temperature: f64,
    relative_humidity_2m: f64,
    wind_speed_10m: f64,
    wind_direction_10m: f64,
    weather_code: u32,
    is_day: u8,
}

#[derive(Deserialize)]
struct Hourly {
    time: Vec<String>,
    temperature_2m: Vec<f64>,
    weather_code: Vec<u32>,
    precipitation_probability: Vec<Option<f64>>,
    is_day: Vec<u8>,
}

#[derive(Deserialize)]
struct FullDaily {
    time: Vec<String>,
    weather_code: Vec<u32>,
    temperature_2m_max: Vec<f64>,
    temperature_2m_min: Vec<f64>,
    precipitation_probability_max: Vec<Option<f64>>,
    uv_index_max: Vec<Option<f64>>,
    sunrise: Vec<String>,
    sunset: Vec<String>,
}

/// Fetches the forecast, and with it the current reading, telling whoever
/// listens for the reading.
pub async fn refresh() -> Result<Forecast, Box<dyn std::error::Error>> {
    let settings = settings();
    let location = location(&settings.0).await?;
    let fahrenheit = settings.1;
    let url = format!(
        "https://api.open-meteo.com/v1/forecast?latitude={}&longitude={}&timezone=auto&forecast_days=7\
         &current=temperature_2m,apparent_temperature,relative_humidity_2m,wind_speed_10m,wind_direction_10m,weather_code,is_day\
         &hourly=temperature_2m,weather_code,precipitation_probability,is_day\
         &daily=weather_code,temperature_2m_max,temperature_2m_min,precipitation_probability_max,uv_index_max,sunrise,sunset\
         &temperature_unit={}&wind_speed_unit={}",
        location.lat,
        location.lon,
        if fahrenheit { "fahrenheit" } else { "celsius" },
        if fahrenheit { "mph" } else { "kmh" },
    );
    let raw: FullForecast = serde_json::from_str(&curl(&url).await?)?;
    let forecast = assemble(raw, location.city, fahrenheit).ok_or("incomplete forecast")?;
    let now = reading(&forecast).ok_or("incomplete forecast")?;
    FORECAST.with(|f| *f.borrow_mut() = Some((Instant::now(), settings, forecast.clone())));
    CURRENT.with(|c| *c.borrow_mut() = Some(now));
    LISTENERS.with(|l| l.borrow().iter().for_each(|f| f()));
    Ok(forecast)
}

fn assemble(raw: FullForecast, city: String, fahrenheit: bool) -> Option<Forecast> {
    let (condition, glyph) = describe(raw.current.weather_code);
    let now = Now {
        temp: raw.current.temperature_2m,
        feels_like: raw.current.apparent_temperature,
        condition,
        glyph,
        day: raw.current.is_day == 1,
        humidity: raw.current.relative_humidity_2m,
        wind: raw.current.wind_speed_10m,
        wind_from: raw.current.wind_direction_10m,
        seconds: seconds_of_day(&raw.current.time)?,
    };
    // Hourly times are on the hour; start from the one that's under way.
    let this_hour = raw.current.time.get(..13)?;
    let start = raw.hourly.time.iter().position(|t| t.starts_with(this_hour))?;
    let h = &raw.hourly;
    let hours = (start..(start + HOURS).min(h.time.len()))
        .map(|i| {
            Some(Hour {
                hour: h.time[i].get(11..13)?.parse().ok()?,
                temp: *h.temperature_2m.get(i)?,
                glyph: describe(*h.weather_code.get(i)?).1,
                day: *h.is_day.get(i)? == 1,
                rain: h.precipitation_probability.get(i).copied().flatten().unwrap_or(0.0),
            })
        })
        .collect::<Option<Vec<_>>>()?;
    let d = &raw.daily;
    let days = (0..d.time.len())
        .map(|i| {
            Some(Day {
                weekday: weekday(&d.time[i])?,
                high: *d.temperature_2m_max.get(i)?,
                low: *d.temperature_2m_min.get(i)?,
                glyph: describe(*d.weather_code.get(i)?).1,
                rain: d.precipitation_probability_max.get(i).copied().flatten().unwrap_or(0.0),
                uv: d.uv_index_max.get(i).copied().flatten().unwrap_or(0.0),
                sunrise: seconds_of_day(d.sunrise.get(i)?)?,
                sunset: seconds_of_day(d.sunset.get(i)?)?,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    Some(Forecast { city, unit: if fahrenheit { "°F" } else { "°C" }, wind_unit: if fahrenheit { "mph" } else { "km/h" }, now, hours, days })
}

/// The weekday of a date like "2026-11-11", 0 for Monday.
fn weekday(date: &str) -> Option<u32> {
    let mut parts = date.split('-').map(|p| p.parse::<i32>().ok());
    let (y, m, d) = (parts.next()??, parts.next()??, parts.next()??);
    let date = glib::DateTime::new(&glib::TimeZone::utc(), y, m, d, 0, 0, 0.0).ok()?;
    Some(date.day_of_week() as u32 - 1)
}

/// Open-Meteo returns local times like "2026-11-11T07:02".
fn seconds_of_day(time: &str) -> Option<i32> {
    let clock = time.split('T').nth(1)?;
    let mut parts = clock.split(':').map(|p| p.parse::<i32>().ok());
    Some(parts.next()?? * 3600 + parts.next()?? * 60)
}

/// The US and a couple of others measure in Fahrenheit; go by the locale.
fn uses_fahrenheit() -> bool {
    config::get().weather_fahrenheit
}

/// The default for `weather_fahrenheit`: the locale's measurement region.
pub fn locale_uses_fahrenheit() -> bool {
    let locale = ["LC_MEASUREMENT", "LC_ALL", "LANG"].iter().find_map(|v| std::env::var(v).ok().filter(|l| !l.is_empty())).unwrap_or_default();
    ["_US", "_LR", "_MM"].iter().any(|region| locale.contains(region))
}

/// WMO weather interpretation codes, as Open-Meteo reports them.
fn describe(code: u32) -> (&'static str, Glyph) {
    match code {
        0 => ("Clear", Glyph::Sun),
        1 => ("Mostly clear", Glyph::Sun),
        2 => ("Partly cloudy", Glyph::Cloud),
        3 => ("Cloudy", Glyph::Cloud),
        45 | 48 => ("Fog", Glyph::Fog),
        51..=57 => ("Drizzle", Glyph::Rain),
        61..=67 => ("Rain", Glyph::Rain),
        71..=77 => ("Snow", Glyph::Snow),
        80..=82 => ("Showers", Glyph::Rain),
        85 | 86 => ("Snow showers", Glyph::Snow),
        95..=99 => ("Thunderstorm", Glyph::Storm),
        _ => ("Unknown", Glyph::Cloud),
    }
}

/// Stroked outline icons, 24-unit grid. Sun, cloud, rain, snow and storm are
/// Feather icons (MIT licence, feathericons.com).
fn svg_path(glyph: Glyph) -> &'static str {
    match glyph {
        Glyph::Sun => "M16 12a4 4 0 1 1-8 0a4 4 0 1 1 8 0 M12 1v2 M12 21v2 M4.22 4.22l1.42 1.42 M18.36 18.36l1.42 1.42 M1 12h2 M21 12h2 M4.22 19.78l1.42-1.42 M18.36 5.64l1.42-1.42",
        Glyph::Cloud => "M18 10h-1.26A8 8 0 1 0 9 20h9a5 5 0 0 0 0-10z",
        Glyph::Rain => "M16 13v8 M8 13v8 M12 15v8 M20 16.58A5 5 0 0 0 18 7h-1.26A8 8 0 1 0 4 15.25",
        Glyph::Snow => "M20 17.58A5 5 0 0 0 18 8h-1.26A8 8 0 1 0 4 16.25 M8 16h.01 M8 20h.01 M12 18h.01 M12 22h.01 M16 16h.01 M16 20h.01",
        Glyph::Fog => "M4 9h16 M4 13h16 M7 17h10",
        Glyph::Storm => "M19 16.9A5 5 0 0 0 18 7h-1.26a8 8 0 1 0-11.62 9 M13 11l-4 6h6l-4 6",
    }
}

/// The glyph as a texture `px` pixels square, stroked in `color`.
pub fn glyph_texture(glyph: Glyph, px: i32, color: &str, stroke: f64) -> Option<gtk::gdk::Texture> {
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{px}" height="{px}" viewBox="0 0 24 24" fill="none" stroke="{color}" stroke-width="{stroke}" stroke-linecap="round" stroke-linejoin="round"><path d="{}"/></svg>"#,
        svg_path(glyph)
    );
    gtk::gdk::Texture::from_bytes(&glib::Bytes::from_owned(svg.into_bytes())).ok()
}

/// Where the sun or moon sits within its current phase: `(fraction, is_day)`.
/// Day runs sunrise..sunset; night runs sunset..next sunrise across midnight.
pub fn sky_position(now: i32, sunrise: i32, sunset: i32) -> (f64, bool) {
    const DAY: i32 = 86_400;
    if sunset <= sunrise {
        return (f64::from(now) / f64::from(DAY), (6 * 3600..20 * 3600).contains(&now));
    }
    if (sunrise..sunset).contains(&now) {
        return (f64::from(now - sunrise) / f64::from(sunset - sunrise), true);
    }
    let night = DAY - (sunset - sunrise);
    let into = if now >= sunset { now - sunset } else { now + DAY - sunset };
    (f64::from(into) / f64::from(night), false)
}
