//! Current weather from Open-Meteo (free, no API key). Source id: "weather:LAT,LON".

use super::{LiveService, v};
use crate::util::JsonExt;
use crate::{log_info, tr};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

const REFRESH: Duration = Duration::from_secs(15 * 60);

pub fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(concat!("PadNook/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap()
}

pub struct WeatherService {
    live: Arc<LiveService>,
    client: reqwest::Client,
    sources: Mutex<HashSet<String>>,
    last_fetch: Mutex<HashMap<String, Instant>>,
}

impl WeatherService {
    pub fn new(live: Arc<LiveService>) -> Arc<Self> {
        Arc::new(Self { live, client: http_client(), sources: Mutex::new(HashSet::new()), last_fetch: Mutex::new(HashMap::new()) })
    }

    pub fn start(self: &Arc<Self>) {
        let me = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(2)).await;
            loop {
                me.poll().await;
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
        });
    }

    pub fn set_referenced(self: &Arc<Self>, all: &HashSet<String>) {
        *self.sources.lock() = all.iter().filter(|s| s.starts_with("weather:")).cloned().collect();
        let me = self.clone();
        tokio::spawn(async move { me.poll().await });
    }

    async fn poll(&self) {
        let due: Vec<String> = {
            let srcs = self.sources.lock().clone();
            let mut lf = self.last_fetch.lock();
            let due: Vec<String> = srcs.into_iter().filter(|s| lf.get(s).is_none_or(|t| t.elapsed() > REFRESH)).collect();
            for s in &due {
                lf.insert(s.clone(), Instant::now());
            }
            due
        };
        for source in due {
            if let Err(e) = self.fetch(&source).await {
                log_info!("Weather fetch failed for {source}: {e}");
                // retry in ~2 minutes
                self.last_fetch.lock().insert(source, Instant::now() - REFRESH + Duration::from_secs(120));
            }
        }
    }

    async fn fetch(&self, source: &str) -> anyhow::Result<()> {
        let mut parts = source[8..].split(',');
        let (Some(Ok(lat)), Some(Ok(lon))) = (parts.next().map(|s| s.trim().parse::<f64>()), parts.next().map(|s| s.trim().parse::<f64>())) else {
            return Ok(());
        };
        let url = format!(
            "https://api.open-meteo.com/v1/forecast?latitude={lat:.4}&longitude={lon:.4}&current=temperature_2m,apparent_temperature,relative_humidity_2m,weather_code,is_day,wind_speed_10m&daily=temperature_2m_max,temperature_2m_min&forecast_days=1&timezone=auto"
        );
        let json: Value = self.client.get(url).send().await?.error_for_status()?.json().await?;
        let Some(cur) = json.get("current") else { return Ok(()) };
        let temp = cur.num("temperature_2m").unwrap_or(0.0);
        let code = cur.int("weather_code").unwrap_or(0);
        let day = cur.int("is_day").unwrap_or(1) == 1;
        let (desc, emoji) = describe(code, day);
        let max = json.get("daily").and_then(|d| d.get("temperature_2m_max")).and_then(|a| a.get(0)).and_then(Value::as_f64);
        let min = json.get("daily").and_then(|d| d.get("temperature_2m_min")).and_then(|a| a.get(0)).and_then(Value::as_f64);
        let mut val = v(format!("{temp:.0}°"))
            .value(temp)
            .sub(desc)
            .icon(emoji)
            .set("code", json!(code))
            .set("humidity", json!(cur.num("relative_humidity_2m")))
            .set("feels", json!(cur.num("apparent_temperature").map(f64::round)))
            .set("wind", json!(cur.num("wind_speed_10m").map(f64::round)));
        if let (Some(mx), Some(mn)) = (max, min) {
            val = val.set("range", json!(format!("{mn:.0}° / {mx:.0}°")));
        }
        self.live.publish(source.to_string(), val.j());
        Ok(())
    }
}

/// Place search for the editor (Open-Meteo geocoding).
pub async fn search(query: &str) -> anyhow::Result<Value> {
    let url = format!("https://geocoding-api.open-meteo.com/v1/search?name={}&count=8&language=it&format=json", urlencoding::encode(query));
    let json: Value = http_client().get(url).send().await?.error_for_status()?.json().await?;
    let mut res = Vec::new();
    for r in json.arr("results").into_iter().flatten() {
        let region: Vec<&str> = [r.s("admin1"), r.s("country")].into_iter().flatten().filter(|s| !s.is_empty()).collect();
        res.push(json!({
            "name": r.s("name"),
            "region": region.join(", "),
            "lat": (r.num("latitude").unwrap_or(0.0) * 10000.0).round() / 10000.0,
            "lon": (r.num("longitude").unwrap_or(0.0) * 10000.0).round() / 10000.0,
        }));
    }
    Ok(Value::Array(res))
}

fn describe(code: i64, day: bool) -> (String, &'static str) {
    match code {
        0 => (tr!("Sereno"), if day { "☀️" } else { "🌙" }),
        1 => (tr!("Poco nuvoloso"), if day { "🌤️" } else { "🌙" }),
        2 => (tr!("Parz. nuvoloso"), "⛅"),
        3 => (tr!("Coperto"), "☁️"),
        45 | 48 => (tr!("Nebbia"), "🌫️"),
        51 | 53 | 55 | 56 | 57 => (tr!("Pioviggine"), "🌦️"),
        61 | 63 | 65 | 66 | 67 => (tr!("Pioggia"), "🌧️"),
        71 | 73 | 75 | 77 => (tr!("Neve"), "🌨️"),
        80..=82 => (tr!("Rovesci"), "🌦️"),
        85 | 86 => (tr!("Rovesci di neve"), "❄️"),
        95 | 96 | 99 => (tr!("Temporale"), "⛈️"),
        _ => ("—".into(), "🌡️"),
    }
}
