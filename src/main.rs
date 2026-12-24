//! wows-lineup: battle-start teammate/opponent stats for World of Warships.
//!
//! Watches `tempArenaInfo.json` (the roster file the client itself writes at
//! battle start), looks every player up on the official WG public API, and
//! serves a two-team table on http://127.0.0.1:<port> for a second monitor.
//! Destroyers additionally get a transparent "dependability" rating built
//! from ship win rate, survival rate, average XP, K/D and experience.
//!
//! No telemetry, no uploads, no game-memory access, no mods. The only
//! outbound traffic is to api.worldofwarships.{com,eu,asia}.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const HTML: &str = include_str!("index.html");

// ---------------------------------------------------------------- config

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Config {
    #[serde(default)]
    application_id: String,
    #[serde(default = "default_game_dir")]
    game_dir: String,
    #[serde(default = "default_region")]
    region: String,
    #[serde(default = "default_port")]
    port: u16,
}
fn default_game_dir() -> String { r"E:\World_of_Warships".into() }
fn default_region() -> String { "na".into() }
fn default_port() -> u16 { 8931 }
impl Default for Config {
    fn default() -> Self {
        Config { application_id: String::new(), game_dir: default_game_dir(), region: default_region(), port: default_port() }
    }
}
impl Config {
    fn api_host(&self) -> &'static str {
        match self.region.to_lowercase().as_str() {
            "eu" => "api.worldofwarships.eu",
            "asia" | "as" => "api.worldofwarships.asia",
            _ => "api.worldofwarships.com",
        }
    }
}

fn exe_dir() -> PathBuf {
    std::env::current_exe().ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}
fn config_path() -> PathBuf { exe_dir().join("config.json") }
fn load_config() -> Config {
    let mut cfg: Config = std::fs::read_to_string(config_path())
        .ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    if let Ok(id) = std::env::var("WOWS_APP_ID") { if !id.is_empty() { cfg.application_id = id; } }
    if let Ok(d) = std::env::var("WOWS_GAME_DIR") { if !d.is_empty() { cfg.game_dir = d; } }
    cfg
}
fn save_config(cfg: &Config) {
    if let Ok(s) = serde_json::to_string_pretty(cfg) {
        let _ = std::fs::write(config_path(), s);
    }
}

// ---------------------------------------------------------------- arena

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Arena {
    vehicles: Vec<Vehicle>,
    #[serde(default)] match_group: Option<String>,
    #[serde(default)] date_time: Option<String>,
    #[serde(default)] map_display_name: Option<String>,
    #[serde(default)] player_name: Option<String>,
}
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Vehicle {
    name: String,
    relation: i64, // 0 self, 1 ally, 2 enemy
    ship_id: Value, // number or string depending on client version
}
impl Vehicle {
    fn ship_id_str(&self) -> String {
        match &self.ship_id {
            Value::Number(n) => n.to_string(),
            Value::String(s) => s.clone(),
            _ => String::new(),
        }
    }
    fn is_bot(&self) -> bool { self.relation != 0 && self.name.trim().starts_with(':') }
}

fn arena_candidates(game_dir: &Path) -> Vec<PathBuf> {
    vec![
        game_dir.join("replays").join("tempArenaInfo.json"),
        game_dir.join("profile").join("tempArenaInfo.json"),
    ]
}
fn newest_arena(game_dir: &Path) -> Option<(PathBuf, Vec<u8>)> {
    let mut best: Option<(SystemTime, PathBuf, Vec<u8>)> = None;
    for p in arena_candidates(game_dir) {
        if let Ok(meta) = std::fs::metadata(&p) {
            if let Ok(bytes) = std::fs::read(&p) {
                let t = meta.modified().unwrap_or(UNIX_EPOCH);
                if best.as_ref().map(|(bt, _, _)| t > *bt).unwrap_or(true) {
                    best = Some((t, p, bytes));
                }
            }
        }
    }
    best.map(|(_, p, b)| (p, b))
}

// ---------------------------------------------------------------- WG API

