//! 黑名单与配置存储：%APPDATA%\sc2guard\
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

fn d_self() -> String { String::new() }
fn d_keys() -> String { "F10,N;F10,S".to_string() }
fn d_delay() -> u64 { 700 }
fn d_cd() -> u64 { 5 }
fn d_auto() -> bool { false }
fn d_api() -> String { "127.0.0.1:6119".to_string() }
fn d_self_uid() -> Option<u32> { None }
fn d_hk_mark() -> String { "CTRL+F11".to_string() }
fn d_hk_test() -> String { "CTRL+F12".to_string() }

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    pub name: String,
    #[serde(default)]
    pub race: String,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub added_at: String,
    /// 录像里解析出的唯一账号 ID（可选，用于交叉核对）
    #[serde(default)]
    pub toon_uid: Option<u32>,
}

impl Entry {
    pub fn matches(&self, name: &str) -> bool {
        if self.name == name {
            return true;
        }
        self.name.trim().eq_ignore_ascii_case(name.trim())
    }
    pub fn display(&self) -> String {
        let mut s = format!("{}  [{}]", self.name, race_cn(&self.race));
        if let Some(uid) = self.toon_uid {
            s.push_str(&format!("  uid={}", uid));
        }
        if !self.note.is_empty() {
            s.push_str("  — ");
            s.push_str(&self.note);
        }
        s
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Config {
    #[serde(default = "d_self")]
    pub self_name: String,
    #[serde(default = "d_keys")]
    pub resign_keys: String,
    #[serde(default = "d_delay")]
    pub key_delay_ms: u64,
    #[serde(default = "d_cd")]
    pub countdown_sec: u64,
    #[serde(default = "d_auto")]
    pub auto_resign: bool,
    #[serde(default = "d_api")]
    pub api_addr: String,
    /// 自己的账号 uid（从录像里自动学到，用于排除自己）
    #[serde(default = "d_self_uid")]
    pub self_uid: Option<u32>,
    /// 标记对手的全局热键，如 "CTRL+F11"
    #[serde(default = "d_hk_mark")]
    pub mark_hotkey: String,
    /// 立即测试提醒的全局热键
    #[serde(default = "d_hk_test")]
    pub test_hotkey: String,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            self_name: d_self(),
            resign_keys: d_keys(),
            key_delay_ms: d_delay(),
            countdown_sec: d_cd(),
            auto_resign: d_auto(),
            api_addr: d_api(),
            self_uid: d_self_uid(),
            mark_hotkey: d_hk_mark(),
            test_hotkey: d_hk_test(),
        }
    }
}

fn legacy_dir() -> PathBuf {
    let base = std::env::var("APPDATA").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(base).join("sc2guard")
}

fn writable(dir: &std::path::Path) -> bool {
    let probe = dir.join("sc2guard.wtest");
    if fs::write(&probe, b"x").is_ok() {
        let _ = fs::remove_file(&probe);
        true
    } else {
        false
    }
}

/// 配置与黑名单目录：优先放在 exe 同目录（便携、方便分享名单）；
/// 若该目录不可写（如装在 Program Files），退回 %APPDATA%\sc2guard
pub fn data_dir() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            if writable(dir) {
                return dir.to_path_buf();
            }
        }
    }
    let p = legacy_dir();
    let _ = fs::create_dir_all(&p);
    p
}

/// 老版本放在 %APPDATA% 的文件，首次运行时搬到新位置
fn migrate(name: &str) {
    let target = data_dir().join(name);
    if target.exists() {
        return;
    }
    let old = legacy_dir().join(name);
    if old.exists() {
        let _ = fs::copy(&old, &target);
    }
}

pub fn load_config() -> Config {
    migrate("config.json");
    let p = data_dir().join("config.json");
    fs::read_to_string(&p)
        .ok()
        .and_then(|s| serde_json::from_str::<Config>(&s).ok())
        .unwrap_or_default()
}

pub fn save_config(c: &Config) {
    let p = data_dir().join("config.json");
    if let Ok(s) = serde_json::to_string_pretty(c) {
        let _ = fs::write(p, s);
    }
}

pub fn load_list() -> Vec<Entry> {
    migrate("blacklist.json");
    let p = data_dir().join("blacklist.json");
    fs::read_to_string(&p)
        .ok()
        .and_then(|s| serde_json::from_str::<Vec<Entry>>(&s).ok())
        .unwrap_or_default()
}

pub fn save_list(v: &[Entry]) {
    let p = data_dir().join("blacklist.json");
    if let Ok(s) = serde_json::to_string_pretty(v) {
        let _ = fs::write(p, s);
    }
}

pub fn race_cn(r: &str) -> String {
    match r {
        "Terr" | "Terran" => "人族".to_string(),
        "Zerg" => "虫族".to_string(),
        "Prot" | "Protoss" => "神族".to_string(),
        "Rand" | "Random" => "随机".to_string(),
        "" => "未知".to_string(),
        other => other.to_string(),
    }
}

