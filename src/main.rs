#![windows_subsystem = "windows"]

mod api;
mod keys;
mod mem;
mod mpq;
mod replay;
mod store;

use std::mem::zeroed;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use winapi::shared::minwindef::*;
use winapi::shared::windef::*;
use winapi::um::libloaderapi::GetModuleHandleW;
use winapi::um::wingdi::*;
use winapi::um::winuser::*;

const WM_APP_ALERT: UINT = WM_APP + 1;
const WM_APP_TICK: UINT = WM_APP + 2;
const WM_APP_REFRESH: UINT = WM_APP + 3;
const WM_APP_TOAST: UINT = WM_APP + 4;
const WM_APP_STATS_DONE: UINT = WM_APP + 5;

const ID_SELF: i32 = 1001;
const ID_AUTO: i32 = 1002;
const ID_STATUS: i32 = 1003;
const ID_LIST: i32 = 1004;
const ID_DEL: i32 = 1005;
const ID_CLEAR: i32 = 1006;
const ID_MARK: i32 = 1007;
const ID_MON: i32 = 1014;
const ID_HINT: i32 = 1015;
const ID_TEST: i32 = 1017;
const ID_HK_MARK: i32 = 1018;
const ID_HK_TEST: i32 = 1019;
const ID_STATS: i32 = 1020;

const HK_MARK: i32 = 1;
const HK_ESC: i32 = 2;
const HK_TEST: i32 = 3;
const TIMER_UI: usize = 1;
const TIMER_OVERLAY: usize = 2;
const TIMER_TOAST: usize = 3;

const CLASS_MAIN: &str = "SC2GuardMain";
const CLASS_OVERLAY: &str = "SC2GuardOverlay";
const CLASS_TOAST: &str = "SC2GuardToast";

#[derive(Clone)]
struct AlertInfo {
    name: String,
    race: String,
    note: String,
    added: String,
}

struct AppState {
    cfg: store::Config,
    list: Vec<store::Entry>,
    status: String,
    connected: bool,
    current: Vec<api::Player>,
    cur_sig: String,
    triggered_sig: String,
    alert: Option<AlertInfo>,
    deadline: Option<Instant>,
    remaining: u64,
    monitoring: bool,
    baseline_done: bool,
    /// 已经做过录像 toon 回填的对局签名，避免重复解析
    bound_sig: String,
    /// 当前是否处于「对局进行中」
    live: bool,
    /// 星际2 客户端是否在运行
    game_running: bool,
    /// 本局从内存直读到的「名字→uid」，用于界面显示与赛后和录像对照
    mem_uids: Vec<(String, u32)>,
    /// 浮窗要显示的文字行
    toast: Vec<String>,
    /// 本地历史录像统计表（用于开局显示交手次数与胜率）
    stats: store::StatsDb,
}

static STATE: OnceLock<Mutex<AppState>> = OnceLock::new();

fn st() -> &'static Mutex<AppState> {
    STATE.get_or_init(|| {
        Mutex::new(AppState {
            cfg: store::load_config(),
            list: store::load_list(),
            status: "正在连接星际2…".to_string(),
            connected: false,
            current: Vec::new(),
            cur_sig: String::new(),
            triggered_sig: String::new(),
            alert: None,
            deadline: None,
            remaining: 0,
            monitoring: true,
            baseline_done: false,
            bound_sig: String::new(),
            live: false,
            game_running: false,
            mem_uids: Vec::new(),
            toast: Vec::new(),
            stats: store::load_stats(),
        })
    })
}

static MAIN_HWND: AtomicIsize = AtomicIsize::new(0);
static OVERLAY_HWND: AtomicIsize = AtomicIsize::new(0);
static TOAST_HWND: AtomicIsize = AtomicIsize::new(0);

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn post(msg: UINT) {
    let h = MAIN_HWND.load(Ordering::Relaxed);
    if h != 0 {
        unsafe {
            PostMessageW(h as HWND, msg, 0, 0);
        }
    }
}

// ---------------- 轮询线程 ----------------

fn start_poller() {
    std::thread::spawn(|| {
        let mut tick: u64 = 0;
        loop {
        std::thread::sleep(Duration::from_millis(1000));
        tick += 1;
        // 约每 2 秒确认一次游戏是否还在跑：退出自动停，重开自动续
        if tick % 2 == 0 {
            let alive = mem::find_pid("SC2_x64.exe").is_some();
            let mut s = st().lock().unwrap();
            if !alive {
                let changed = s.connected || s.game_running || s.live;
                s.game_running = false;
                s.connected = false;
                s.current.clear();
                s.cur_sig.clear();
                s.live = false;
                s.mem_uids.clear();
                s.status = "星际2 已退出 · 监控自动暂停（重新启动游戏会自动恢复）".to_string();
                drop(s);
                if changed {
                    post(WM_APP_TICK);
                }
                continue;
            } else if !s.game_running {
                s.game_running = true;
                s.status = "星际2 已启动 · 正在连接…".to_string();
                drop(s);
                post(WM_APP_TICK);
            }
        }
        let (monitoring, addr) = {
            let s = st().lock().unwrap();
            (s.monitoring, s.cfg.api_addr.clone())
        };
        if !monitoring {
            let mut s = st().lock().unwrap();
            if s.connected {
                s.connected = false;
                s.status = "监控已暂停".to_string();
                drop(s);
                post(WM_APP_TICK);
            }
            continue;
        }
        match api::fetch(&addr) {
            Ok(gs) => handle_state(gs),
            Err(e) => {
                let mut s = st().lock().unwrap();
                let changed = s.connected || s.live || s.status != e;
                s.connected = false;
                s.live = false;
                s.current.clear();
                s.cur_sig.clear();
                s.mem_uids.clear();
                s.status = e;
                drop(s);
                if changed {
                    post(WM_APP_TICK);
                }
            }
        }
        }
    });
}

fn handle_state(gs: api::GameState) {
    let mut s = st().lock().unwrap();
    let first_connect = !s.connected;
    s.connected = true;
    s.current = gs.players.clone();

    if gs.is_replay {
        s.live = false;
        s.status = "正在观看录像，不参与判断".to_string();
        drop(s);
        post(WM_APP_TICK);
        return;
    }
    if gs.players.len() != 2
        || gs
            .players
            .iter()
            .any(|p| p.ptype.eq_ignore_ascii_case("computer"))
    {
        s.live = false;
        s.status = if gs.players.len() < 2 {
            format!("已连接星际2 · 等待开局（当前 {} 人）", gs.players.len())
        } else {
            format!(
                "非 1v1 玩家对战（{} 人/含AI），不参与统计",
                gs.players.len()
            )
        };
        drop(s);
        post(WM_APP_TICK);
        return;
    }

    let self_name = s.cfg.self_name.trim().to_string();
    let sig = gs.signature();
    // 接口在空闲时返回“上一局”的结算数据（result 非空）；此时只做基线，不判定命中
    let finished = gs.players.iter().any(|p| {
        let r = p.result.to_lowercase();
        r == "victory" || r == "defeat" || r == "win" || r == "loss" || r == "tie"
    });
    let first = !s.baseline_done;
    if sig != s.cur_sig {
        s.cur_sig = sig.clone();
        s.mem_uids.clear();
        store::logln(&format!(
            "新对局: {} | t={:.0} | results={:?}",
            sig,
            gs.display_time,
            gs.players.iter().map(|p| p.result.clone()).collect::<Vec<_>>()
        ));
    }
    if first || finished {
        s.live = false;
        s.baseline_done = true;
        s.triggered_sig = sig.clone();
        s.status = if finished {
            "上一局已结束 · 等待新对局".to_string()
        } else {
            "已连接星际2 · 等待新对局".to_string()
        };
        let need_bind = finished && s.bound_sig != sig;
        let names: Vec<String> = gs.players.iter().map(|p| p.name.clone()).collect();
        if need_bind {
            s.bound_sig = sig.clone();
        }
        drop(s);
        if need_bind {
            spawn_replay_bind(names, sig);
        }
        post(WM_APP_TICK);
        return;
    }

    let me = gs
        .players
        .iter()
        .find(|p| !self_name.is_empty() && p.name == self_name)
        .map(|p| format!("{}({})", p.name, store::race_cn(&p.race)))
        .unwrap_or_else(|| "未识别".to_string());
    let ops: Vec<String> = gs
        .players
        .iter()
        .filter(|p| self_name.is_empty() || p.name != self_name)
        .map(|p| format!("{}({})", p.name, store::race_cn(&p.race)))
        .collect();
    let mut status = format!("对局中 · 你 {} · 对手 {}", me, ops.join(" / "));
    let mem_line: Vec<String> = s
        .mem_uids
        .iter()
        .filter(|(n, _)| gs.players.iter().any(|p| &p.name == n))
        .map(|(n, u)| if n == &self_name { format!("你={}", u) } else { format!("{}={}", n, u) })
        .collect();
    if !mem_line.is_empty() {
        status.push_str(&format!("  |  内存 uid: {}", mem_line.join("  ")));
    } else if s.live {
        status.push_str("  |  正在读内存取 uid…");
    }
    s.status = status;
    s.live = true;

    // 命中判定只认账号 uid（在内存扫描线程里完成，见 mem_check）：
    // 名字可改、可重名，uid 不会变。

    if first_connect {
        store::logln("首次连接成功");
    }
    drop(s);
    post(WM_APP_TICK);
}