fn api_get(cfg: &Config, path: &str, params: &[(&str, String)]) -> Result<Value, String> {
    let mut url = format!("https://{}/{}/?application_id={}", cfg.api_host(), path, cfg.application_id);
    for (k, v) in params {
        url.push_str(&format!("&{}={}", k, urlencode(v)));
    }
    // Honor HTTPS_PROXY if set (some networks require it); direct otherwise.
    let agent = match std::env::var("HTTPS_PROXY").or_else(|_| std::env::var("https_proxy")) {
        Ok(p) if !p.is_empty() => match ureq::Proxy::new(&p) {
            Ok(proxy) => ureq::AgentBuilder::new().proxy(proxy).build(),
            Err(_) => ureq::AgentBuilder::new().build(),
        },
        _ => ureq::AgentBuilder::new().build(),
    };
    let mut last_err = String::new();
    for attempt in 0..3 {
        if attempt > 0 { std::thread::sleep(Duration::from_millis(600 * attempt as u64)); }
        match agent.get(&url)
            .set("User-Agent", "wows-lineup/0.1")
            .timeout(Duration::from_secs(25))
            .call()
        {
            Ok(resp) => {
                let body: Value = resp.into_json().map_err(|e| format!("{}: bad json: {}", path, e))?;
                if body["status"] != "ok" {
                    last_err = format!("{}: {}", path, body["error"]);
                    continue;
                }
                return Ok(body["data"].clone());
            }
            Err(ureq::Error::Status(code, _)) => {
                last_err = format!("{}: HTTP {}", path, code);
                if code != 429 && code < 500 { break; }
            }
            Err(_) => {
                // ureq transport errors embed the full URL incl. application_id; never log it
                last_err = format!("{}: transport error", path);
            }
        }
    }
    if std::env::var_os("WOWS_DEBUG").is_some() { eprintln!("api failed: {}", last_err); }
    Err(last_err)
}
fn urlencode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b',' => out.push(b as char),
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

// ship encyclopedia, cached beside the exe for a week
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct ShipInfo { name: String, tier: u64, kind: String, nation: String }
fn load_ships(cfg: &Config) -> HashMap<String, ShipInfo> {
    let cache = exe_dir().join("ships-cache.json");
    let fresh = std::fs::metadata(&cache).and_then(|m| m.modified()).ok()
        .and_then(|t| SystemTime::now().duration_since(t).ok())
        .map(|age| age < Duration::from_secs(7 * 24 * 3600)).unwrap_or(false);
    if fresh {
        if let Ok(s) = std::fs::read_to_string(&cache) {
            if let Ok(map) = serde_json::from_str(&s) { return map; }
        }
    }
    let mut map: HashMap<String, ShipInfo> = HashMap::new();
    for page in 1..=15 {
        let data = match api_get(cfg, "wows/encyclopedia/ships", &[
            ("fields", "name,tier,type,nation,ship_id".into()),
            ("page_no", page.to_string()),
            ("limit", "100".into()),
        ]) { Ok(d) => d, Err(_) => break };
        let obj = match data.as_object() { Some(o) if !o.is_empty() => o.clone(), _ => break };
        for (id, v) in obj {
            map.insert(id, ShipInfo {
                name: v["name"].as_str().unwrap_or("?").into(),
                tier: v["tier"].as_u64().unwrap_or(0),
                kind: v["type"].as_str().unwrap_or("").into(),
                nation: v["nation"].as_str().unwrap_or("").into(),
            });
        }
    }
    if !map.is_empty() {
        if let Ok(s) = serde_json::to_string(&map) { let _ = std::fs::write(&cache, s); }
        map
    } else if let Ok(s) = std::fs::read_to_string(&cache) {
        serde_json::from_str(&s).unwrap_or_default()
    } else { map }
}

// name -> account_id cache (ids never change)
fn load_id_cache() -> HashMap<String, u64> {
    std::fs::read_to_string(exe_dir().join("account-cache.json")).ok()
        .and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}
fn save_id_cache(cache: &HashMap<String, u64>) {
    if let Ok(s) = serde_json::to_string(cache) {
        let _ = std::fs::write(exe_dir().join("account-cache.json"), s);
    }
}

