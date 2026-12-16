//! World radio directory support, backed by the Radio Browser API.
//!
//! The directory is a free, community-maintained list of internet radio
//! stations. This module keeps the HTTP and data-model side small so the TUI
//! can browse countries, genres and station searches without blocking.

use std::collections::HashMap;
use std::io::Read;
use std::sync::OnceLock;
use std::time::Duration;

use ratatui::widgets::TableState;
use serde::Deserialize;

use crate::model::Track;

const BASE: &str = "https://de1.api.radio-browser.info/json";
const UA: &str = concat!("drift/", env!("CARGO_PKG_VERSION"));
const MAX_BODY: u64 = 16 * 1024 * 1024;
const STATION_LIMIT: usize = 200;
const TAG_LIMIT: usize = 100_000;

/// A station from the Radio Browser directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Station {
    pub name: String,
    pub url: String,
    pub country: String,
    pub country_code: String,
    pub state: String,
    pub tags: String,
    pub codec: String,
    pub bitrate: u32,
    pub votes: i64,
    pub homepage: String,
}

impl Station {
    /// The track representation used by Drift's queue, history and player.
    /// Radio streams have no YouTube id, so the stream URL doubles as their
    /// stable id.
    pub fn track(&self) -> Track {
        let mut details = Vec::new();
        let country = display_country_name(&self.country);
        if !country.is_empty() {
            details.push(country);
        }
        if !self.state.is_empty() {
            details.push(self.state.clone());
        }
        if !self.tags.is_empty() {
            details.push(self.tags.split(',').take(3).collect::<Vec<_>>().join(", "));
        }
        if self.bitrate > 0 {
            let codec = if self.codec.is_empty() {
                String::new()
            } else {
                format!(" {}", self.codec)
            };
            details.push(format!("{}{}k", self.bitrate, codec));
        }
        let artist = if details.is_empty() {
            "Internet radio".to_string()
        } else {
            details.join(" · ")
        };
        Track {
            id: self.url.clone(),
            title: self.name.clone(),
            artist: artist.clone(),
            artists: vec![artist],
            album: None,
            duration: None,
            stream_url: Some(self.url.clone()),
        }
    }
}

/// One entry in the directory's country index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Country {
    pub name: String,
    pub code: String,
    pub station_count: u64,
    pub region: String,
}

/// One entry in the directory's tag index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tag {
    pub name: String,
    pub station_count: u64,
}

/// Orders accepted by the directory's station search endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortOrder {
    Votes,
    Clicks,
    Trend,
    Name,
    Random,
}

impl SortOrder {
    pub const ALL: [SortOrder; 5] = [
        SortOrder::Votes,
        SortOrder::Clicks,
        SortOrder::Trend,
        SortOrder::Name,
        SortOrder::Random,
    ];

    pub fn api(self) -> &'static str {
        match self {
            SortOrder::Votes => "votes",
            SortOrder::Clicks => "clickcount",
            SortOrder::Trend => "clicktrend",
            SortOrder::Name => "name",
            SortOrder::Random => "random",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            SortOrder::Votes => "Most Voted",
            SortOrder::Clicks => "Most Listened",
            SortOrder::Trend => "Trending",
            SortOrder::Name => "By Name",
            SortOrder::Random => "Random",
        }
    }

    pub fn next(self) -> SortOrder {
        let i = Self::ALL
            .iter()
            .position(|order| *order == self)
            .unwrap_or(0);
        Self::ALL[(i + 1) % Self::ALL.len()]
    }
}

/// A server-side station query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StationQuery {
    pub name: String,
    pub tag: Option<String>,
    pub country_code: Option<String>,
    pub state: Option<String>,
    pub order: SortOrder,
    pub offset: usize,
    pub limit: usize,
}

impl Default for StationQuery {
    fn default() -> Self {
        Self {
            name: String::new(),
            tag: None,
            country_code: None,
            state: None,
            order: SortOrder::Votes,
            offset: 0,
            limit: STATION_LIMIT,
        }
    }
}

/// What the station pane is currently showing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Filter {
    Top,
    Country { code: String, name: String },
    Tag(String),
    Search(String),
}

impl Filter {
    pub fn label(&self) -> String {
        match self {
            Filter::Top => "Top stations".into(),
            Filter::Country { name, .. } => name.clone(),
            Filter::Tag(tag) => format!("Genre: {tag}"),
            Filter::Search(query) => format!("Search: {query}"),
        }
    }