// ---------------- 浮窗（右上角提示 uid） ----------------

unsafe extern "system" fn toast_proc(hwnd: HWND, msg: UINT, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = zeroed();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rc: RECT = zeroed();
            GetClientRect(hwnd, &mut rc);
            let brush = CreateSolidBrush(RGB(18, 24, 18));
            FillRect(hdc, &rc, brush);
            DeleteObject(brush as HGDIOBJ);
            SetBkMode(hdc, TRANSPARENT as i32);
            let lines = {
                let s = st().lock().unwrap();
                s.toast.clone()
            };
            let face = wide("Microsoft YaHei");
            let mut y = 12;
            for (i, line) in lines.iter().enumerate() {
                let size = if i == 0 { 22 } else { 20 };
                let f = CreateFontW(
                    -size, 0, 0, 0, if i == 0 { FW_BOLD as i32 } else { FW_NORMAL as i32 }, 0, 0, 0,
                    DEFAULT_CHARSET as DWORD, OUT_DEFAULT_PRECIS as DWORD,
                    CLIP_DEFAULT_PRECIS as DWORD, CLEARTYPE_QUALITY as DWORD,
                    DEFAULT_PITCH as DWORD, face.as_ptr(),
                );
                let old = SelectObject(hdc, f as HGDIOBJ);
                SetTextColor(hdc, if i == 0 { RGB(120, 230, 140) } else { RGB(240, 240, 240) });
                let mut r: RECT = zeroed();
                r.left = 14;
                r.top = y;
                r.right = rc.right - 14;
                r.bottom = y + 30;
                let w = wide(line);
                DrawTextW(hdc, w.as_ptr(), -1, &mut r, DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS);
                SelectObject(hdc, old);
                DeleteObject(f as HGDIOBJ);
                y += size + 12;
            }
            EndPaint(hwnd, &ps);
            0
        }
        WM_TIMER => {
            if wp == TIMER_TOAST {
                KillTimer(hwnd, TIMER_TOAST);
                ShowWindow(hwnd, SW_HIDE);
            }
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

unsafe fn show_toast() {
    let mut hw = TOAST_HWND.load(Ordering::Relaxed) as HWND;
    if hw.is_null() {
        let hinst = GetModuleHandleW(null());
        let cls = wide(CLASS_TOAST);
        let mut wc: WNDCLASSW = zeroed();
        wc.lpfnWndProc = Some(toast_proc);
        wc.hInstance = hinst;
        wc.hbrBackground = CreateSolidBrush(RGB(18, 24, 18));
        wc.lpszClassName = cls.as_ptr();
        RegisterClassW(&wc);
        hw = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_NOACTIVATE,
            cls.as_ptr(),
            wide("SC2 Guard uid").as_ptr(),
            WS_POPUP,
            0, 0, 460, 110,
            null_mut(), null_mut(), hinst, null_mut(),
        );
        SetLayeredWindowAttributes(hw, 0, 235, LWA_ALPHA);
        TOAST_HWND.store(hw as isize, Ordering::Relaxed);
    }
    let n = {
        let s = st().lock().unwrap();
        s.toast.len()
    };
    let h = 26 + (n as i32) * 34;
    let sw = GetSystemMetrics(SM_CXSCREEN);
    let w = 580;
    let x = sw - w - 24;
    let y = 60;
    SetWindowPos(hw, HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
    ShowWindow(hw, SW_SHOWNOACTIVATE);
    InvalidateRect(hw, null(), 1);
    SetTimer(hw, TIMER_TOAST, 12000, None);
}

// ---------------- 局中内存扫描（改名也能认出） ----------------

fn start_mem_worker() {
    std::thread::spawn(|| {
        const RETRY_DELAYS_MS: [u64; 6] = [0, 2000, 3000, 5000, 8000, 12000];
        let mut checked_sig = String::new();
        let mut attempts: usize = 0;
        loop {
            std::thread::sleep(Duration::from_millis(800));
            let (live, sig, names, self_name, self_uid) = {
                let s = st().lock().unwrap();
                (
                    s.live,
                    s.cur_sig.clone(),
                    s.current
                        .iter()
                        .filter(|p| !p.name.is_empty())
                        .map(|p| p.name.clone())
                        .collect::<Vec<String>>(),
                    s.cfg.self_name.trim().to_string(),
                    s.cfg.self_uid,
                )
            };
            if !live {
                // 对局结束或断连时清空状态，确保下一把（哪怕挂机很久后重排同一对手）也会重新扫描
                checked_sig.clear();
                attempts = 0;
                continue;
            }
            if sig != checked_sig {
                checked_sig = sig.clone();
                attempts = 0;
            }
            if attempts >= RETRY_DELAYS_MS.len() || names.is_empty() {
                continue;
            }
            let delay = RETRY_DELAYS_MS[attempts];
            attempts += 1;
            let pid = match mem::find_pid("SC2_x64.exe") {
                Some(p) => p,
                None => {
                    store::logln("局中内存扫描：未找到 SC2_x64.exe 进程");
                    continue;
                }
            };
            if delay > 0 {
                std::thread::sleep(Duration::from_millis(delay));
                let still_same = {
                    let s = st().lock().unwrap();
                    s.live && s.cur_sig == sig
                };
                if !still_same {
                    continue;
                }
            }
            let res = mem::find_name_uids(pid, &names);
            let is_opp = |n: &String, u: &u32| match self_uid {
                Some(su) => *u != su,
                None => n != &self_name,
            };
            let found_opp = res.iter().any(|(n, u)| is_opp(n, u));
            if !found_opp && attempts < RETRY_DELAYS_MS.len() {
                store::logln(&format!(
                    "局中内存第 {}/{} 次未读到对手 uid (pid={} names={:?})，稍后重试",
                    attempts,
                    RETRY_DELAYS_MS.len(),
                    pid,
                    names
                ));
                continue;
            }
            // 已找到对手 uid 或已达到最大重试次数，结束本局扫描
            attempts = RETRY_DELAYS_MS.len();
            {
                let mut s = st().lock().unwrap();
                if s.cur_sig == sig {
                    let self_name = s.cfg.self_name.trim().to_string();
                    let self_uid = s.cfg.self_uid;
                    let same_name_mirror = !self_name.is_empty()
                        && s.current.iter().filter(|p| p.name == self_name).count() >= 2;
                    let my_race = s
                        .current
                        .iter()
                        .find(|p| !self_name.is_empty() && p.name == self_name)
                        .map(|p| store::norm_race(&p.race))
                        .unwrap_or("?");
                    let mut pairs = res.clone();
                    pairs.sort();
                    pairs.dedup();
                    // 同名可能有多个候选（重名/残留/条形码内战），按出现次数从高到低排
                    let mut by_name: Vec<(String, Vec<(u32, usize)>)> = Vec::new();
                    for (n, u) in pairs.iter().filter(|(n, u)| match self_uid {
                        Some(su) => *u != su,
                        None => n != &self_name,
                    }) {
                        let cnt = res.iter().filter(|(a, b)| a == n && b == u).count();
                        match by_name.iter_mut().find(|(x, _)| x == n) {
                            Some((_, v)) => v.push((*u, cnt)),
                            None => by_name.push((n.clone(), vec![(*u, cnt)])),
                        }
                    }
                    for (_, v) in by_name.iter_mut() {
                        v.sort_by(|a, b| b.1.cmp(&a.1));
                    }
                    let mut lines: Vec<String> = Vec::new();
                    let opps: Vec<(String, String)> = if same_name_mirror {
                        // 条形码内战：双方同名，保留一位作为对手展示（并标注 uid）
                        s.current
                            .iter()
                            .filter(|p| !p.name.is_empty())
                            .nth(1)
                            .map(|p| vec![(p.name.clone(), p.race.clone())])
                            .unwrap_or_default()
                    } else {
                        s.current
                            .iter()
                            .filter(|p| !p.name.is_empty() && p.name != self_name)
                            .map(|p| (p.name.clone(), p.race.clone()))
                            .collect()
                    };
                    for (opp_name, opp_race_raw) in opps {
                        let race_cn = store::race_cn(&opp_race_raw);
                        let opp_race = store::norm_race(&opp_race_raw);
                        let top_uid = by_name
                            .iter()
                            .find(|(n, _)| n == &opp_name)
                            .and_then(|(_, v)| v.first().map(|(u, _)| *u));
                        match top_uid {
                            Some(uid) => {
                                if same_name_mirror {
                                    lines.push(format!("本局对手：{}-{}（同名对手）", opp_name, uid));
                                } else {
                                    lines.push(format!("本局对手：{}-{}（{}）", opp_name, uid, race_cn));
                                }
                                let (h2h, mu) = s.stats.query(uid, my_race, opp_race);
                                lines.push(h2h.format_line("历史交手"));
                                let mu_label = if !same_name_mirror && my_race != "?" && opp_race != "?" {
                                    format!("种族对抗({}v{})", my_race, opp_race)
                                } else {
                                    "种族对抗".to_string()
                                };
                                lines.push(mu.format_line(&mu_label));
                            }
                            None => {
                                lines.push(format!("本局对手：{}（{}）", opp_name, race_cn));
                                lines.push("历史交手：内存未读到 uid".to_string());
                            }
                        }
                    }
                    // 存成「按出现次数降序」的名字→uid，核对时优先取第一个
                    let mut flat: Vec<(String, u32)> = Vec::new();
                    for (n, v) in by_name.iter() {
                        for (u, _) in v.iter() {
                            flat.push((n.clone(), *u));
                        }
                    }
                    s.mem_uids = flat;
                    s.toast = lines;
                }
            }
            if !res.is_empty() {
                let mut pairs = res.clone();
                pairs.sort();
                pairs.dedup();
                store::logln(&format!(
                    "局中内存 uid：{}",
                    pairs
                        .iter()
                        .map(|(n, u)| format!("{}={}", n, u))
                        .collect::<Vec<_>>()
                        .join("  ")
                ));
            } else {
                store::logln("局中内存未读到 uid");
            }
            post(WM_APP_TICK);
            post(WM_APP_TOAST);
            mem_check(&res, &sig);
        }
    });
}

fn mem_check(res: &[(String, u32)], sig: &str) {
    let mut s = st().lock().unwrap();
    if s.cur_sig != sig || s.triggered_sig == sig {
        return;
    }
    let mut pairs: Vec<(String, u32)> = res.to_vec();
    let self_name = s.cfg.self_name.trim().to_string();
    let self_uid = s.cfg.self_uid;
    pairs.retain(|(n, u)| match self_uid {
        Some(su) => *u != su,
        None => n != &self_name,
    });
    pairs.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
    pairs.dedup();
    if pairs.is_empty() {
        return;
    }
    store::logln(&format!(
        "内存名字→uid: {:?}",
        pairs
            .iter()
            .map(|(n, u)| format!("{}={}", n, u))
            .collect::<Vec<_>>()
    ));
    let mut hit: Option<AlertInfo> = None;
    for (name, uid) in pairs {
        if let Some(e) = s.list.iter().find(|e| e.toon_uid == Some(uid)) {
            hit = Some(AlertInfo {
                name: format!("{}（现用名 {}，uid={}）", e.name, name, uid),
                race: store::race_cn(&e.race),
                note: if e.note.is_empty() {
                    "内存比对命中：同一账号，对方已改名".to_string()
                } else {
                    e.note.clone()
                },
                added: e.added_at.clone(),
            });
            break;
        }
    }
    if let Some(h) = hit {
        s.triggered_sig = sig.to_string();
        s.alert = Some(h);
        s.deadline = Some(Instant::now() + Duration::from_secs(s.cfg.countdown_sec));
        s.remaining = s.cfg.countdown_sec;
        drop(s);
        store::logln("内存比对命中黑名单 → 弹出倒计时");
        post(WM_APP_ALERT);
    }
}

// ---------------- 本地历史录像战绩索引 ----------------

fn replay_key(path: &std::path::Path) -> String {
    let fname = path
        .file_name()
        .map(|x| x.to_string_lossy().to_string())
        .unwrap_or_default();
    let (len, mtime) = std::fs::metadata(path)
        .map(|m| {
            let secs = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            (m.len(), secs)
        })
        .unwrap_or((0, 0));
    format!("{}|{}|{}", fname, len, mtime)
}

fn record_from_details(
    path: &std::path::Path,
    d: &replay::Details,
    self_uid: Option<u32>,
) -> Option<store::MatchRecord> {
    // 排除自定义/游乐场地图（如星际酒馆等）
    if !d.is_blizzard_map {
        return None;
    }
    let my_uid = self_uid.or_else(|| replay::account_uid_from_path(path))?;
    let active: Vec<&replay::ReplayPlayer> =
        d.players.iter().filter(|p| p.observe == 0).collect();
    // 目前只统计 1v1 对战（排除 2v2 / 3v3 / 4v4 / 多人模式）
    if active.len() != 2 {
        return None;
    }
    // 两名参战者必须都是人类玩家（排除 AI、战役、合作任务电脑）
    if !active.iter().all(|p| p.control == 2) {
        return None;
    }
    let me = *active.iter().find(|p| p.uid == Some(my_uid))?;
    let opp = *active.iter().find(|p| p.uid != Some(my_uid))?;
    let opp_uid = opp.uid?;
    if opp_uid == 0 || me.team_id == opp.team_id {
        // 排除同队合作任务
        return None;
    }
    let my_race = store::norm_race(&me.race);
    let opp_race = store::norm_race(&opp.race);
    if my_race == "?" || opp_race == "?" {
        return None;
    }
    let (win, tie) = match me.result {
        1 => (true, false),
        2 => (false, false),
        3 => (false, true),
        _ => return None,
    };
    Some(store::MatchRecord {
        key: replay_key(path),
        opp_uid,
        my_race: my_race.to_string(),
        opp_race: opp_race.to_string(),
        win,
        tie,
    })
}

static STATS_BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 建立本地交手数据表：
/// - force = false（启动时调用）：若 stats.json 已存在且 schema 为最新则跳过，不遍历录像目录
/// - force = true（点击界面「分析交手数据」）：重新解析所有本地录像并重建 stats.json
fn start_stats_indexer(force: bool) {
    let need_upgrade = st().lock().unwrap().stats.schema < store::STATS_SCHEMA;
    if !force && store::data_dir().join("stats.json").exists() && !need_upgrade {
        return;
    }
    if STATS_BUSY.swap(true, Ordering::SeqCst) {
        return;
    }
    if force || need_upgrade {
        let mut s = st().lock().unwrap();
        s.status = "正在重新分析所有本地 1v1 对战录像…".to_string();
        drop(s);
        post(WM_APP_TICK);
    }
    std::thread::spawn(move || {
        let replays = replay::all_replays();
        let total_files = replays.len();
        let self_uid = st().lock().unwrap().cfg.self_uid;
        let mut db = store::StatsDb {
            schema: store::STATS_SCHEMA,
            ..Default::default()
        };
        for path in replays {
            let key = replay_key(&path);
            match replay::parse_details(&path) {
                Ok(d) => {
                    if let Some(r) = record_from_details(&path, &d, self_uid) {
                        db.add_record(r);
                    } else {
                        db.mark_seen(key);
                    }
                }
                Err(_) => {
                    db.mark_seen(key);
                }
            }
        }
        let count = db.records.len();
        store::save_stats(&db);
        {
            let mut s = st().lock().unwrap();
            s.stats = db;
            s.status = format!(
                "交手数据分析完成：扫描 {} 个录像，记录 {} 场 1v1 对局",
                total_files, count
            );
            store::logln(&s.status.clone());
        }
        STATS_BUSY.store(false, Ordering::SeqCst);
        post(WM_APP_STATS_DONE);
    });
}

// ---------------- 赛后录像 → toon 回填 ----------------

/// 去掉录像玩家名前的战队标签，如 "&lt;EFC&gt;<sp/>Climax" -> "Climax"
fn strip_clan_tag(name: &str) -> &str {
    if let Some(pos) = name.rfind("<sp/>") {
        name[pos + 5..].trim()
    } else {
        name.trim()
    }
}

fn spawn_replay_bind(names: Vec<String>, sig: String) {
    std::thread::spawn(move || {
        // 录像要等游戏写盘，多试几次
        for attempt in 0..6 {
            std::thread::sleep(Duration::from_millis(if attempt == 0 { 2500 } else { 1500 }));
            let (path, _mt) = match replay::latest_replay() {
                Some(x) => x,
                None => continue,
            };
            let d = match replay::parse_details(&path) {
                Ok(d) => d,
                Err(e) => {
                    store::logln(&format!("录像解析失败 {}: {}", path.display(), e));
                    continue;
                }
            };
            let got: Vec<&str> = d.players.iter().map(|p| strip_clan_tag(&p.name)).collect();
            // 录像里的玩家必须和刚结束那局一致（去除战队标签后比较），否则说明还没写出本局录像
            if !names.iter().all(|n| got.iter().any(|g| g == &n.trim())) {
                continue;
            }
            store::logln(&format!(
                "赛后录像 {} | 地图 {} | {}",
                path.file_name()
                    .map(|x| x.to_string_lossy().to_string())
                    .unwrap_or_default(),
                d.map,
                d.players
                    .iter()
                    .map(|p| format!("{}(uid={})", p.name, p.uid.map(|u| u.to_string()).unwrap_or_else(|| "?".into())))
                    .collect::<Vec<_>>()
                    .join(" / ")
            ));
            bind_toons(&d, &path);
            post(WM_APP_REFRESH);
            return;
        }
        store::logln(&format!("未能匹配到本局录像: {}", sig));
    });
}

fn bind_toons(d: &replay::Details, path: &std::path::Path) {
    let mut s = st().lock().unwrap();
    let mut msgs: Vec<String> = Vec::new();
    let mut changed = false;
    let mut cfg_changed = false;

    // 开箱即用：没配过自己账号时，从录像路径自动识别
    if s.cfg.self_uid.is_none() {
        if let Some(u) = replay::account_uid_from_path(path) {
            s.cfg.self_uid = Some(u);
            cfg_changed = true;
            store::logln(&format!("自动识别你的账号 uid={}", u));
        }
    }
    if s.cfg.self_name.trim().is_empty() {
        if let Some(u) = s.cfg.self_uid {
            if let Some(p) = d.players.iter().find(|p| p.uid == Some(u)) {
                s.cfg.self_name = p.name.clone();
                cfg_changed = true;
                msgs.push(format!("已自动识别你的游戏名：{}", p.name));
            }
        }
    }
    let self_name = s.cfg.self_name.trim().to_string();
    for p in d.players.iter() {
        let clean_name = strip_clan_tag(&p.name);
        let is_self = match (s.cfg.self_uid, p.uid) {
            (Some(su), Some(pu)) => su == pu,
            _ => !self_name.is_empty() && clean_name == self_name,
        };
        if is_self {
            if let Some(u) = p.uid {
                if let Some((_, mu)) = s.mem_uids.iter().find(|(n, _)| n == clean_name) {
                    store::logln(&format!(
                        "你自己 uid 交叉核对：内存首选={} 录像={} {}",
                        mu,
                        u,
                        if *mu == u { "一致" } else { "不一致" }
                    ));
                }
                if s.cfg.self_uid != Some(u) {
                    s.cfg.self_uid = Some(u);
                    cfg_changed = true;
                    msgs.push(format!("已学到你的账号 uid={}", u));
                }
            }
            continue;
        }
        let uid = match p.uid {
            Some(u) => u,
            None => continue,
        };
        // 和局中内存直读的结果交叉核对（同名可能有多个候选，只要包含即算一致）
        let cands: Vec<u32> = s
            .mem_uids
            .iter()
            .filter(|(n, _)| n == clean_name)
            .map(|(_, u)| *u)
            .collect();
        if !cands.is_empty() {
            if cands.contains(&uid) {
                store::logln(&format!(
                    "uid 交叉核对一致：{}={}（内存候选 {:?}，排第{}）",
                    clean_name,
                    uid,
                    cands,
                    cands.iter().position(|x| *x == uid).map(|i| i + 1).unwrap_or(0)
                ));
            } else {
                msgs.push(format!(
                    "⚠ 内存候选里没有录像 uid：「{}」内存={:?}，录像={}",
                    clean_name, cands, uid
                ));
                store::logln(&format!(
                    "uid 交叉核对不一致：{} 内存候选={:?} 录像={}",
                    clean_name, cands, uid
                ));
            }
        }
        if let Some(e) = s.list.iter_mut().find(|e| e.matches(clean_name)) {
            match e.toon_uid {
                None => {
                    e.toon_uid = Some(uid);
                    changed = true;
                    msgs.push(format!("已绑定「{}」账号 uid={}", clean_name, uid));
                }
                Some(old) if old != uid => {
                    msgs.push(format!(
                        "⚠ 同名不同人：「{}」之前 uid={}，本局 uid={}",
                        clean_name, old, uid
                    ));
                }
                _ => {}
            }
        } else {
            store::logln(&format!("录像玩家 {} 种族={} uid={}", p.name, p.race, uid));
        }
    }
    // 将本局结果增量写入历史战绩表
    let mut stats_snapshot: Option<store::StatsDb> = None;
    if let Some(rec) = record_from_details(path, d, s.cfg.self_uid) {
        if !s.stats.is_seen(&rec.key) {
            s.stats.add_record(rec);
            stats_snapshot = Some(s.stats.clone());
        }
    }
    let snapshot = if changed { s.list.clone() } else { Vec::new() };
    let cfg_snapshot = if cfg_changed { Some(s.cfg.clone()) } else { None };
    if !msgs.is_empty() {
        s.status = msgs.join("；");
        store::logln(&s.status.clone());
    }
    drop(s);
    if !snapshot.is_empty() {
        store::save_list(&snapshot);
    }
    if let Some(c) = cfg_snapshot {
        store::save_config(&c);
    }
    if let Some(st_db) = stats_snapshot {
        store::save_stats(&st_db);
    }
}

// ---------------- 界面辅助 ----------------

unsafe fn mk(
    parent: HWND,
    class: &str,
    text: &str,
    style: DWORD,
    ex: DWORD,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    id: i32,
    font: HFONT,
) -> HWND {
    let cls = wide(class);
    let txt = wide(text);
    let hw = CreateWindowExW(
        ex,
        cls.as_ptr(),
        txt.as_ptr(),
        style,
        x,
        y,
        w,
        h,
        parent,
        id as usize as HMENU,
        GetModuleHandleW(null()),
        null_mut(),
    );
    SendMessageW(hw, WM_SETFONT as UINT, font as WPARAM, 1);
    hw
}

unsafe fn get_text(hwnd: HWND) -> String {
    let mut buf = [0u16; 512];
    let n = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

unsafe fn set_text(hwnd: HWND, s: &str) {
    let w = wide(s);
    SetWindowTextW(hwnd, w.as_ptr());
}

unsafe fn update_status(hwnd: HWND) {
    let s = st().lock().unwrap();
    let text = if s.connected {
        format!("● 已连接  |  {}", s.status)
    } else {
        format!("○ 未连接  |  {}", s.status)
    };
    drop(s);
    set_text(GetDlgItem(hwnd, ID_STATUS), &text);
}

unsafe fn refresh_list(hwnd: HWND) {
    let lb = GetDlgItem(hwnd, ID_LIST);
    SendMessageW(lb, LB_RESETCONTENT as UINT, 0, 0);
    let s = st().lock().unwrap();
    for e in s.list.iter() {
        let mut w = wide(&e.display());
        SendMessageW(lb, LB_ADDSTRING as UINT, 0, w.as_mut_ptr() as LPARAM);
    }
}

unsafe fn fill_ui(hwnd: HWND) {
    let s = st().lock().unwrap();
    set_text(GetDlgItem(hwnd, ID_SELF), &s.cfg.self_name);
    set_text(GetDlgItem(hwnd, ID_HK_MARK), &s.cfg.mark_hotkey);
    set_text(GetDlgItem(hwnd, ID_HK_TEST), &s.cfg.test_hotkey);
    let auto = if s.cfg.auto_resign { BST_CHECKED } else { BST_UNCHECKED };
    SendMessageW(GetDlgItem(hwnd, ID_AUTO), BM_SETCHECK as UINT, auto as WPARAM, 0);
    let m = if s.monitoring { "停止监控" } else { "开始监控" };
    set_text(GetDlgItem(hwnd, ID_MON), m);
    drop(s);
}

unsafe fn read_ui(hwnd: HWND) {
    let mut s = st().lock().unwrap();
    s.cfg.self_name = get_text(GetDlgItem(hwnd, ID_SELF)).trim().to_string();
    let hk = get_text(GetDlgItem(hwnd, ID_HK_MARK)).trim().to_string();
    if !hk.is_empty() {
        s.cfg.mark_hotkey = hk;
    }
    let hk2 = get_text(GetDlgItem(hwnd, ID_HK_TEST)).trim().to_string();
    if !hk2.is_empty() {
        s.cfg.test_hotkey = hk2;
    }
    s.cfg.auto_resign =
        SendMessageW(GetDlgItem(hwnd, ID_AUTO), BM_GETCHECK as UINT, 0, 0) == BST_CHECKED as LRESULT;
    let cfg = s.cfg.clone();
    drop(s);
    store::save_config(&cfg);
}

/// 解析 "CTRL+F11" / "ALT+F12" / "F9" 这类热键写法
fn parse_hotkey(spec: &str) -> Option<(UINT, UINT)> {
    let mut mods: UINT = 0;
    let mut key: Option<String> = None;
    for part in spec.split('+').map(|x| x.trim()).filter(|x| !x.is_empty()) {
        match part.to_ascii_uppercase().as_str() {
            "CTRL" | "CONTROL" => mods |= MOD_CONTROL as UINT,
            "ALT" => mods |= MOD_ALT as UINT,
            "SHIFT" => mods |= MOD_SHIFT as UINT,
            "WIN" => mods |= MOD_WIN as UINT,
            other => key = Some(other.to_string()),
        }
    }
    let vk = keys::vk_of(&key?)? as UINT;
    Some((mods, vk))
}

/// 按当前设置重新注册两个全局热键
unsafe fn apply_hotkeys(hwnd: HWND) {
    let (mk, tk) = {
        let s = st().lock().unwrap();
        (s.cfg.mark_hotkey.clone(), s.cfg.test_hotkey.clone())
    };
    UnregisterHotKey(hwnd, HK_MARK);
    UnregisterHotKey(hwnd, HK_TEST);
    let mut msgs: Vec<String> = Vec::new();
    for (id, spec, label) in [(HK_MARK, mk, "标记"), (HK_TEST, tk, "测试")] {
        match parse_hotkey(&spec) {
            Some((mods, vk)) => {
                if RegisterHotKey(hwnd, id, mods, vk) == 0 {
                    msgs.push(format!("{}热键 {} 注册失败（可能被其它程序占用）", label, spec));
                }
            }
            None => msgs.push(format!("{}热键写法不认识：{}（示例 CTRL+F11）", label, spec)),
        }
    }
    let mut s = st().lock().unwrap();
    s.status = if msgs.is_empty() {
        format!("热键已生效：{} 标记 / {} 测试", s.cfg.mark_hotkey, s.cfg.test_hotkey)
    } else {
        msgs.join("；")
    };
    drop(s);
    update_status(hwnd);
}

unsafe fn do_mark(hwnd: HWND) {
    let mut s = st().lock().unwrap();
    let self_name = s.cfg.self_name.trim().to_string();
    if !s.connected || s.current.len() < 2 {
        s.status = "当前没有对局，无法标记".to_string();
        drop(s);
        update_status(hwnd);
        return;
    }
    let targets: Vec<api::Player> = s
        .current
        .iter()
        .filter(|p| !p.name.is_empty() && (self_name.is_empty() || p.name != self_name))
        .cloned()
        .collect();
    let mut added: Vec<String> = Vec::new();
    for p in targets {
        if s.list.iter().any(|e| e.matches(&p.name)) {
            continue;
        }
        s.list.push(store::Entry {
            name: p.name.clone(),
            race: p.race.clone(),
            note: String::new(),
            added_at: store::now_str(),
            toon_uid: None,
        });
        added.push(p.name.clone());
    }
    let list = s.list.clone();
    if added.is_empty() {
        s.status = "对手已经在黑名单里了".to_string();
    } else {
        s.status = format!(
            "已标记：{}（本局结束后才会绑定 uid 并记录，下次遇到才提醒）",
            added.join("、")
        );
        // 关键：标记当前对手不应立刻对本局触发，把本局标记为已处理
        s.triggered_sig = s.cur_sig.clone();
        store::logln(&format!("标记: {}", added.join(",")));
    }
    drop(s);
    store::save_list(&list);
    refresh_list(hwnd);
    update_status(hwnd);
    std::thread::spawn(|| unsafe {
        MessageBeep(MB_ICONASTERISK as UINT);
    });
}

unsafe fn do_delete(hwnd: HWND) {
    let lb = GetDlgItem(hwnd, ID_LIST);
    let idx = SendMessageW(lb, LB_GETCURSEL as UINT, 0, 0);
    if idx < 0 {
        return;
    }
    let mut s = st().lock().unwrap();
    if (idx as usize) < s.list.len() {
        s.list.remove(idx as usize);
    }
    let list = s.list.clone();
    drop(s);
    store::save_list(&list);
    refresh_list(hwnd);
}

unsafe fn do_clear(hwnd: HWND) {
    let count = st().lock().unwrap().list.len();
    if count == 0 {
        return;
    }
    let t = wide("确认清空");
    let m = wide(&format!("确定要清空全部 {} 条黑名单记录吗？此操作无法撤销。", count));
    if MessageBoxW(hwnd, m.as_ptr(), t.as_ptr(), MB_OKCANCEL | MB_ICONWARNING) != IDOK {
        return;
    }
    let mut s = st().lock().unwrap();
    s.list.clear();
    drop(s);
    store::save_list(&[]);
    refresh_list(hwnd);
}

// ---------------- 弹窗（倒计时） ----------------

/// 手动触发一次提醒，用于在对局中校准“投降按键”是否能把游戏退掉
unsafe fn trigger_test(_hwnd: HWND) {
    let (name, race, cd) = {
        let s = st().lock().unwrap();
        let self_name = s.cfg.self_name.trim().to_string();
        let op = s
            .current
            .iter()
            .find(|p| !p.name.is_empty() && (self_name.is_empty() || p.name != self_name));
        match op {
            Some(p) => (
                format!("{}（测试）", p.name),
                store::race_cn(&p.race),
                s.cfg.countdown_sec,
            ),
            None => (
                "（测试）当前对手".to_string(),
                "未知".to_string(),
                s.cfg.countdown_sec,
            ),
        }
    };
    {
        let mut s = st().lock().unwrap();
        s.alert = Some(AlertInfo {
            name,
            race,
            note: "手动测试触发".to_string(),
            added: store::now_str(),
        });
        s.deadline = Some(Instant::now() + Duration::from_secs(cd));
        s.remaining = cd;
    }
    post(WM_APP_ALERT);
}

unsafe fn show_overlay() {
    let mut hw = OVERLAY_HWND.load(Ordering::Relaxed) as HWND;
    if hw.is_null() {
        let hinst = GetModuleHandleW(null());
        let cls = wide(CLASS_OVERLAY);
        let mut wc: WNDCLASSW = zeroed();
        wc.lpfnWndProc = Some(overlay_proc);
        wc.hInstance = hinst;
        wc.hbrBackground = CreateSolidBrush(RGB(28, 6, 6));
        wc.lpszClassName = cls.as_ptr();
        RegisterClassW(&wc);
        hw = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_NOACTIVATE,
            cls.as_ptr(),
            wide("SC2 Guard 提醒").as_ptr(),
            WS_POPUP,
            0,
            0,
            760,
            210,
            null_mut(),
            null_mut(),
            hinst,
            null_mut(),
        );
        SetLayeredWindowAttributes(hw, 0, 238, LWA_ALPHA);
        OVERLAY_HWND.store(hw as isize, Ordering::Relaxed);
    }
    let sw = GetSystemMetrics(SM_CXSCREEN);
    let sh = GetSystemMetrics(SM_CYSCREEN);
    let s = (sw as f32 / 1920.0).clamp(0.9, 2.2);
    let w = (860.0 * s) as i32;
    let h = (250.0 * s) as i32;
    let x = (sw - w) / 2;
    let y = (sh as f32 * 0.07) as i32;
    SetWindowPos(hw, HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
    ShowWindow(hw, SW_SHOWNOACTIVATE);
    InvalidateRect(hw, null(), 1);
    SetTimer(hw, TIMER_OVERLAY, 100, None);
    RegisterHotKey(hw, HK_ESC, 0, VK_ESCAPE as UINT);
    std::thread::spawn(|| unsafe {
        for _ in 0..3 {
            MessageBeep(MB_ICONHAND as UINT);
            std::thread::sleep(Duration::from_millis(280));
        }
    });
}

unsafe fn close_overlay() {
    let hw = OVERLAY_HWND.load(Ordering::Relaxed) as HWND;
    if hw.is_null() {
        return;
    }
    KillTimer(hw, TIMER_OVERLAY);
    UnregisterHotKey(hw, HK_ESC);
    ShowWindow(hw, SW_HIDE);
}

unsafe fn finish_alert(auto: bool) {
    let (spec, delay, auto_resign) = {
        let s = st().lock().unwrap();
        (
            s.cfg.resign_keys.clone(),
            s.cfg.key_delay_ms,
            s.cfg.auto_resign,
        )
    };
    close_overlay();
    {
        let mut s = st().lock().unwrap();
        s.alert = None;
        s.deadline = None;
        if auto && auto_resign {
            s.status = "已到时间，正在自动投降…".to_string();
        } else {
            s.status = "已取消自动投降".to_string();
        }
    }
    post(WM_APP_TICK);
    if auto && auto_resign {
        let addr = {
            let s = st().lock().unwrap();
            s.cfg.api_addr.clone()
        };
        std::thread::spawn(move || {
            let cands: Vec<&str> = spec
                .split(';')
                .map(|x| x.trim())
                .filter(|x| !x.is_empty())
                .collect();
            let mut ok_seq: Option<String> = None;
            for (i, cand) in cands.iter().enumerate() {
                if i > 0 {
                    // 上一个序列可能把菜单留在打开状态，先 ESC 关掉再试下一个
                    let _ = keys::send_sequence("ESC", 400);
                    std::thread::sleep(Duration::from_millis(350));
                }
                match keys::send_sequence(cand, delay) {
                    Ok(k) => store::logln(&format!("尝试投降按键: {:?}", k)),
                    Err(e) => {
                        store::logln(&format!("按键序列无效 {}: {}", cand, e));
                        continue;
                    }
                }
                let mut ended = false;
                for _ in 0..8 {
                    std::thread::sleep(Duration::from_millis(500));
                    if let Ok(gs) = api::fetch(&addr) {
                        let fin = gs.players.is_empty()
                            || gs.players.iter().any(|p| {
                                let r = p.result.to_lowercase();
                                r == "victory"
                                    || r == "defeat"
                                    || r == "win"
                                    || r == "loss"
                                    || r == "tie"
                            });
                        if fin {
                            ended = true;
                            break;
                        }
                    }
                }
                if ended {
                    ok_seq = Some((*cand).to_string());
                    break;
                }
                store::logln(&format!("该序列未生效: {}", cand));
            }
            let mut s = st().lock().unwrap();
            s.status = match &ok_seq {
                Some(k) => format!("已投降（生效按键：{}）", k),
                None => format!("按键 {} 未让对局结束，请检查「投降按键」设置", spec),
            };
            drop(s);
            post(WM_APP_TICK);
        });
    }
}

unsafe extern "system" fn overlay_proc(hwnd: HWND, msg: UINT, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = zeroed();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rc: RECT = zeroed();
            GetClientRect(hwnd, &mut rc);
            let brush = CreateSolidBrush(RGB(28, 6, 6));
            FillRect(hdc, &rc, brush);
            DeleteObject(brush as HGDIOBJ);
            SetBkMode(hdc, TRANSPARENT as i32);

            let (name, race, note, added, remain, auto) = {
                let s = st().lock().unwrap();
                let a = s.alert.clone();
                (
                    a.as_ref().map(|x| x.name.clone()).unwrap_or_default(),
                    a.as_ref().map(|x| x.race.clone()).unwrap_or_default(),
                    a.as_ref().map(|x| x.note.clone()).unwrap_or_default(),
                    a.as_ref().map(|x| x.added.clone()).unwrap_or_default(),
                    s.remaining,
                    s.cfg.auto_resign,
                )
            };

            let sc = (rc.right as f32 / 860.0).clamp(0.8, 2.2);
            let face = wide("Microsoft YaHei");
            let f1 = CreateFontW(
                -((34.0 * sc) as i32), 0, 0, 0, FW_BOLD as i32, 0, 0, 0, DEFAULT_CHARSET as DWORD,
                OUT_DEFAULT_PRECIS as DWORD, CLIP_DEFAULT_PRECIS as DWORD,
                CLEARTYPE_QUALITY as DWORD, DEFAULT_PITCH as DWORD, face.as_ptr(),
            );
            let old = SelectObject(hdc, f1 as HGDIOBJ);
            SetTextColor(hdc, RGB(255, 90, 90));
            let mut r1: RECT = zeroed();
            r1.left = (28.0 * sc) as i32;
            r1.top = (18.0 * sc) as i32;
            r1.right = rc.right - (28.0 * sc) as i32;
            r1.bottom = (68.0 * sc) as i32;
            let t1 = wide(&format!("命中黑名单：{}  [{}]", name, race));
            DrawTextW(hdc, t1.as_ptr(), -1, &mut r1, DT_LEFT | DT_SINGLELINE);
            SelectObject(hdc, old);
            DeleteObject(f1 as HGDIOBJ);

            let f2 = CreateFontW(
                -((19.0 * sc) as i32), 0, 0, 0, FW_NORMAL as i32, 0, 0, 0, DEFAULT_CHARSET as DWORD,
                OUT_DEFAULT_PRECIS as DWORD, CLIP_DEFAULT_PRECIS as DWORD,
                CLEARTYPE_QUALITY as DWORD, DEFAULT_PITCH as DWORD, face.as_ptr(),
            );
            let old2 = SelectObject(hdc, f2 as HGDIOBJ);
            SetTextColor(hdc, RGB(228, 220, 220));
            let mut r2: RECT = zeroed();
            r2.left = (30.0 * sc) as i32;
            r2.top = (78.0 * sc) as i32;
            r2.right = rc.right - (28.0 * sc) as i32;
            r2.bottom = (138.0 * sc) as i32;
            let note_s = if note.is_empty() { "（无备注）".to_string() } else { note };
            let t2 = wide(&format!("备注：{}    标记时间：{}", note_s, added));
            DrawTextW(hdc, t2.as_ptr(), -1, &mut r2, DT_LEFT | DT_WORDBREAK);

            SetTextColor(hdc, RGB(255, 208, 96));
            let mut r3: RECT = zeroed();
            r3.left = (30.0 * sc) as i32;
            r3.top = (150.0 * sc) as i32;
            r3.right = rc.right - (28.0 * sc) as i32;
            r3.bottom = (200.0 * sc) as i32;
            let t3 = if auto {
                format!("{} 秒后自动投降     按 ESC 取消", remain)
            } else {
                "（已关闭自动投降，仅提醒）     按 ESC 关闭".to_string()
            };
            let w3 = wide(&t3);
            DrawTextW(hdc, w3.as_ptr(), -1, &mut r3, DT_LEFT | DT_SINGLELINE);
            SelectObject(hdc, old2);
            DeleteObject(f2 as HGDIOBJ);

            EndPaint(hwnd, &ps);
            0
        }
        WM_TIMER => {
            if wp == TIMER_OVERLAY {
                let done = {
                    let mut s = st().lock().unwrap();
                    match s.deadline {
                        Some(dl) => {
                            let now = Instant::now();
                            if now >= dl {
                                true
                            } else {
                                s.remaining = (dl - now).as_millis().div_ceil(1000) as u64;
                                false
                            }
                        }
                        None => true,
                    }
                };
                if done {
                    finish_alert(true);
                } else {
                    InvalidateRect(hwnd, null(), 1);
                }
            }
            0
        }
        WM_HOTKEY => {
            if wp as i32 == HK_ESC {
                finish_alert(false);
            }
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

// ---------------- 主窗口 ----------------

unsafe extern "system" fn main_proc(hwnd: HWND, msg: UINT, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_CREATE => {
            let face = wide("Microsoft YaHei");
            let font = CreateFontW(
                -15, 0, 0, 0, FW_NORMAL as i32, 0, 0, 0, DEFAULT_CHARSET as DWORD,
                OUT_DEFAULT_PRECIS as DWORD, CLIP_DEFAULT_PRECIS as DWORD,
                CLEARTYPE_QUALITY as DWORD, DEFAULT_PITCH as DWORD, face.as_ptr(),
            );
            let e_child = WS_CHILD | WS_VISIBLE;
            // 第一行
            mk(hwnd, "STATIC", "我的游戏名：", e_child, 0, 12, 14, 92, 22, 0, font);
            mk(hwnd, "EDIT", "", e_child | WS_BORDER | ES_AUTOHSCROLL as DWORD, WS_EX_CLIENTEDGE,
               108, 11, 170, 24, ID_SELF, font);
            mk(hwnd, "BUTTON", "命中即自动投降", e_child | BS_AUTOCHECKBOX as DWORD, 0,
               300, 13, 150, 22, ID_AUTO, font);
            // 状态
            mk(hwnd, "STATIC", "", e_child, 0, 12, 45, 578, 24, ID_STATUS, font);
            // 黑名单
            mk(hwnd, "STATIC", "黑名单（同一账号 uid 一旦记录，改名也能认出来）",
               e_child, 0, 12, 74, 460, 20, 0, font);
            mk(hwnd, "LISTBOX", "", e_child | WS_BORDER | WS_VSCROLL | LBS_NOTIFY as DWORD,
               WS_EX_CLIENTEDGE, 12, 96, 440, 210, ID_LIST, font);
            mk(hwnd, "BUTTON", "删除选中", e_child | BS_PUSHBUTTON as DWORD, 0,
               462, 96, 128, 28, ID_DEL, font);
            mk(hwnd, "BUTTON", "清空黑名单", e_child | BS_PUSHBUTTON as DWORD, 0,
               462, 132, 128, 28, ID_CLEAR, font);
            mk(hwnd, "BUTTON", "分析交手数据", e_child | BS_PUSHBUTTON as DWORD, 0,
               462, 178, 128, 28, ID_STATS, font);
            // 热键设置
            mk(hwnd, "STATIC", "标记热键：", e_child, 0, 12, 318, 76, 22, 0, font);
            mk(hwnd, "EDIT", "", e_child | WS_BORDER, WS_EX_CLIENTEDGE,
               92, 315, 116, 24, ID_HK_MARK, font);
            mk(hwnd, "STATIC", "测试热键：", e_child, 0, 224, 318, 76, 22, 0, font);
            mk(hwnd, "EDIT", "", e_child | WS_BORDER, WS_EX_CLIENTEDGE,
               304, 315, 116, 24, ID_HK_TEST, font);
            mk(hwnd, "STATIC", "改完自动生效", e_child, 0, 432, 318, 158, 22, 0, font);
            mk(hwnd, "STATIC", "写法示例：CTRL+F11 / ALT+F12 / F9", e_child, 0, 12, 346, 300, 20, 0, font);
            // 操作按钮
            mk(hwnd, "BUTTON", "标记当前对手", e_child | BS_PUSHBUTTON as DWORD, 0,
               12, 372, 130, 28, ID_MARK, font);
            mk(hwnd, "BUTTON", "立即测试提醒", e_child | BS_PUSHBUTTON as DWORD, 0,
               152, 372, 130, 28, ID_TEST, font);
            mk(hwnd, "BUTTON", "停止监控", e_child | BS_PUSHBUTTON as DWORD, 0,
               292, 372, 110, 28, ID_MON, font);
            mk(hwnd, "STATIC",
               "判定只认账号 uid（名字可改、可重名）。点「标记当前对手」或按标记热键后，要在本局结束后才会从录像绑定 uid 并记录，下次遇到同一账号（含改名）才会提醒。",
               e_child, 0, 12, 408, 578, 76, ID_HINT, font);

            MAIN_HWND.store(hwnd as isize, Ordering::Relaxed);
            apply_hotkeys(hwnd);
            SetTimer(hwnd, TIMER_UI, 500, None);
            fill_ui(hwnd);
            refresh_list(hwnd);
            update_status(hwnd);
            0
        }
        WM_HOTKEY => {
            match wp as i32 {
                HK_MARK => do_mark(hwnd),
                HK_TEST => trigger_test(hwnd),
                _ => {}
            }
            0
        }
        WM_COMMAND => {
            let id = (wp & 0xffff) as i32;
            let code = ((wp >> 16) & 0xffff) as i32;
            match id {
                ID_MARK => do_mark(hwnd),
                ID_DEL => do_delete(hwnd),
                ID_CLEAR => do_clear(hwnd),
                ID_STATS => {
                    if !STATS_BUSY.load(Ordering::SeqCst) {
                        let btn = GetDlgItem(hwnd, ID_STATS);
                        EnableWindow(btn, 0);
                        set_text(btn, "正在分析…");
                        start_stats_indexer(true);
                    }
                }
                ID_SELF => {
                    if code == EN_KILLFOCUS as i32 {
                        read_ui(hwnd);
                    }
                }
                ID_HK_MARK | ID_HK_TEST => {
                    if code == EN_KILLFOCUS as i32 {
                        read_ui(hwnd);
                        apply_hotkeys(hwnd);
                    }
                }
                ID_MON => {
                    let mut s = st().lock().unwrap();
                    s.monitoring = !s.monitoring;
                    let m = if s.monitoring { "停止监控" } else { "开始监控" };
                    set_text(GetDlgItem(hwnd, ID_MON), m);
                    drop(s);
                }
                ID_TEST => trigger_test(hwnd),
                ID_AUTO => {
                    if code == BN_CLICKED as i32 {
                        let checked =
                            SendMessageW(GetDlgItem(hwnd, ID_AUTO), BM_GETCHECK as UINT, 0, 0)
                                == BST_CHECKED as LRESULT;
                        if checked {
                            let msg = "开启「自动投降」后，程序会用模拟按键代替你操作游戏（默认 F10 → N）。\n\n\
这属于自动化操作游戏，可能违反用户协议；叠加其他注入类/宏类软件会进一步放大风险。\n\
暴雪反作弊（Warden）的判定标准不公开，风险不为零，后果自负。\n\n\
建议保持不勾选，只用提醒功能，由你自己手动投降。\n\n确定要开启吗？";
                            let t = wide("风险提示");
                            let m = wide(msg);
                            let r = MessageBoxW(
                                hwnd,
                                m.as_ptr(),
                                t.as_ptr(),
                                MB_OKCANCEL | MB_ICONWARNING,
                            );
                            if r != IDOK {
                                SendMessageW(
                                    GetDlgItem(hwnd, ID_AUTO),
                                    BM_SETCHECK as UINT,
                                    BST_UNCHECKED as WPARAM,
                                    0,
                                );
                            }
                        }
                        read_ui(hwnd);
                    }
                }
                ID_LIST => {
                    if code == LBN_DBLCLK as i32 {
                        let lb = GetDlgItem(hwnd, ID_LIST);
                        let idx = SendMessageW(lb, LB_GETCURSEL as UINT, 0, 0);
                        if idx >= 0 {
                            let name = {
                                let s = st().lock().unwrap();
                                s.list.get(idx as usize).map(|e| e.name.clone())
                            };
                            if let Some(name) = name {
                                let t = wide("确认删除");
                                let m = wide(&format!("确定要从黑名单中删除「{}」吗？", name));
                                if MessageBoxW(
                                    hwnd,
                                    m.as_ptr(),
                                    t.as_ptr(),
                                    MB_OKCANCEL | MB_ICONQUESTION,
                                ) == IDOK
                                {
                                    do_delete(hwnd);
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
            0
        }
        WM_TIMER => {
            if wp == TIMER_UI {
                update_status(hwnd);
            }
            0
        }
        WM_APP_ALERT => {
            show_overlay();
            0
        }
        WM_APP_TICK => {
            update_status(hwnd);
            0
        }
        WM_APP_REFRESH => {
            refresh_list(hwnd);
            update_status(hwnd);
            // 自动识别出游戏名后同步到输入框
            {
                let s = st().lock().unwrap();
                let name = s.cfg.self_name.clone();
                drop(s);
                let cur = get_text(GetDlgItem(hwnd, ID_SELF));
                if cur.trim().is_empty() && !name.is_empty() {
                    set_text(GetDlgItem(hwnd, ID_SELF), &name);
                }
            }
            0
        }
        WM_APP_TOAST => {
            show_toast();
            0
        }
        WM_APP_STATS_DONE => {
            let btn = GetDlgItem(hwnd, ID_STATS);
            EnableWindow(btn, 1);
            set_text(btn, "分析交手数据");
            update_status(hwnd);
            0
        }
        WM_CLOSE => {
            read_ui(hwnd);
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

fn main() {
    unsafe {
        SetProcessDPIAware();
        let first_run = !store::data_dir().join("config.json").exists();
        store::logln(&format!("=== sc2guard v{} 启动 ===", env!("CARGO_PKG_VERSION")));
        let hinst = GetModuleHandleW(null());
        let cls = wide(CLASS_MAIN);
        let mut wc: WNDCLASSW = zeroed();
        wc.lpfnWndProc = Some(main_proc);
        wc.hInstance = hinst;
        wc.hCursor = LoadCursorW(null_mut(), IDC_ARROW);
        wc.hIcon = LoadIconW(null_mut(), IDI_APPLICATION);
        wc.lpszClassName = cls.as_ptr();
        wc.hbrBackground = (COLOR_WINDOW + 1) as HBRUSH;
        if RegisterClassW(&wc) == 0 {
            return;
        }
        let hwnd = CreateWindowExW(
            0,
            cls.as_ptr(),
            wide("星际2 黑名单守护").as_ptr(),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            620,
            510,
            null_mut(),
            null_mut(),
            hinst,
            null_mut(),
        );
        if hwnd.is_null() {
            return;
        }
        ShowWindow(hwnd, SW_SHOW);
        UpdateWindow(hwnd);
        if first_run {
            let msg = "使用前请阅读（仅在首次运行时显示）\n\n\
1. 本工具做什么\n\
   通过星际2 官方本地接口读取对局信息，并在对局中只读扫描游戏客户端内存，识别对手的账号 ID（uid），命中你自己的黑名单时弹出提醒。\n\n\
2. 本工具不做什么\n\
   不注入 DLL、不挂钩 API、不修改游戏内存、不修改游戏文件、不修改或重放网络包、不上传任何数据。\n\
   配置、黑名单与日志都保存在本程序所在目录（config.json / blacklist.json / log.txt）。\n\
   其中 blacklist.json 就是可分享的作弊者名单，直接发给别人、放到对方同样的目录即可。\n\n\
3. 风险提示\n\
   · 暴雪有反作弊系统（Warden），其判定标准不公开，本工具的风险不为零。\n\
   · 「自动投降」会用模拟按键代替你操作游戏，属于自动化操作，可能违反用户协议。该功能默认关闭，建议只用提醒功能、由你手动投降。\n\
   · 与注入类/宏类软件同时使用会显著放大风险。\n\n\
4. 免责\n\
   本工具仅供个人学习与自用参考。使用本工具的一切后果由使用者自行承担，作者不对封号、数据损失等任何后果负责。\n\n\
点击「确定」表示你已阅读并同意自行承担风险。";
            let t = wide("使用须知与免责声明");
            let m = wide(msg);
            MessageBoxW(hwnd, m.as_ptr(), t.as_ptr(), MB_OK | MB_ICONINFORMATION);
            // 记下「已阅读」，避免每次都弹
            store::save_config(&store::Config::default());
        }
        start_poller();
        start_mem_worker();
        start_stats_indexer(false);
        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        store::logln("=== sc2guard 退出 ===");
    }
}