// ---------------------------------------------------------------- stats

#[derive(Debug, Clone, Default, Serialize)]
struct Totals {
    battles: u64, wins: u64, damage: u64, frags: u64, survived: u64, xp: u64,
}
impl Totals {
    fn add(&mut self, pvp: &Value) {
        self.battles += pvp["battles"].as_u64().unwrap_or(0);
        self.wins += pvp["wins"].as_u64().unwrap_or(0);
        self.damage += pvp["damage_dealt"].as_u64().unwrap_or(0);
        self.frags += pvp["frags"].as_u64().unwrap_or(0);
        self.survived += pvp["survived_battles"].as_u64().unwrap_or(0);
        self.xp += pvp["xp"].as_u64().unwrap_or(0);
    }
    fn wr(&self) -> Option<f64> { (self.battles > 0).then(|| self.wins as f64 / self.battles as f64 * 100.0) }
    fn avg_damage(&self) -> Option<f64> { (self.battles > 0).then(|| self.damage as f64 / self.battles as f64) }
    fn survival(&self) -> Option<f64> { (self.battles > 0).then(|| self.survived as f64 / self.battles as f64 * 100.0) }
    fn avg_xp(&self) -> Option<f64> { (self.battles > 0).then(|| self.xp as f64 / self.battles as f64) }
    fn kd(&self) -> Option<f64> {
        let deaths = self.battles.saturating_sub(self.survived);
        (self.battles > 0).then(|| self.frags as f64 / deaths.max(1) as f64)
    }
    fn summary(&self) -> Value {
        json!({
            "battles": self.battles,
            "wr": self.wr().map(|v| (v * 10.0).round() / 10.0),
            "avg_damage": self.avg_damage().map(|v| v.round()),
            "survival": self.survival().map(|v| (v * 10.0).round() / 10.0),
            "avg_xp": self.avg_xp().map(|v| v.round()),
            "kd": self.kd().map(|v| (v * 100.0).round() / 100.0),
        })
    }
}

fn clamp100(v: f64) -> f64 { v.clamp(0.0, 100.0) }
fn scale(v: f64, lo: f64, hi: f64) -> f64 { clamp100((v - lo) / (hi - lo) * 100.0) }

/// DD dependability: will this destroyer still be alive and useful late,
/// contest caps, and not throw the flank in the first three minutes?
/// Transparent components, each 0-100:
///   ship WR (Bayesian-shrunk toward 50%) 30%
///   survival rate                        20%
///   avg XP vs tier baseline (cap/spot/objective proxy) 20%
///   K/D                                  15%
///   experience (log battles)             15%
/// Ship score is blended with the player's all-DD class score when the
/// ship sample is small: weight = ship_battles / (ship_battles + 50).
fn dependability(ship: &Totals, dd_class: &Totals, tier: u64) -> Value {
    fn component(t: &Totals, tier: u64) -> Option<(f64, Value)> {
        if t.battles == 0 { return None; }
        let shrunk_wr = (t.wins as f64 + 25.0) / (t.battles as f64 + 50.0) * 100.0;
        // API xp includes premium modifiers, so baseline is calibrated to
        // observed API averages (~1,700 for a T10 DD), not pure base XP.
        let xp_baseline = 900.0 + tier as f64 * 80.0;
        let parts = json!({
            "wr": scale(shrunk_wr, 45.0, 60.0).round(),
            "survival": scale(t.survival().unwrap_or(0.0), 15.0, 45.0).round(),
            "xp": scale(t.avg_xp().unwrap_or(0.0) / xp_baseline, 0.65, 1.25).round(),
            "kd": scale(t.kd().unwrap_or(0.0), 0.4, 1.6).round(),
            "experience": scale((t.battles as f64).ln(), 0.0, (300f64).ln()).round(),
        });
        let score = 0.30 * parts["wr"].as_f64().unwrap()
            + 0.20 * parts["survival"].as_f64().unwrap()
            + 0.20 * parts["xp"].as_f64().unwrap()
            + 0.15 * parts["kd"].as_f64().unwrap()
            + 0.15 * parts["experience"].as_f64().unwrap();
        Some((score, parts))
    }
    let ship_part = component(ship, tier);
    let class_part = component(dd_class, tier);
    let (score, parts) = match (ship_part, class_part) {
        (Some((s, p)), Some((c, _))) => {
            let w = ship.battles as f64 / (ship.battles as f64 + 50.0);
            (w * s + (1.0 - w) * c, p)
        }
        (Some(x), None) => x,
        (None, Some(x)) => x,
        (None, None) => return json!({"score": null, "grade": "Unknown", "flags": ["no DD record"]}),
    };
    let grade = if score >= 70.0 { "Dependable" }
        else if score >= 55.0 { "Solid" }
        else if score >= 45.0 { "Coin-flip" }
        else { "Liability" };
    let mut flags: Vec<&str> = Vec::new();
    if ship.battles < 10 { flags.push("new to ship"); }
    if ship.battles >= 50 && ship.survival().unwrap_or(100.0) < 20.0 { flags.push("dies early"); }
    if ship.battles >= 100 && ship.wr().unwrap_or(50.0) < 47.0 { flags.push("loses in this ship"); }
    if ship.battles >= 100 && ship.survival().unwrap_or(0.0) >= 38.0 && ship.wr().unwrap_or(0.0) >= 54.0 {
        flags.push("late-game anchor");
    }
    json!({
        "score": score.round(),
        "grade": grade,
        "parts": parts,
        "ship_battles": ship.battles,
        "dd_battles": dd_class.battles,
        "flags": flags,
    })
}