    pub fn query(&self, order: SortOrder) -> StationQuery {
        match self {
            Filter::Top => StationQuery {
                order,
                ..StationQuery::default()
            },
            Filter::Country { code, .. } => StationQuery {
                country_code: Some(code.clone()),
                order,
                ..StationQuery::default()
            },
            Filter::Tag(tag) => StationQuery {
                tag: Some(tag.clone()),
                order,
                ..StationQuery::default()
            },
            Filter::Search(name) => StationQuery {
                name: name.clone(),
                order,
                ..StationQuery::default()
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Countries,
    Tags,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Sidebar,
    Stations,
}

/// The TUI's radio-browser state. Network work lives in `App`; this type only
/// holds data and selection so it stays easy to test.
pub struct Browser {
    pub tab: Tab,
    pub focus: Focus,
    pub countries: Vec<Country>,
    pub tags: Vec<Tag>,
    pub stations: Vec<Station>,
    pub country_state: TableState,
    pub tag_state: TableState,
    pub station_state: TableState,
    pub filter: Filter,
    pub sort: SortOrder,
    pub countries_loading: bool,
    pub tags_loading: bool,
    pub stations_loading: bool,
    pub searching: bool,
    pub search_buf: String,
}

impl Default for Browser {
    fn default() -> Self {
        Self {
            tab: Tab::Countries,
            focus: Focus::Sidebar,
            countries: Vec::new(),
            tags: Vec::new(),
            stations: Vec::new(),
            country_state: TableState::default(),
            tag_state: TableState::default(),
            station_state: TableState::default(),
            filter: Filter::Top,
            sort: SortOrder::Votes,
            countries_loading: false,
            tags_loading: false,
            stations_loading: false,
            searching: false,
            search_buf: String::new(),
        }
    }
}

impl Browser {
    pub fn selected_country(&self) -> Option<&Country> {
        self.country_state
            .selected()
            .and_then(|i| self.countries.get(i))
    }

    pub fn selected_tag(&self) -> Option<&Tag> {
        self.tag_state.selected().and_then(|i| self.tags.get(i))
    }

    pub fn selected_station(&self) -> Option<&Station> {
        self.station_state
            .selected()
            .and_then(|i| self.stations.get(i))
    }

    pub fn sidebar_len(&self) -> usize {
        match self.tab {
            Tab::Countries => self.countries.len(),
            Tab::Tags => self.tags.len(),
        }
    }

    pub fn sidebar_selected(&self) -> usize {
        match self.tab {
            Tab::Countries => self.country_state.selected().unwrap_or(0),
            Tab::Tags => self.tag_state.selected().unwrap_or(0),
        }
    }

    pub fn select_sidebar(&mut self, i: usize) {
        let len = self.sidebar_len();
        let value = if len == 0 { None } else { Some(i.min(len - 1)) };
        match self.tab {
            Tab::Countries => self.country_state.select(value),
            Tab::Tags => self.tag_state.select(value),
        }
    }
}

#[derive(Debug, Deserialize)]
struct RawCountry {
    #[serde(default)]
    name: Option<String>,
    #[serde(default, rename = "iso_3166_1")]
    code: Option<String>,
    #[serde(default)]
    stationcount: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct RawTag {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    stationcount: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct RawStation {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    url_resolved: Option<String>,
    #[serde(default)]
    country: Option<String>,
    #[serde(default)]
    countrycode: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    tags: Option<String>,
    #[serde(default)]
    codec: Option<String>,
    #[serde(default)]
    bitrate: Option<u32>,
    #[serde(default)]
    votes: Option<i64>,
    #[serde(default)]
    homepage: Option<String>,
}

fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::AgentBuilder::new()
            .timeout(Duration::from_secs(15))
            .user_agent(UA)
            .build()
    })
}

fn get_json<T: for<'de> Deserialize<'de>>(url: &str) -> Result<T, String> {
    let response = agent().get(url).call().map_err(|error| match error {
        ureq::Error::Status(code, _) => format!("HTTP {code}"),
        ureq::Error::Transport(error) => error.to_string(),
    })?;
    let mut body = Vec::new();
    response
        .into_reader()
        .take(MAX_BODY)
        .read_to_end(&mut body)
        .map_err(|error| format!("could not read response: {error}"))?;
    serde_json::from_slice(&body).map_err(|error| format!("invalid response: {error}"))
}

/// Fetch the directory's country index, folded and grouped for display.
pub fn fetch_countries() -> Result<Vec<Country>, String> {
    let raw: Vec<RawCountry> = get_json(&format!("{BASE}/countries"))?;
    let mut countries: Vec<Country> = Vec::new();
    let mut by_code: HashMap<String, usize> = HashMap::new();
    for entry in raw {
        let code = normalize_country_code(entry.code.as_deref().unwrap_or(""));
        if code.is_empty() {
            continue;
        }
        let count = entry.stationcount.unwrap_or(0);
        if let Some(&i) = by_code.get(&code) {
            countries[i].station_count = countries[i].station_count.saturating_add(count);
            continue;
        }
        by_code.insert(code.clone(), countries.len());
        countries.push(Country {
            name: display_country_name(entry.name.as_deref().unwrap_or("")),
            region: region(&code).to_string(),
            code,
            station_count: count,
        });
    }
    countries.sort_by(|a, b| {
        region_rank(&a.region)
            .cmp(&region_rank(&b.region))
            .then_with(|| b.station_count.cmp(&a.station_count))
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(countries)
}

/// Fetch the complete community tag index, most-used tags first.
pub fn fetch_tags() -> Result<Vec<Tag>, String> {
    let url =
        format!("{BASE}/tags?order=stationcount&reverse=true&hidebroken=true&limit={TAG_LIMIT}");
    let raw: Vec<RawTag> = get_json(&url)?;
    let mut tags: Vec<Tag> = Vec::new();
    let mut by_name: HashMap<String, usize> = HashMap::new();
    for entry in raw {
        let name = entry.name.as_deref().unwrap_or("").trim();
        let count = entry.stationcount.unwrap_or(0);
        if name.is_empty() || count == 0 {
            continue;
        }
        let key = name.to_lowercase();
        if let Some(&i) = by_name.get(&key) {
            tags[i].station_count = tags[i].station_count.saturating_add(count);
            continue;
        }
        by_name.insert(key, tags.len());
        tags.push(Tag {
            name: name.to_string(),
            station_count: count,
        });
    }
    tags.sort_by(|a, b| {
        b.station_count
            .cmp(&a.station_count)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(tags)
}

/// Query stations. Entries that are not playable HTTP(S) streams are dropped,
/// as are duplicate URLs in the same response.
pub fn search_stations(query: &StationQuery) -> Result<Vec<Station>, String> {
    let url = station_url(query);
    let raw: Vec<RawStation> = get_json(&url)?;
    let mut stations = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for entry in raw {
        let Some(station) = station_from_raw(entry) else {
            continue;
        };
        if seen.insert(station.url.clone()) {
            stations.push(station);
        }
    }
    Ok(stations)
}

fn station_from_raw(entry: RawStation) -> Option<Station> {
    let station = Station {
        name: entry.name.unwrap_or_default().trim().to_string(),
        url: entry.url_resolved.unwrap_or_default().trim().to_string(),
        country: display_country_name(entry.country.as_deref().unwrap_or("")),
        country_code: normalize_country_code(entry.countrycode.as_deref().unwrap_or("")),
        state: entry.state.unwrap_or_default().trim().to_string(),
        tags: entry.tags.unwrap_or_default().trim().to_string(),
        codec: entry.codec.unwrap_or_default().trim().to_string(),
        bitrate: entry.bitrate.unwrap_or(0),
        votes: entry.votes.unwrap_or(0),
        homepage: entry.homepage.unwrap_or_default().trim().to_string(),
    };
    (!station.name.is_empty() && is_streamable_url(&station.url)).then_some(station)
}

fn station_url(query: &StationQuery) -> String {
    let limit = if query.limit == 0 {
        STATION_LIMIT
    } else {
        query.limit
    };
    let mut params: Vec<(&str, String)> = vec![
        ("limit", limit.to_string()),
        ("offset", query.offset.to_string()),
        ("order", query.order.api().to_string()),
        ("hidebroken", "true".into()),
    ];
    if !matches!(query.order, SortOrder::Name | SortOrder::Random) {
        params.push(("reverse", "true".into()));
    }
    let name = query.name.trim();
    if !name.is_empty() {
        params.push(("name", name.to_string()));
    }
    if let Some(tag) = query
        .tag
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        params.push(("tag", tag.to_string()));
        params.push(("tagExact", "true".into()));
    }
    if let Some(code) = query
        .country_code
        .as_deref()
        .map(normalize_country_code)
        .filter(|code| !code.is_empty())
    {
        params.push(("countrycode", code));
    }
    if let Some(state) = query
        .state
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        params.push(("state", state.to_string()));
        params.push(("stateExact", "true".into()));
    }
    let query: Vec<String> = params
        .into_iter()
        .map(|(key, value)| format!("{key}={}", encode(&value)))
        .collect();
    format!("{BASE}/stations/search?{}", query.join("&"))
}

fn encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Radio Browser is a public directory, so require a real HTTP(S) URL before
/// turning an entry into something mpv will open.
pub fn is_streamable_url(raw: &str) -> bool {
    let raw = raw.trim();
    let Some((scheme, rest)) = raw.split_once("://") else {
        return false;
    };
    if !matches!(scheme.to_ascii_lowercase().as_str(), "http" | "https") {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("").trim();
    !authority.is_empty()
        && !authority.starts_with('/')
        && !authority.chars().any(char::is_whitespace)
}

pub fn normalize_country_code(code: &str) -> String {
    let code = code.trim().to_ascii_uppercase();
    if code.len() != 2 || code == "XX" || !code.bytes().all(|byte| byte.is_ascii_uppercase()) {
        return String::new();
    }
    code
}

pub fn display_country_name(name: &str) -> String {
    let name = name.trim();
    name.strip_prefix("The ").unwrap_or(name).to_string()
}

/// Broad region for a country code, used to group the country browser.
pub fn region(code: &str) -> &'static str {
    let code = normalize_country_code(code);
    if code.is_empty() {
        return "";
    }
    for (region, codes) in [
        (
            "Africa",
            "AO BF BI BJ BW CD CF CG CI CM CV DJ DZ EG EH ER ET GA GH GM GN GQ GW KE KM LR LS LY MA MG ML MR MU MW MZ NA NE NG RE RW SC SD SH SL SN SO SS ST SZ TD TG TN TZ UG YT ZA ZM ZW",
        ),
        (
            "Americas",
            "AG AI AR AW BB BL BM BO BQ BR BS BZ CA CL CO CR CU CW DM DO EC FK GD GF GL GP GS GT GY HN HT JM KN KY LC MF MQ MS MX NI PA PE PM PR PY SR SV SX TC TT US UY VC VE VG VI",
        ),
        (
            "Asia",
            "AE AF AM AZ BD BH BN BT CN CY GE HK ID IL IN IO IQ IR JO JP KG KH KP KR KW KZ LA LB LK MM MN MO MV MY NP OM PH PK PS QA SA SG SY TH TJ TL TM TW UZ VN YE",
        ),
        (
            "Europe",
            "AD AL AT AX BA BE BG BY CH CZ DE DK EE ES FI FO FR GB GG GI GR HR HU IE IM IS IT JE LI LT LU LV MC MD ME MK MT NL NO PL PT RO RS RU SE SI SJ SK SM TR UA VA XK",
        ),
        (
            "Oceania",
            "AS AU CC CK CX FJ FM GU KI MH MP NC NF NR NU NZ PF PG PN PW SB TK TO TV UM VU WF WS",
        ),
        ("Antarctica", "AQ TF"),
    ] {
        if codes.split_whitespace().any(|candidate| candidate == code) {
            return region;
        }
    }
    ""
}

fn region_rank(region: &str) -> usize {
    match region {
        "Africa" => 0,
        "Americas" => 1,
        "Asia" => 2,
        "Europe" => 3,
        "Oceania" => 4,
        "Antarctica" => 5,
        _ => 6,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_urls_are_strictly_http() {
        for url in [
            "http://example.com/live",
            "https://example.com/live?x=1",
            "HTTP://radio.example:8000/stream",
        ] {
            assert!(is_streamable_url(url), "{url}");
        }
        for url in [
            "",
            "example.com/live",
            "ftp://example.com/live",
            "file:///etc/passwd",
            "ssh://example.com/live",
            "http://",
            "http:///live",
            "http://exa mple.com/live",
        ] {
            assert!(!is_streamable_url(url), "{url}");
        }
    }

    #[test]
    fn country_codes_are_normalized() {
        assert_eq!(normalize_country_code(" no "), "NO");
        assert_eq!(normalize_country_code("de"), "DE");
        assert_eq!(normalize_country_code("XX"), "");
        assert_eq!(normalize_country_code("USA"), "");
        assert_eq!(normalize_country_code("1A"), "");
        assert_eq!(
            display_country_name("The United States Of America"),
            "United States Of America"
        );
        assert_eq!(display_country_name(" Norway "), "Norway");
        assert_eq!(region("NO"), "Europe");
        assert_eq!(region("us"), "Americas");
        assert_eq!(region("ZZ"), "");
    }

    #[test]
    fn query_parameters_match_the_directory() {
        let query = StationQuery {
            name: "Radio One".into(),
            tag: Some("jazz".into()),
            country_code: Some("no".into()),
            order: SortOrder::Votes,
            ..StationQuery::default()
        };
        let url = station_url(&query);
        assert!(url.starts_with("https://de1.api.radio-browser.info/json/stations/search?"));
        assert!(url.contains("limit=200"));
        assert!(url.contains("order=votes"));
        assert!(url.contains("reverse=true"));
        assert!(url.contains("name=Radio%20One"));
        assert!(url.contains("tag=jazz"));
        assert!(url.contains("tagExact=true"));
        assert!(url.contains("countrycode=NO"));

        let by_name = StationQuery {
            order: SortOrder::Name,
            ..StationQuery::default()
        };
        assert!(!station_url(&by_name).contains("reverse=true"));
        let random = StationQuery {
            order: SortOrder::Random,
            ..StationQuery::default()
        };
        assert!(!station_url(&random).contains("reverse=true"));
    }

    #[test]
    fn station_json_is_filtered_and_mapped_to_tracks() {
        let raw: Vec<RawStation> = serde_json::from_str(
            r#"[
                {"name":"Good FM","url_resolved":"https://radio.example/live","country":"The Norway","countrycode":"no","state":"Oslo","tags":"jazz, smooth","codec":"MP3","bitrate":128,"votes":10},
                {"name":"Duplicate","url_resolved":"https://radio.example/live"},
                {"name":"Bad","url_resolved":"ftp://radio.example/live"},
                {"name":"No URL"},
                {"name":"","url_resolved":"https://empty.example/live"}
            ]"#,
        )
        .unwrap();
        let stations: Vec<Station> = raw.into_iter().filter_map(station_from_raw).collect();
        assert_eq!(stations.len(), 2);
        assert_eq!(stations[0].country, "Norway");
        let track = stations[0].track();
        assert_eq!(track.id, "https://radio.example/live");
        assert_eq!(
            track.stream_url.as_deref(),
            Some("https://radio.example/live")
        );
        assert!(track.artist.contains("Norway"));
        assert!(track.artist.contains("jazz"));
        assert!(track.artist.contains("128"));
        assert!(track.is_stream());
    }

    #[test]
    fn countries_are_folded_and_grouped() {
        let raw: Vec<RawCountry> = serde_json::from_str(
            r#"[
                {"name":"Norway","iso_3166_1":"NO","stationcount":100},
                {"name":"norway","iso_3166_1":"no","stationcount":50},
                {"name":"Unknown","iso_3166_1":"XX","stationcount":9},
                {"name":"Nowhere","iso_3166_1":"","stationcount":9},
                {"name":"The United States Of America","iso_3166_1":"US","stationcount":200}
            ]"#,
        )
        .unwrap();
        let mut countries: Vec<Country> = Vec::new();
        let mut by_code: HashMap<String, usize> = HashMap::new();
        for entry in raw {
            let code = normalize_country_code(entry.code.as_deref().unwrap_or(""));
            if code.is_empty() {
                continue;
            }
            let count = entry.stationcount.unwrap_or(0);
            if let Some(&i) = by_code.get(&code) {
                countries[i].station_count += count;
                continue;
            }
            by_code.insert(code.clone(), countries.len());
            countries.push(Country {
                name: display_country_name(entry.name.as_deref().unwrap_or("")),
                region: region(&code).to_string(),
                code,
                station_count: count,
            });
        }
        assert_eq!(countries.len(), 2);
        let norway = countries.iter().find(|c| c.code == "NO").unwrap();
        assert_eq!(norway.station_count, 150);
        let us = countries.iter().find(|c| c.code == "US").unwrap();
        assert_eq!(us.name, "United States Of America");
        assert_eq!(us.region, "Americas");
    }

    #[test]
    fn sort_order_cycles() {
        assert_eq!(SortOrder::Votes.next(), SortOrder::Clicks);
        assert_eq!(SortOrder::Random.next(), SortOrder::Votes);
        assert_eq!(SortOrder::Name.label(), "By Name");
    }
}
