//! Radio Record web API: station catalog, "now playing" data, local caching
//! and the background service thread that keeps both up to date.

use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};



use crate::images::{self, ImageResult};

pub const STATIONS_URL: &str = "https://www.radiorecord.ru/api/stations/";
pub const NOW_URL: &str = "https://www.radiorecord.ru/api/stations/now/";
const USER_AGENT: &str = concat!("rr-player/", env!("CARGO_PKG_VERSION"));

/// How often the station list is re-downloaded.
const CATALOG_REFRESH: Duration = Duration::from_secs(6 * 60 * 60);
/// Retry delay after a failed station list download.
const CATALOG_RETRY: Duration = Duration::from_secs(60);
/// How often "now playing" is polled while the window is visible or audio plays.
const NOW_REFRESH: Duration = Duration::from_secs(15);

// ---------------------------------------------------------------------------
// Paths

fn base_dir(var: &str) -> PathBuf {
    let base = std::env::var_os(var)
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from))
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."));
    let dir = base.join("rr-player");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// Settings + cached station list (`%APPDATA%\rr-player`).
pub fn data_dir() -> PathBuf {
    base_dir("APPDATA")
}

/// Disposable cache, e.g. logos (`%LOCALAPPDATA%\rr-player`).
pub fn cache_dir() -> PathBuf {
    base_dir("LOCALAPPDATA")
}

// ---------------------------------------------------------------------------
// HTTP

pub fn api_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .user_agent(USER_AGENT)
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_global(Some(Duration::from_secs(30)))
        .build()
        .into()
}

/// Agent for endless audio streams: no global deadline, but a stall detector.
pub fn stream_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .user_agent(USER_AGENT)
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_recv_response(Some(Duration::from_secs(10)))
        .timeout_per_read(Some(Duration::from_secs(12)))
        .max_idle_connections(0)
        .build()
        .into()
}

pub fn get_bytes(agent: &ureq::Agent, url: &str, limit: u64) -> Result<Vec<u8>, String> {
    let mut resp = agent.get(url).call().map_err(|e| e.to_string())?;
    resp.body_mut()
        .with_config()
        .limit(limit)
        .read_to_vec()
        .map_err(|e| e.to_string())
}

fn get_text(agent: &ureq::Agent, url: &str) -> Result<String, String> {
    let mut resp = agent
        .get(url)
        .header("Accept", "application/json")
        .call()
        .map_err(|e| e.to_string())?;
    resp.body_mut()
        .with_config()
        .limit(16 << 20)
        .read_to_string()
        .map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------
// Data model

#[derive(Deserialize, Clone, Debug)]
pub struct Genre {
    pub id: u32,
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Deserialize, Clone, Debug)]
pub struct Station {
    pub id: u32,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub tooltip: Option<String>,
    #[serde(default)]
    pub sort: Option<i64>,
    #[serde(default)]
    pub icon_fill_colored: Option<String>,
    #[serde(default)]
    pub icon_fill_white: Option<String>,
    #[serde(default)]
    pub stream_64: Option<String>,
    #[serde(default)]
    pub stream_128: Option<String>,
    #[serde(default)]
    pub stream_320: Option<String>,
    #[serde(default)]
    pub genre: Vec<Genre>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, Deserialize, Default)]
pub enum Quality {
    Low,
    Mid,
    #[default]
    High,
}

impl Quality {
    pub fn label(self) -> &'static str {
        match self {
            Quality::Low => "32 kbps",
            Quality::Mid => "64 kbps",
            Quality::High => "96 kbps",
        }
    }
    pub fn next(self) -> Self {
        match self {
            Quality::Low => Quality::Mid,
            Quality::Mid => Quality::High,
            Quality::High => Quality::Low,
        }
    }
}

impl Station {
    pub fn name(&self) -> &str {
        self.title.as_deref().unwrap_or("")
    }
    pub fn description(&self) -> &str {
        self.tooltip.as_deref().unwrap_or("")
    }
    pub fn logo_url(&self) -> Option<&str> {
        self.icon_fill_colored
            .as_deref()
            .or(self.icon_fill_white.as_deref())
            .filter(|u| !u.is_empty())
    }
    pub fn stream_url(&self, q: Quality) -> Option<&str> {
        let order = match q {
            Quality::High => [&self.stream_320, &self.stream_128, &self.stream_64],
            Quality::Mid => [&self.stream_128, &self.stream_320, &self.stream_64],
            Quality::Low => [&self.stream_64, &self.stream_128, &self.stream_320],
        };
        order
            .into_iter()
            .filter_map(|u| u.as_deref())
            .find(|u| !u.is_empty())
    }
}

#[derive(Clone, Debug, Default)]
pub struct Catalog {
    pub stations: Vec<Station>,
    pub genres: Vec<Genre>,
}

#[derive(Deserialize)]
struct StationsResp {
    result: StationsResult,
}

#[derive(Deserialize)]
struct StationsResult {
    #[serde(default)]
    genre: Vec<Genre>,
    stations: Vec<Station>,
}