fn type_order(kind: &str) -> u64 {
    match kind { "AirCarrier" => 0, "Battleship" => 1, "Cruiser" => 2, "Destroyer" => 3, "Submarine" => 4, _ => 5 }
}

/// Fetch and build the full lineup state for one arena.
fn build_state(cfg: &Config, arena: &Arena) -> Value {
    let started = SystemTime::now();
    let ships = load_ships(cfg);
    let mut id_cache = load_id_cache();

    // resolve names (parallel, cache first)
    let humans: Vec<&Vehicle> = arena.vehicles.iter().filter(|v| !v.is_bot()).collect();
    let mut ids: HashMap<String, u64> = HashMap::new();
    let mut to_resolve: Vec<String> = Vec::new();
    for v in &humans {
        match id_cache.get(&v.name.to_lowercase()) {
            Some(id) => { ids.insert(v.name.clone(), *id); }
            None => to_resolve.push(v.name.clone()),
        }
    }
    let mut resolve_error: Option<String> = None;
    if !to_resolve.is_empty() {
        // One exact-match batch call for every name. Parallel prefix searches
        // get rate-limited; this is a single request.
        match api_get(cfg, "wows/account/list", &[
            ("type", "exact".into()),
            ("search", to_resolve.join(",")),
        ]) {
            Ok(d) => {
                if let Some(arr) = d.as_array() {
                    for e in arr {
                        if let (Some(nick), Some(aid)) = (e["nickname"].as_str(), e["account_id"].as_u64()) {
                            if let Some(orig) = to_resolve.iter().find(|n| n.eq_ignore_ascii_case(nick)) {
                                ids.insert(orig.clone(), aid);
                                id_cache.insert(orig.to_lowercase(), aid);
                            }
                        }
                    }
                }
            }
            Err(e) => resolve_error = Some(e),
        }
        save_id_cache(&id_cache);
    }

    // account info (one batch) + clan tags (two batches)
    let id_list: Vec<String> = ids.values().map(|i| i.to_string()).collect();
    let mut account_info: HashMap<String, Value> = HashMap::new();
    let mut clan_tags: HashMap<String, String> = HashMap::new();
    if !id_list.is_empty() {
        if let Ok(d) = api_get(cfg, "wows/account/info", &[
            ("account_id", id_list.join(",")),
            ("extra", "statistics.rank_solo".into()),
        ]) {
            if let Some(obj) = d.as_object() { account_info = obj.clone().into_iter().collect(); }
        }
        if let Ok(d) = api_get(cfg, "wows/clans/accountinfo", &[("account_id", id_list.join(","))]) {
            let mut clan_of: HashMap<String, u64> = HashMap::new();
            if let Some(obj) = d.as_object() {
                for (aid, v) in obj {
                    if let Some(cid) = v["clan_id"].as_u64() { clan_of.insert(aid.clone(), cid); }
                }
            }
            if !clan_of.is_empty() {
                let cids: Vec<String> = clan_of.values().map(|c| c.to_string()).collect();
                if let Ok(d) = api_get(cfg, "wows/clans/info", &[("clan_id", cids.join(","))]) {
                    if let Some(obj) = d.as_object() {
                        let tag_of: HashMap<String, String> = obj.iter()
                            .filter_map(|(cid, v)| v["tag"].as_str().map(|t| (cid.clone(), t.to_string())))
                            .collect();
                        for (aid, cid) in clan_of {
                            if let Some(tag) = tag_of.get(&cid.to_string()) {
                                clan_tags.insert(aid, tag.clone());
                            }
                        }
                    }
                }
            }
        }
    }

    // per-ship stats per player (parallel): gives ship totals + DD-class aggregate
    let ship_stats: Arc<Mutex<HashMap<u64, Vec<Value>>>> = Arc::new(Mutex::new(HashMap::new()));
    {
        let mut handles = Vec::new();
        let unique_ids: Vec<u64> = {
            let mut v: Vec<u64> = ids.values().cloned().collect();
            v.sort(); v.dedup(); v
        };
        for chunk in unique_ids.chunks(6) {
            for aid in chunk {
                let (cfg, aid, out) = (cfg.clone(), *aid, ship_stats.clone());
                handles.push(std::thread::spawn(move || {
                    if let Ok(d) = api_get(&cfg, "wows/ships/stats", &[("account_id", aid.to_string())]) {
                        if let Some(arr) = d[aid.to_string()].as_array() {
                            out.lock().unwrap().insert(aid, arr.clone());
                        }
                    }
                }));
            }
            for h in handles.drain(..) { let _ = h.join(); }
        }
    }
    let ship_stats = ship_stats.lock().unwrap();

    let mut rows: Vec<Value> = Vec::new();
    for v in &arena.vehicles {
        let ship_id = v.ship_id_str();
        let info = ships.get(&ship_id);
        let (ship_name, tier, kind) = match info {
            Some(i) => (i.name.clone(), i.tier, i.kind.clone()),
            None => (format!("ship {}", ship_id), 0, String::new()),
        };
        let mut row = json!({
            "name": v.name,
            "relation": v.relation,
            "bot": v.is_bot(),
            "ship": ship_name,
            "tier": tier,
            "kind": kind,
            "clan": null,
            "profile": "unresolved",
            "account": null,
            "ship_stats": null,
            "ranked": null,
            "dependability": null,
        });
        if let Some(aid) = ids.get(&v.name) {
            row["clan"] = json!(clan_tags.get(&aid.to_string()));
            let acc = account_info.get(&aid.to_string());
            match acc.and_then(|a| if a["statistics"].is_null() { None } else { Some(a) }) {
                None => { row["profile"] = json!("hidden"); }
                Some(acc) => {
                    row["profile"] = json!("public");
                    let mut account = Totals::default();
                    account.add(&acc["statistics"]["pvp"]);
                    row["account"] = account.summary();
                    let mut ranked = Totals::default();
                    ranked.add(&acc["statistics"]["rank_solo"]);
                    if ranked.battles > 0 { row["ranked"] = ranked.summary(); }
                    if let Some(list) = ship_stats.get(aid) {
                        let mut ship_totals = Totals::default();
                        let mut dd_totals = Totals::default();
                        for entry in list {
                            let sid = entry["ship_id"].as_u64().map(|n| n.to_string()).unwrap_or_default();
                            if sid == ship_id { ship_totals.add(&entry["pvp"]); }
                            if ships.get(&sid).map(|i| i.kind == "Destroyer").unwrap_or(false) {
                                dd_totals.add(&entry["pvp"]);
                            }
                        }
                        if ship_totals.battles > 0 { row["ship_stats"] = ship_totals.summary(); }
                        if kind == "Destroyer" {
                            row["dependability"] = dependability(&ship_totals, &dd_totals, tier);
                            row["dd_class"] = dd_totals.summary();
                        }
                    }
                }
            }
        }
        rows.push(row);
    }
    rows.sort_by_key(|r| (type_order(r["kind"].as_str().unwrap_or("")), std::cmp::Reverse(r["tier"].as_u64().unwrap_or(0))));

    let team_avg = |relation: &[i64]| -> Value {
        let team: Vec<&Value> = rows.iter().filter(|r| relation.contains(&r["relation"].as_i64().unwrap_or(9))).collect();
        let avg = |path: &[&str]| -> Option<f64> {
            let vals: Vec<f64> = team.iter().filter_map(|r| {
                let mut cur = *r;
                for p in path { cur = &cur[*p]; }
                cur.as_f64()
            }).collect();
            (!vals.is_empty()).then(|| (vals.iter().sum::<f64>() / vals.len() as f64 * 10.0).round() / 10.0)
        };
        json!({
            "account_wr": avg(&["account", "wr"]),
            "ship_wr": avg(&["ship_stats", "wr"]),
            "dd_dependability": avg(&["dependability", "score"]),
            "known": team.iter().filter(|r| r["profile"] == "public").count(),
            "total": team.len(),
        })
    };

    json!({
        "status": "ready",
        "map": arena.map_display_name,
        "mode": arena.match_group,
        "date_time": arena.date_time,
        "player_name": arena.player_name,
        "rows": rows,
        "ally_avg": team_avg(&[0, 1]),
        "enemy_avg": team_avg(&[2]),
        "api_error": resolve_error,
        "fetch_ms": started.elapsed().map(|d| d.as_millis()).unwrap_or(0),
        "updated_at": SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
    })
}