pub fn now_str() -> String {
    #[repr(C)]
    #[derive(Default)]
    struct LocalTime {
        year: u16, month: u16, dow: u16, day: u16,
        hour: u16, minute: u16, second: u16, ms: u16,
    }
    #[cfg(windows)]
    unsafe {
        use winapi::um::sysinfoapi::GetLocalTime;
        let mut t = LocalTime::default();
        GetLocalTime(&mut t as *mut LocalTime as *mut _);
        return format!(
            "{:04}-{:02}-{:02} {:02}:{:02}",
            t.year, t.month, t.day, t.hour, t.minute
        );
    }
    #[allow(unreachable_code)]
    String::from("----")
}

pub fn logln(msg: &str) {
    use std::io::Write;
    let p = data_dir().join("log.txt");
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(p) {
        let _ = writeln!(f, "{} {}", now_str(), msg);
    }
}

/// 将接口/录像中的多语言种族名归一化为单字母：T / Z / P / R
pub fn norm_race(r: &str) -> &'static str {
    let t = r.trim();
    match t {
        "Terr" | "Terran" | "T" | "人族" | "人类" => "T",
        "Zerg" | "Z" | "虫族" | "异虫" => "Z",
        "Prot" | "Protoss" | "P" | "神族" | "星灵" => "P",
        "Rand" | "Random" | "R" | "随机" => "R",
        _ => {
            let lo = t.to_ascii_lowercase();
            if lo.starts_with("terr") {
                "T"
            } else if lo.starts_with("zerg") {
                "Z"
            } else if lo.starts_with("prot") {
                "P"
            } else if lo.starts_with("rand") {
                "R"
            } else {
                "?"
            }
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MatchRecord {
    pub key: String,
    pub opp_uid: u32,
    #[serde(default)]
    pub my_race: String,
    #[serde(default)]
    pub opp_race: String,
    #[serde(default)]
    pub win: bool,
    #[serde(default)]
    pub tie: bool,
}

pub const STATS_SCHEMA: u32 = 2;

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct StatsDb {
    #[serde(default)]
    pub schema: u32,
    #[serde(default)]
    pub records: Vec<MatchRecord>,
    /// 已经扫描过的录像 key（含非 1v1 / 无效录像，避免每次启动重复解析）
    #[serde(default)]
    pub seen: Vec<String>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct RecordSummary {
    pub wins: usize,
    pub losses: usize,
    pub ties: usize,
}

impl RecordSummary {
    pub fn total(&self) -> usize {
        self.wins + self.losses + self.ties
    }
    pub fn format_line(&self, label: &str) -> String {
        let total = self.total();
        if total == 0 {
            return format!("{}：暂无记录", label);
        }
        let decided = self.wins + self.losses;
        let rate = if decided > 0 {
            format!("{:.0}%", self.wins as f64 * 100.0 / decided as f64)
        } else {
            "-".to_string()
        };
        if self.ties > 0 {
            format!(
                "{}：{} 场 · 胜率 {}（{}胜{}负{}平）",
                label, total, rate, self.wins, self.losses, self.ties
            )
        } else {
            format!(
                "{}：{} 场 · 胜率 {}（{}胜{}负）",
                label, total, rate, self.wins, self.losses
            )
        }
    }
}

impl StatsDb {
    pub fn is_seen(&self, key: &str) -> bool {
        self.seen.iter().any(|k| k == key)
    }

    pub fn mark_seen(&mut self, key: String) {
        if !self.is_seen(&key) {
            self.seen.push(key);
        }
    }

    pub fn add_record(&mut self, rec: MatchRecord) {
        if !self.records.iter().any(|r| r.key == rec.key) {
            self.mark_seen(rec.key.clone());
            self.records.push(rec);
        }
    }

    /// 返回 (与该对手全部交手战绩, 与该对手当前种族对抗战绩)
    pub fn query(&self, opp_uid: u32, my_race: &str, opp_race: &str) -> (RecordSummary, RecordSummary) {
        let mr = norm_race(my_race);
        let or = norm_race(opp_race);
        let mut h2h = RecordSummary::default();
        let mut mu = RecordSummary::default();
        for r in self.records.iter().filter(|r| r.opp_uid == opp_uid) {
            if r.tie {
                h2h.ties += 1;
            } else if r.win {
                h2h.wins += 1;
            } else {
                h2h.losses += 1;
            }
            if r.my_race == mr && r.opp_race == or {
                if r.tie {
                    mu.ties += 1;
                } else if r.win {
                    mu.wins += 1;
                } else {
                    mu.losses += 1;
                }
            }
        }
        (h2h, mu)
    }
}

pub fn load_stats() -> StatsDb {
    let p = data_dir().join("stats.json");
    fs::read_to_string(&p)
        .ok()
        .and_then(|s| serde_json::from_str::<StatsDb>(&s).ok())
        .unwrap_or_default()
}

pub fn save_stats(db: &StatsDb) {
    let p = data_dir().join("stats.json");
    if let Ok(s) = serde_json::to_string(db) {
        let _ = fs::write(p, s);
    }
}