fn parse_catalog(json: &str) -> Result<Catalog, String> {
    let resp: StationsResp = serde_json::from_str(json).map_err(|e| e.to_string())?;
    let mut stations = resp.result.stations;
    stations.retain(|s| s.stream_url(Quality::High).is_some());
    stations.sort_by_key(|s| s.sort.unwrap_or(i64::MAX));
    let used: HashSet<u32> = stations
        .iter()
        .flat_map(|s| s.genre.iter().map(|g| g.id))
        .collect();
    let genres = resp
        .result
        .genre
        .into_iter()
        .filter(|g| used.contains(&g.id) && g.name.as_deref().is_some_and(|n| !n.is_empty()))
        .collect();
    Ok(Catalog { stations, genres })
}

fn catalog_cache_path() -> PathBuf {
    data_dir().join("stations.json")
}

pub fn load_cached_catalog() -> Option<Catalog> {
    let json = std::fs::read_to_string(catalog_cache_path()).ok()?;
    parse_catalog(&json).ok().filter(|c| !c.stations.is_empty())
}

fn fetch_catalog(agent: &ureq::Agent) -> Result<Catalog, String> {
    let json = get_text(agent, STATIONS_URL)?;
    let catalog = parse_catalog(&json)?;
    if catalog.stations.is_empty() {
        return Err("Empty station list".into());
    }
    let path = catalog_cache_path();
    let tmp = path.with_extension("tmp");
    if std::fs::write(&tmp, json.as_bytes()).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
    Ok(catalog)
}

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Track {
    #[serde(default)]
    pub artist: Option<String>,
    #[serde(default)]
    pub song: Option<String>,
    #[serde(default)]
    pub image100: Option<String>,
    #[serde(default)]
    pub image200: Option<String>,
}

impl Track {
    pub fn artist(&self) -> &str {
        self.artist.as_deref().unwrap_or("").trim()
    }
    pub fn song(&self) -> &str {
        self.song.as_deref().unwrap_or("").trim()
    }
    pub fn is_empty(&self) -> bool {
        self.artist().is_empty() && self.song().is_empty()
    }
    /// "Artist – Song" (or whichever part is present).
    pub fn line(&self) -> String {
        match (self.artist(), self.song()) {
            ("", s) => s.to_owned(),
            (a, "") => a.to_owned(),
            (a, s) => format!("{a} – {s}"),
        }
    }
    pub fn cover_url(&self) -> Option<&str> {
        self.image200
            .as_deref()
            .or(self.image100.as_deref())
            .filter(|u| u.starts_with("http"))
    }
}

fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    s.replace("&quot;", "\"")
        .replace("&#039;", "'")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

fn fetch_now(agent: &ureq::Agent) -> Result<HashMap<u32, Track>, String> {
    #[derive(Deserialize)]
    struct Resp {
        result: Vec<Item>,
    }
    #[derive(Deserialize)]
    struct Item {
        id: u32,
        #[serde(default)]
        track: serde_json::Value,
    }

    let json = get_text(agent, NOW_URL)?;
    let resp: Resp = serde_json::from_str(&json).map_err(|e| e.to_string())?;
    let mut map = HashMap::with_capacity(resp.result.len());
    for item in resp.result {
        if let Ok(mut track) = serde_json::from_value::<Track>(item.track) {
            track.artist = track.artist.map(|a| decode_entities(&a));
            track.song = track.song.map(|s| decode_entities(&s));
            if !track.is_empty() {
                map.insert(item.id, track);
            }
        }
    }
    Ok(map)
}

// ---------------------------------------------------------------------------
// Background service

pub enum Msg {
    Catalog(Catalog),
    CatalogError(String),
    Now(HashMap<u32, Track>),
    NowError,
    Image(ImageResult),
}

pub enum Cmd {
    RefreshNow,
}

/// Spawns the thread that refreshes the station list (every few hours) and
/// "now playing" (every few seconds while `active` is set).
pub fn spawn_service(
    agent: ureq::Agent,
    tx: Sender<Msg>,
    ctx: egui::Context,
    active: Arc<AtomicBool>,
) -> Sender<Cmd> {
    let (cmd_tx, cmd_rx) = mpsc::channel::<Cmd>();
    let spawned = thread::Builder::new()
        .name("rr-service".into())
        .spawn(move || {
            let mut next_catalog = Instant::now();
            let mut next_now = Instant::now();
            loop {
                if Instant::now() >= next_catalog {
                    let msg = match fetch_catalog(&agent) {
                        Ok(catalog) => {
                            images::prune_logo_cache(&catalog.stations);
                            next_catalog = Instant::now() + CATALOG_REFRESH;
                            Msg::Catalog(catalog)
                        }
                        Err(e) => {
                            next_catalog = Instant::now() + CATALOG_RETRY;
                            Msg::CatalogError(e)
                        }
                    };
                    if tx.send(msg).is_err() {
                        break;
                    }
                    ctx.request_repaint();
                }

                if active.load(Ordering::Relaxed) && Instant::now() >= next_now {
                    let msg = match fetch_now(&agent) {
                        Ok(now) => Msg::Now(now),
                        Err(_) => Msg::NowError,
                    };
                    next_now = Instant::now() + NOW_REFRESH;
                    if tx.send(msg).is_err() {
                        break;
                    }
                    ctx.request_repaint();
                }

                match cmd_rx.recv_timeout(Duration::from_secs(1)) {
                    Ok(Cmd::RefreshNow) => next_now = Instant::now(),
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }
        });
    if let Err(e) = spawned {
        eprintln!("service thread: {e}");
    }
    cmd_tx
}