// ---------------------------------------------------------------- server

struct App {
    cfg: Mutex<Config>,
    state: Mutex<Value>,
    last_arena_hash: Mutex<u64>,
    arena_override: Option<PathBuf>,
}
fn hash_bytes(b: &[u8]) -> u64 {
    // FNV-1a, only for change detection
    let mut h: u64 = 0xcbf29ce484222325;
    for byte in b { h ^= *byte as u64; h = h.wrapping_mul(0x100000001b3); }
    h
}

fn refresh(app: &Arc<App>, force: bool) {
    let cfg = app.cfg.lock().unwrap().clone();
    if cfg.application_id.is_empty() {
        *app.state.lock().unwrap() = json!({"status": "needs_setup", "game_dir": cfg.game_dir, "region": cfg.region});
        return;
    }
    let arena_bytes = match &app.arena_override {
        Some(p) => std::fs::read(p).ok().map(|b| (p.clone(), b)),
        None => newest_arena(Path::new(&cfg.game_dir)),
    };
    let Some((_, bytes)) = arena_bytes else {
        *app.state.lock().unwrap() = json!({
            "status": "waiting",
            "message": format!("Watching {} for tempArenaInfo.json — queue a battle (replays must be enabled in game settings).", cfg.game_dir),
        });
        return;
    };
    let h = hash_bytes(&bytes);
    if !force && *app.last_arena_hash.lock().unwrap() == h { return; }
    *app.last_arena_hash.lock().unwrap() = h;
    match serde_json::from_slice::<Arena>(&bytes) {
        Ok(arena) => {
            *app.state.lock().unwrap() = json!({"status": "loading", "map": arena.map_display_name, "mode": arena.match_group});
            let state = build_state(&cfg, &arena);
            *app.state.lock().unwrap() = state;
        }
        Err(e) => {
            *app.state.lock().unwrap() = json!({"status": "error", "message": format!("tempArenaInfo.json parse failed: {}", e)});
        }
    }
}

fn respond(stream: &mut std::net::TcpStream, code: &str, content_type: &str, body: &[u8]) {
    let head = format!(
        "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        code, content_type, body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
}

fn handle(app: Arc<App>, mut stream: std::net::TcpStream) {
    let mut buf = [0u8; 16384];
    let n = match stream.read(&mut buf) { Ok(n) if n > 0 => n, _ => return };
    let req = String::from_utf8_lossy(&buf[..n]).to_string();
    let mut parts = req.split_whitespace();
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("/");
    let body_start = req.find("\r\n\r\n").map(|i| i + 4).unwrap_or(req.len());
    let body = &req[body_start..];

    match (method, path) {
        ("GET", "/") | ("GET", "/index.html") => respond(&mut stream, "200 OK", "text/html; charset=utf-8", HTML.as_bytes()),
        ("GET", "/api/state") => {
            let state = app.state.lock().unwrap().clone();
            respond(&mut stream, "200 OK", "application/json", state.to_string().as_bytes());
        }
        ("POST", "/api/refresh") => {
            let app2 = app.clone();
            std::thread::spawn(move || refresh(&app2, true));
            respond(&mut stream, "200 OK", "application/json", br#"{"ok":true}"#);
        }
        ("POST", "/api/config") => {
            if let Ok(v) = serde_json::from_str::<Value>(body) {
                let mut cfg = app.cfg.lock().unwrap();
                if let Some(id) = v["application_id"].as_str() { if !id.trim().is_empty() { cfg.application_id = id.trim().into(); } }
                if let Some(d) = v["game_dir"].as_str() { if !d.trim().is_empty() { cfg.game_dir = d.trim().into(); } }
                if let Some(r) = v["region"].as_str() { if !r.trim().is_empty() { cfg.region = r.trim().into(); } }
                save_config(&cfg);
            }
            *app.last_arena_hash.lock().unwrap() = 0;
            let app2 = app.clone();
            std::thread::spawn(move || refresh(&app2, true));
            respond(&mut stream, "200 OK", "application/json", br#"{"ok":true}"#);
        }
        _ => respond(&mut stream, "404 Not Found", "text/plain", b"not found"),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut arena_override: Option<PathBuf> = None;
    let mut no_open = false;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--arena-file" => { i += 1; arena_override = args.get(i).map(PathBuf::from); }
            "--no-open" => no_open = true,
            "--help" | "-h" => {
                println!("wows-lineup [--arena-file PATH] [--no-open]\nConfig: config.json beside the exe (application_id, game_dir, region, port).");
                return;
            }
            _ => {}
        }
        i += 1;
    }

    let cfg = load_config();
    let port = cfg.port;
    let app = Arc::new(App {
        cfg: Mutex::new(cfg),
        state: Mutex::new(json!({"status": "starting"})),
        last_arena_hash: Mutex::new(0),
        arena_override,
    });

    // watcher: poll for a new battle roster
    {
        let app = app.clone();
        std::thread::spawn(move || loop {
            refresh(&app, false);
            std::thread::sleep(Duration::from_millis(700));
        });
    }

    let listener = TcpListener::bind(("127.0.0.1", port)).unwrap_or_else(|e| {
        eprintln!("cannot bind 127.0.0.1:{}: {} (already running?)", port, e);
        std::process::exit(1);
    });
    let url = format!("http://127.0.0.1:{}/", port);
    println!("wows-lineup serving {}", url);
    println!("Watching for tempArenaInfo.json; queue a battle. Ctrl+C to stop.");
    if !no_open {
        #[cfg(target_os = "windows")]
        { let _ = std::process::Command::new("cmd").args(["/C", "start", "", &url]).spawn(); }
        #[cfg(target_os = "linux")]
        { let _ = std::process::Command::new("xdg-open").arg(&url).spawn(); }
        #[cfg(target_os = "macos")]
        { let _ = std::process::Command::new("open").arg(&url).spawn(); }
    }
    for stream in listener.incoming() {
        if let Ok(stream) = stream {
            let app = app.clone();
            std::thread::spawn(move || handle(app, stream));
        }
    }
}
